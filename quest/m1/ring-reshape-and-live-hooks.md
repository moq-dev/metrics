# [M] Reshape metrics_ring with pooled overflow, string interning, unified histograms, and O(1) live hooks

## Goal

Refactor `rattle/metrics_ring` after PR #9 lands so `metrics_live` can attach in true O(1) without full-slab scans, leaf prefixes stop over-reserving 16× phantom overflow slots, duplicate histogram arithmetic (`histogram.rt`) is deleted in favor of `metrics_sketch::ExpHistogram`, and fixed-table string interning simplifies both RAM usage and the formal conservation/memory-bound proofs in Issue #16.

Non-goals: proving the theorem-level conservation and memory-bound invariants (owned by `/quest/m1/ring-conservation-and-bounds-proofs.md`) or building materialized query views (`/quest/m1/incremental-views.md`).

## Plan

- **Delete duplicate histogram math:**
  - Remove `rattle/metrics_ring/src/histogram.rt` and operate directly on `metrics_sketch::ExpHistogram` (ingested from `metrics_wire` v3), reusing `metrics_sketch`'s proven `merge` and `sub_delta` with identical zero-threshold and scale semantics.
- **Two disjoint fixed slabs (`exact` + `overflow`):**
  - Replace upfront per-prefix `max_overflow_names * max_overflow_series_per_name` slot reservation with two separate fixed-capacity slabs: `exact_series` and `overflow_series`, plus a per-prefix overflow series cap.
  - Leaf prefixes reserve zero overflow slots until they actually overflow, while disjoint slabs guarantee exact series can never starve overflow capacity.
- **Bounded string/symbol interning arena:**
  - Store metric names, label keys, and label values in a bounded, fixed-capacity string/symbol pool allocated upfront in `HotRing::new` (reference-counted on series insert/evict), replacing cloned per-series `String`s and hand-estimated allocator doubling heuristics (`text_bytes`, `run_bytes`) with exact fixed-table byte accounting and O(1) integer symbol comparisons.
- **O(1) prefix series index & `IngestDelta` hooks for `metrics_live`:**
  - Link exact series onto their `Prefix` node (`first_series`, alongside `first_overflow` and `first_event`) so prefix-scoped backfills and queries visit only matching prefixes rather than scanning `0..max_series`.
  - Expose a bounded `IngestDelta` stream (or observer callback) from `HotRing::ingest` and `sweep` reporting per-series point additions, counter resets, `EndOfSeries`, and evictions (with series key + delta value) so `metrics_live` updates active views in O(1) per sample.
- **Verification:**
  - Preserve `#![never_panics]`, `#![total]`, and `specs/Allows.antt` fallible-allocation freedom across the crate.
  - Verify against PR #9's 24-seed hostile traffic and counting-allocator harness, benchmark RSS at 10,000 active leaf broadcasts (verifying elimination of phantom overflow reservation), and test `IngestDelta` delivery + `first_series` traversal across Rust, WasmGC, and LLVM wasm32.

## Required

- [Proven hot ring and per-prefix cardinality bounds (metrics_ring)](/quest/m1/hot-ring-and-cardinality.md) - lands the initial `metrics_ring` implementation before this reshape
- [Rewrite metrics_wire on wire v3 (series-grouped) with proven end-to-end round-trip](/quest/m0/wire-v3-series-grouped-codec.md) - supplies v3 `Batch` and unified `metrics_sketch::ExpHistogram`

## Related

- [Prove Delta conservation, no-fake-increase, and memory bounds for metrics_ring](/quest/m1/ring-conservation-and-bounds-proofs.md) - proves conservation and memory theorems over this reshaped `HotRing`
- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - consumes `first_series` and `IngestDelta` hooks

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
