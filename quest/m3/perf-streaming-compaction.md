# [M] Stream compaction without re-sorting and parallelize page compression

## Goal

Eliminate whole-block buffering, redundant re-sorting, redundant decoding/hashing, and single-threaded compression in `metrics_compact`, `metrics_store` compaction, and `metrics_server` flush/compaction:
- Raise compaction throughput by **≥ 5×** and cut peak compaction RAM by **≥ 4×** (eliminating 256 MiB whole-block uncompressed buffering and `BlockBuilder` re-sorting).
- Eliminate redundant `Index::open` re-decoding in `Compactor::{plan, stranded, expired}` and redundant full-block SHA-256 verification on already-verified cached blocks.
- Parallelize page compression across available worker cores during both flush and compaction.

Non-goals: changing compaction merge/rollup/retention semantics or weakening `metrics_compact`'s proven provenance, rollup conservation, or `MayGo` pruning invariants.

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` full hot-path physics suite):
- ✅ **Add a streaming pre-sorted `BlockWriter` to `metrics_block`, merge input dictionaries upfront, and merge event tallies into canonical heap order:** Today `Merger` (`rattle/metrics_compact/src/merge.rt:120-147, 200-203`) emits `EventCount` rollup series in `close_events` before the chunk heap runs and deep-clones every series' scope/metric/labels into `BlockBuilder`, buffering up to 256 MiB uncompressed in RAM and re-sorting everything. Merging the already-sorted input dictionaries upfront (`O(D)` k-way merge) fixes every dictionary ID before the first event or chunk page is written, and feeding `EventCount` tallies into the same canonical k-way heap order as chunk series lets `BlockWriter` stream finished event and granule pages immediately with `O(inputs + 1 page)` RAM (rejected: keeping `BlockBuilder` in compaction and shrinking `CompactConfig::max_bytes` as a memory crutch).

- **1. Streaming pre-sorted `BlockWriter` with upfront dictionary merge (`rattle/metrics_block`, `rattle/metrics_compact/src/{merge,happen}.rt`):**
  - Build the final sorted `Dictionary` upfront via an `O(D)` k-way merge of the input block footers' already-sorted dictionaries (including any `EventCount` rollup metric/label strings) so raw event pages (which come first in a block) and granule pages can emit final dictionary IDs immediately without buffering the whole block.
  - Add a streaming `BlockWriter` to `metrics_block` that accepts the finalized dictionary, streams raw event pages first, then verifies monotonic canonical order on each pushed chunk series (`O(1)` comparison against the previous key) and yields each completed granule page immediately for compression.
  - Merge `EventCount` rollup series (`close_events`, `merge.rt:200-203, 254-257`) into the k-way heap in canonical `(scope, class, metric, labels)` order alongside chunk series (covering rollups with events in scope `z` alongside metrics in scope `a`), eliminate deep-cloning every series' `Scope` (`Scope::parse`), metric `String`, and labels via `Name::of` (`happen.rt:134-148`) when borrowing from input heads, and eliminate double `Scope::parse` + double label/event sorting in `Happenings` (`happen.rt:18-109`).
- **2. Disjoint columnar fast path in `metrics_compact` (`rattle/metrics_compact/src/{head,points,rollup}.rt`):**
  - Detect the common case where input chunks for a series in a raw merge are strictly disjoint in time (`prev.last_ms < next.first_ms`): concatenate/stream columnar timestamps and values directly without unpacking into row-oriented `Vec<Point<S>>`, allocating heap `Slots` buffers for `sort_by_time` (`points.rt:24-29, 144-235`), restoring/re-encoding `StoredHistogram` runs twice, or re-running 10-pass `Values::reals` decimal trials!
  - Pre-reserve vectors in `Head::supply` (`head.rt:38-44`) and `fuse()` (`rollup.rt:189-221`), and fuse gauge rollup `gather` + `lift` + `fuse` into a single pass instead of 3 sequential `Vec` allocations.
- **3. Eliminate redundant footer re-decoding & cached-block SHA-256 (`rattle/metrics_store/src/compact.rt`, `rattle/metrics_compact/src/plan.rt`):**
  - Ensure `Compactor` retains parsed `BlockInfo` / `Arc<Index>` across `plan()`, `stranded()`, and `expired()` (building cleanly on `m3/store-ranged-block-reads.md`) so `Compactor::infos()` never re-decodes wire footers on every call or under the store lock during `expire()`.
  - Remove redundant full-block `verify(block)` SHA-256 inside `Compactor::add_cached()` (`compact.rt:100-112`) for blocks already verified on cache admission, and avoid rebuilding `picked = picked.union(...)` from scratch on every loop iteration in `plan_rollup` / `plan_merges` (`plan.rt:160, 211`).
- **4. Multi-core parallel page compression (`rattle/metrics_store/src/press.rt`, `rattle/metrics_server/src/{compaction,store}.rt`):**
  - Extend `Press` (and `BlockWriter`) to emit batches of independent raw granule pages so `moq-metrics` compresses pages in parallel across worker threads (each using its thread-local `ZSTD_CCtx`) and seals pages in deterministic order.
- **5. Verification & physics hillclimb:**
  - Add a frozen compaction benchmark (merging 16 raw blocks / 10k series + 1m rollup with mixed scopes and events) measuring MB/s, wall time, and peak RSS via `quest gate` (≥ 5 alternating A/B trials, reverting non-wins). Any Rust benchmark harness added here is tracked for native-Rattle porting in [Rewrite benchmarks in native Rattle](/quest/m5/native-rattle-benchmarks.md).
  - Preserve every `metrics_compact` / `metrics_store` formal proof, random history differential oracle, crash/OOM refusal sweeps, and wasm32 parity; regenerate and publish MIR and pass `nix develop --command just ci`.

## Required

- [Ranged footer and page reads for metrics_store](/quest/m3/store-ranged-block-reads.md) - settles `MB04` `Compactor` tail/page APIs and `page_items` sizing before streaming compaction builds on them

## Related

- [Accelerate metrics_block digests, zstd reuse, flat arenas, and multi-posting selection](/quest/m3/perf-block-codec-and-digests.md) - supplies thread-local `ZSTD_CCtx` reuse and fast digests
- [Upgrade blocks to MB05 with compressed delta footers and selective chunk decoding](/quest/m3/perf-block-mb05-footer-and-selective-decode.md) - pairs with streaming `BlockWriter` to emit `MB05` chunk offset tables and compressed footers directly

## Hosts

- linux - Rattle proving, MIR regeneration, and multi-core benchmark hillclimbing require Linux
