# [M] Make live histogram merging canonical across straddling thresholds and clean up live hygiene

## Goal

Eliminate silent, permanent histogram quantile corruption on window expiry in `metrics_live` when `zero_threshold > 0` straddles a coarsened bucket boundary, make live and range histogram aggregates canonical and permutation-invariant, and clean up minor `metrics_live` allowance/cache hygiene:

- Maintain the `Buckets` invariant that `merged` always equals the direct projection of every live point at `(scale, threshold)` so `Buckets::take` is an exact subtraction without silent cross-bucket erasure.
- Rebuild canonically in `merge_again` (first pass finds `(min_scale, max_threshold)`, second pass projects directly from original points and restarts from originals if capacity forces a coarser scale).
- Clean up stale `fallible_allocations` entries, `Evaluator::plan_due`'s dead `Result`, and idle `Routes::{exact,overflow}` caches.

Non-goals: implementing direct columnar `histogram_quantile` folding ([Finish direct range evaluation](/quest/m3/perf-range-evaluation.md)) or multi-frame `metrics_serve` streaming ([Refactor metrics_serve to multi-frame keyframe+delta Groups and split SUBSCRIBE/FETCH](/quest/m3/moq-serve-multiframe-and-fetch.md)).

## Plan

Decided 2027-01-02 (`Orchestrator:`, `claude-opus-5-6` advice):
- ✅ **Detect straddling `zero_boundary` on scale drops in `Buckets::add` / `Runs::combine` (not in `Buckets::take`) and rebuild canonically in `merge_again`:** Keeping `merged` equal to the direct projection of every live point at `(scale, threshold)` guarantees `take` is always an exact subtraction. Only a scale drop after buckets were folded into `zeros` breaks that invariant — specifically when `merged` has folded zeros and `(old_boundary - 1) >> shift >= new_boundary`, including capacity-driven scale drops inside `combine`'s retry loop. Rebuilding canonically in two passes (restarting pass 2 from original points whenever capacity forces a coarser scale, bounded by 25 scales) also eliminates add-order divergence (rejected: straddle checking only in `take`, which cannot tell whether a point's counts went into `zeros` and either misses corruption or forces O(n) rebuilds on boundary expiries while incremental rebuilds can reintroduce the bad state).

- **1. Reproduce & fix `Buckets` straddling-threshold corruption (`rattle/metrics_live/src/{fold,histogram,evaluator}.rt`):**
  - Add a failing regression test in `tests/metrics_live.rs` first: ingest `H1(scale=1, zero_threshold=0.0, pos=[(2,1)])`, `H2(scale=1, zero_threshold=2.9, pos=[(3,1)])`, `H3(scale=0, zero_threshold=0.0, pos=[(5,1)])`, then expire `H1` — verify `quantile(0.0)` and `quantile(0.25)` match a fresh `MetricView` (`~2.828`, not `0.0`) both before and after keyframes.
  - Track whether buckets were folded into `zeros` (or detect when `merged.threshold.bits() > 0` and a scale drop in `add`/`combine` — including capacity-driven drops inside `combine`'s retry loop — satisfies `(old_boundary - 1) >> shift >= new_boundary`) and call `self.lose()` so `merge_again` repairs before emitting any frame.
  - Update `merge_again` to perform a two-pass canonical merge: pass 1 computes `(min_scale, max_threshold)` across all live points in the group; pass 2 projects every live point directly into `(scale, threshold)`. If bucket capacity forces a coarser scale during pass 2, restart pass 2 from the original points at the coarser scale (bounded by `SCALES = 25` iterations, never folding incrementally on top of already-folded zeros). Check `settle_buckets`'s clearing of `is_lost` so a `lose()` during rebuild cannot leave the quantile empty until the next expiry.
- **2. Permutation & randomized oracle tests (`tests/metrics_live.rs`, `tests/metrics_server_core.rs`):**
  - Add a randomized add/expire property test comparing incremental `MetricView` against a fresh canonical merge across mixed scales, `zero_threshold`s, and capacity-driven scale drops (including OOM refusal sweeps).
  - Extend `range_histogram_order_sensitivity_matches_reference` (from `#205`) across all input permutations, asserting identical answers across permutations and exact range == reference agreement.
- **3. Minor `metrics_live` hygiene (`rattle/metrics_live/src/{evaluator,engine}.rt`, `rattle/metrics_live/specs/Allows.antt`):**
  - Change `Evaluator::plan_due` (`evaluator.rt:319-322`) to return `()` and remove `evaluator::impl-Evaluator::plan_due` (plus any `Runs::clear`, `Buckets::clear`, `Fold::forget_buckets`, `Table::forget_buckets` entries that pinned Rattle now proves `no_more`) from `rattle/metrics_live/specs/Allows.antt`.
  - In `Routes::forget` (`engine.rt:118-125`), clear `self.exact` and `self.overflow` when `self.names.is_empty()` so transient metric views do not leave per-slot subscriber caches allocated when idle.
- **4. Verification:**
  - Regenerate affected MIR (`snek prove --write --affected metrics_live`), upload missing packages (`snek upload`), and pass `nix develop --command just ci`.

## Related

- [Finish direct range evaluation](/quest/m3/perf-range-evaluation.md) - direct `histogram_quantile` folding will build on this canonical merge invariant
- [Refactor metrics_serve to multi-frame keyframe+delta Groups and split SUBSCRIBE/FETCH](/quest/m3/moq-serve-multiframe-and-fetch.md) - downstream consumer of `metrics_live`

## Hosts

- linux - Rattle proving, MIR regeneration, and contract/parity tests run on Linux
