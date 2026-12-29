# [M] Reshape metrics_ring with pooled overflow, string interning, unified histograms, and O(1) live hooks

## Goal

Refactor `rattle/metrics_ring` after PR #9 lands so `metrics_live` can attach in true O(1) without full-slab scans, leaf prefixes stop over-reserving 16× phantom overflow slots, duplicate histogram arithmetic (`histogram.rt`) is deleted in favor of `metrics_sketch::ExpHistogram`, and fixed-table string interning simplifies both RAM usage and the formal conservation/memory-bound proofs in Issue #16.

Non-goals: proving the theorem-level conservation and memory-bound invariants (owned by `/quest/m1/ring-conservation-and-bounds-proofs.md`) or building materialized query views (`/quest/m1/incremental-views.md`).

## Plan

- **Delete duplicate histogram math:**
  - Remove `rattle/metrics_ring/src/histogram.rt` and operate directly on `metrics_sketch::ExpHistogram` (ingested from `metrics_wire` v3), reusing `metrics_sketch`'s proven `merge` and `sub_delta` with identical zero-threshold and scale semantics.
- **Two disjoint fixed slabs (`exact` + `overflow`) with tenant-fair overflow floor:**
  - Replace upfront per-prefix `max_overflow_names * max_overflow_series_per_name` (16-slot) reservation with two separate fixed-capacity slabs: `exact_series` and `overflow_series`.
  - Guarantee cross-tenant Delta conservation by reserving a minimal **per-`(metric_name, kind)` all-labels-folded (`__other__`) overflow floor up to `max_overflow_names`** (plus matching symbol-pool bytes) per top-level tenant quota (never per leaf broadcast), while letting any overflowing prefix borrow additional per-label overflow slots dynamically from the shared `overflow_series` pool up to its per-prefix cap. When the shared overflow pool is full, a prefix falls back cleanly to its tenant's reserved `(metric_name, kind)` `__other__` floor (and if a new child prefix cannot be admitted, folds into its ancestor's floor) so one noisy tenant can never exhaust another tenant's Delta folding across multi-metric schemas such as `moq.*`.
- **Bounded string/symbol interning arena:**
  - Store metric names, label keys, and label values in a bounded, fixed-capacity string/symbol pool allocated upfront in `HotRing::new` (reference-counted on series insert/evict), replacing cloned per-series `String`s and hand-estimated allocator doubling heuristics (`text_bytes`, `run_bytes`) with exact fixed-table byte accounting and O(1) integer symbol comparisons.
- **O(subtree) prefix traversal & `IngestDelta` hooks for `metrics_live`:**
  - Link exact series onto their `Prefix` node (`first_series`, alongside `first_overflow` and `first_event`) AND link child prefixes onto their parent (`first_child` / `next_sibling`) so both direct (`/*`) and recursive (`/**`) backfills enumerate only matching descendant prefixes and walk both `first_series` and `first_overflow` without scanning `0..max_series` or `0..max_prefixes`.
  - Expose an `IngestDelta` mutation feed from `HotRing::ingest` and `sweep` covering **both exact and overflow series** (point added, counter reset, `EndOfSeries`, series evicted) **and structured events** (`EventStored { event_key, prefix }`, `EventEvicted`) — either via a synchronous observer callback (zero loss in native Rattle) or a bounded ring buffer with an explicit sticky `lagged: bool` + counter on overflow that instructs `metrics_live` to rebuild affected views from the ring's prefix index rather than silently losing evictions during a large TTL sweep.
- **Startup recovery support for `metrics_store`:**
  - Expose `HotRing::set_forgotten_ms(ts_ms)` and `seed_cumulative_baseline(scope, name, labels, start_ms, last_val)` so `metrics_store` can seed active cumulative baselines from the newest Tier 2 micro-blocks on restart and mark older unseen streams baseline-only (preventing false spikes on deploy/restart).
- **Verification:**
  - Preserve `#![never_panics]`, `#![total]`, and `specs/Allows.antt` fallible-allocation freedom across the crate.
  - Verify against PR #9's 24-seed hostile traffic and counting-allocator harness plus a noisy-neighbor multi-tenant overflow stress test (proving tenant A flooding prefixes cannot cause tenant B's Delta samples to drop), benchmark RSS at 10,000 active leaf broadcasts, and test `IngestDelta` delivery (including `EventStored`, overflow series updates, `lagged` overflow handling) and `first_child`/`first_series`/`first_overflow` traversal across Rust, WasmGC, and LLVM wasm32.

## Required

- [Proven hot ring and per-prefix cardinality bounds (metrics_ring)](/quest/m1/hot-ring-and-cardinality.md) - lands the initial `metrics_ring` implementation before this reshape
- [Rewrite metrics_wire on wire v3 (series-grouped) with proven end-to-end round-trip](/quest/m0/wire-v3-series-grouped-codec.md) - supplies v3 `Batch` and unified `metrics_sketch::ExpHistogram`

## Related

- [Prove Delta conservation, no-fake-increase, and memory bounds for metrics_ring](/quest/m1/ring-conservation-and-bounds-proofs.md) - proves conservation and memory theorems over this reshaped `HotRing`
- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - consumes `first_series` and `IngestDelta` hooks

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
