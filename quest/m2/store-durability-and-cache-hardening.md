# [M] Fix metrics_store clock/admit bugs, O(N) dedup DoS, BlockCache eviction, and native_ffi edges

## Goal

Fix the verified clock-jump, partial-duplicate admission, dedup-DoS, cache-budget/performance, and `native_ffi` durability bugs in `rattle/metrics_store` on `main`: keep `Engine::advance_clock` / `admit` / `restore` coherent, replace per-request `O(65,536)` linear scans in `DedupCheckpoint` and `O(N^2)` eviction / uncached footers in `BlockCache` using `fallible_allocations`-safe data structures, and harden `native_ffi/{disk,object_store}.rs`.

Non-goals: unifying `NativeLogStore`/`LocalFs`/`StoreDriver` into Rattle (tracked by [issue #94](https://github.com/moq-dev/metrics/issues/94) and [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m4/store-linux-logged-fs.md)), deduplicating `native_ffi/zstd.rs` (handled in [Delete metrics_store_linux, deduplicate zstd FFI, and collapse tests/sim](/quest/m2/retire-store-linux-and-collapse-sim.md)), fixing full-ring query drafts or wiring `Index::select` (tracked in [Fix metrics_store full-ring query drafts, wire Index::select postings, and fix quality/FFI bugs](/quest/m2/store-query-hotpath-and-correctness.md)), changing `unframe` to truncate nonzero CRC mismatches (which must stay fail-closed as `StoreError::Corrupt`), or adding Tier-B PCM reader-lease proofs (`/quest/m4/store-pcm-reader-lease-proofs.md`).

## Plan

- **Clock, admission, and recovery consistency (`rattle/metrics_store/src/{engine,codec,durable,history}.rt`):**
  - Update `self.now_ms = self.now_ms.max(now_ms)` inside `Engine::advance_clock` (`engine.rt:164`) so subsequent flushes and `marked_ms` never lag behind `ring`'s clock.
  - Pass effective `now = CollectorTime::new(self.now_ms.max(now_ms))` consistently in `Engine::admit` (`engine.rt:173`) and `Engine::take` (`engine.rt:215`).
  - In `Engine::admit` (`engine.rt:186`), pass only fresh (non-store-duplicate) batches to `ring.can_admit_all` so post-restart retries of multi-batch envelopes do not charge `delta_heap` or hit `Stale` for batches `self.dedup` already skips in `take()`.
  - Initialize `self.marked_ms` coherently across `restore()` (leaving `flush.rt:93`'s `at < self.since_ms` inclusive at `at == since_ms` so a drop in the same millisecond after a flush is never silently skipped).
  - Keep `codec::unframe` (`codec.rt:96-103`) strictly fail-closed (`StoreError::Corrupt`) on any full-length nonzero CRC mismatch (preserving `tests/metrics_store.rs:1213` `damage_is_refused_and_never_cut_off`), limiting torn-tail truncation on `is_last == true` strictly to provably unwritten tails (short header/payload, or a partial header followed strictly by zero bytes to EOF).
  - Optionally add a defensive `.min(first.ts_ms)` clamp in `history.rt:178` (`stage_series`, matching `engine.rt:281`) even though `metrics_wire` already rejects `start_ms > ts_ms` at decode/construction time.
- **Eliminate `O(N)` dedup DoS and `O(N^2)` cache eviction without weakening `Allows.antt` (`rattle/metrics_store/src/{dedup,cold}.rt`):**
  - Replace the 4× per-request linear scans over up to 65,536 `Vec<RequestDedup>` entries (`request_known`, `has_request_room`, `tick`, `remember_request` in `dedup.rt:144-160`) and linear emitter scans (`dedup.rt:96-114`) with a `fallible_allocations`-safe indexed structure (such as an open-addressed hash table / `Table` + expiry ring or `metrics_live`'s skip-list `Order` — **not** `BTreeMap` removal/iteration, which pinned Rattle does not guarantee OOM-safe), preserving exact checkpoint serialization, `Allows.antt` (`("", no_more)` + `fallible_allocations`), and leaving `forgotten_watermark_ms` driven solely by `coverage` so `Engine::take` never skips `settle()`.
  - Refactor `BlockCache` (`cold.rt:180-258`) using a `fallible_allocations`-safe indexed LRU structure (e.g., slab + intrusive doubly-linked list + open-addressed index, avoiding `BTreeMap::remove`) to evict **before** inserting (never transiently exceeding `self.budget`), eliminate `O(N)` lookup and `O(N^2)` eviction scans, and cache decoded `Index` metadata alongside block bytes so cache hits avoid re-decoding footers on every read.
- **Harden `native_ffi` durability edges (`rattle/metrics_store/native_ffi/{disk,object_store}.rs`):**
  - `disk.rs:84-97, 153-162`: sync parent directory unconditionally when first opening a segment (avoiding skipped `sync_directory` if an earlier create crashed before dir sync) and sync directory on `remove`.
  - `object_store.rs:169-210, 260-285`: sync parent directory after `LocalFs::delete` and `LocalFs::delete_prefix`; keep whole-path-segment prefix isolation across all backends (`LocalFs`, `MockStore`, `HttpObjectStore` — never matching sibling prefixes like `tenant/ab` for `tenant/a`); and validate/filter `HttpObjectStore::list` responses against `canonical` and `start_after`.
- **Verification:**
  - Add regression tests in `tests/metrics_store.rs` and `tests/metrics_store.mjs` for: `advance_clock` + flush `marked_ms`, post-restart multi-batch `admit` with partial duplicates, `DedupCheckpoint` at scale (e.g. 10k requests + OOM sweep), `BlockCache` strict budget invariant + LRU eviction order + cached `Index`, and `HttpObjectStore::list` out-of-prefix / pre-cursor filtering.
  - Keep `#![never_panics]`, `#![total]`, and function-level `("", no_more)` / `fallible_allocations` in `rattle/metrics_store/specs/Allows.antt`; regenerate and upload MIR (`metrics_store` and downstream dependents) and pass `nix develop --command just ci`.

## Required

- [Fix metrics_ring histogram eviction/admit bugs and metrics_live group, backfill, OOM, and keyframe bugs](/quest/m2/ring-and-live-correctness-hardening.md) - avoids `metrics_store/mir/sources.sha256` collisions from concurrent `metrics_ring` MIR regeneration
- [Delete metrics_store_linux, deduplicate zstd FFI, and collapse tests/sim](/quest/m2/retire-store-linux-and-collapse-sim.md) - removes `metrics_store_linux` and deduplicates `native_ffi/zstd.rs` first so this quest doesn't patch dead copies

## Related

- [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m4/store-linux-logged-fs.md) - inherits the hardened `NativeLogStore`/`LocalFs` durability contract

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux
