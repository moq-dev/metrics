# [M] Fix metrics_store full-ring query drafts, wire Index::select postings, and fix quality/FFI bugs

## Goal

Close the verified query-path performance and correctness bugs left in `rattle/metrics_store` and `rattle/metrics_block` after `#88`/`#90`/`#95`/`#110`: stop serializing the entire unflushed tenant ring on every query, wire `metrics_block::Index::select` label postings into `Reader::judge`, and fix cross-scope `LATE_OR_LAGGED` bleed, `BlockCache::insert` OOM mutation, `Codec::Raw` page reads, `LocalFs::list` `.staging/` leaks, and `Index::get` error mapping.

Non-goals: changing rolled-up gauge query semantics (`rattle/metrics_store/README.md:89` intentionally treats a rolled-up gauge as the last sample of its bucket so raw blocks and rollups return identical cross-series answers; over-time gauge reductions belong in a new query operator if ever needed), changing the block format to `MB04` or adding ranged footer/page HTTP GETs (tracked in [Ranged footer and page reads for metrics_store](/quest/m3/store-ranged-block-reads.md)), or unifying the Rust `native_ffi` driver with `metrics_server` (tracked in [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m4/store-linux-logged-fs.md)).

## Plan

- **Eliminate full-tenant ring drafting on every query (`rattle/metrics_store/src/{engine,flush}.rt`):**
  - In `Engine::read` (`engine.rt:536-557`), skip unflushed ring drafting completely when `range` does not overlap any unflushed ring timestamps (e.g., historical queries over older windows).
  - When `range` does overlap the unflushed ring, filter by the requested `ScopeSelector` / metric name / matcher before building `metrics_block::Draft` (or read matching series directly into the reader) instead of encoding every series and event of the entire tenant on every query.
- **Wire `metrics_block::Index::select` label postings into `Reader::judge` (`rattle/metrics_store/src/reader.rt`):**
  - Replace the brute-force linear scan over every chunk header in every page (`reader.rt:251-277`) with `Index::select` using the query's scope/metric/label filters so selective queries skip non-matching pages (while still preserving `DataQuality` marking for `OVERFLOW_FOLDED`, `OVERFLOW_EXCLUDED`, and `TYPE_MISMATCH_SKIPPED` on matching scopes/metrics).
- **Fix remaining correctness, OOM, and FFI edge bugs:**
  - `rattle/metrics_store/src/history.rt:163`: attribute `fresh.conflicts` per scope/series instead of marking every unrelated cumulative scope in the batch `LATE_OR_LAGGED`.
  - `rattle/metrics_store/src/cold.rt:286-298`: keep `BlockCache::insert` state-immutable on OOM (reserve/allocate before removing any existing entry for `key`, and account for key length and vector capacity in budget checks).
  - `rattle/metrics_store/native_ffi/driver.rs:815-819`: respect `index.codec()` in `raw_page` so `Codec::Raw` blocks return raw bytes instead of failing inside `zstd::decompress`.
  - `rattle/metrics_store/native_ffi/object_store.rs:59-72,191-214`: exclude `.staging/` inside `LocalFs::list` when `prefix == ""` (for `Grant::Root`) instead of relying on callers to filter `.blk` suffixes.
  - `rattle/metrics_block/src/index.rt:315-316`: preserve `BlockError::Limit` from `make_page_offsets` instead of mapping all errors to `BlockError::Allocation`.
- **Verification:**
  - Add targeted regression tests in `tests/metrics_store.rs`, `tests/metrics_store.mjs`, and `tests/metrics_block.rs` covering: historical queries skipping ring drafts, `Index::select` page skipping vs full-scan equivalence, per-scope `LATE_OR_LAGGED` isolation, OOM-immutability on `BlockCache::insert` overwrite, `Codec::Raw` reads, `LocalFs::list("", None)` excluding `.staging/`, and `Index::get` `BlockError::Limit`.
  - Regenerate and publish MIR across `metrics_block`, `metrics_store`, and affected downstream crates; pass `nix develop --command just ci`.

## Required

- [Fix metrics_store clock/admit bugs, O(N) dedup DoS, BlockCache eviction, and native_ffi edges](/quest/m2/store-durability-and-cache-hardening.md) - settles `BlockCache`, `Engine::admit`, and `DedupCheckpoint` before reshaping query/reader paths

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux
