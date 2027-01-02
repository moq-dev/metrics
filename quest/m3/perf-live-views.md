# [M] Eliminate O(V) fan-out, histogram churn, and wheel pile-up in metrics_live

## Goal

Push `rattle/metrics_live` toward single-core hardware limits for incremental materialized views and synchronized window expiry:
- Cut `just bench-live` 20-view per-sample apply cost from the measured **1,792 ns/sample** (~9,850 cycles/sample on 5.5 GHz x86-64) to **≤ 400 ns/sample** (≥ 4.5× speedup).
- Cut synchronized 10,000-series expiry latency from the measured **7.7–8.7 ms** (11 ms on Neoverse-V3) to **≤ 1.5 ms** (≥ 5× speedup), with zero heap allocations on steady-state histogram merges and expiries.

Non-goals: weakening `metrics_live`'s `#![never_panics]`, `#![total]`, `no_more` / `fallible_allocations`, or grant/scope confinement proofs, or changing `ML01` frame binary compatibility.

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` full hot-path physics suite):
- ✅ **Route `IngestDelta`s through an inverted metric-name index + per-series subscriber list instead of O(V) fan-out:** In `bench-live`, 13 of 20 views ignore every sample yet every `IngestDelta` probes all 20 dense `Index` tables (4.8 MiB of cache misses). Indexing active views by metric name (plus wildcard list) and maintaining a compact per-series matching-view subscription list cuts update work to `O(matching_views)` (rejected: keeping O(V) fan-out as view count grows).
- ✅ **Replace per-sample/per-expiry `ExpHistogram` allocations with reusable ping-pong sparse run buffers capped at `MAX_BUCKETS`:** Synchronized expiry of 10k series currently triggers 6,666 `ExpHistogram::sub_delta` calls (~6–7 ms of the 8.7 ms total), each allocating/reallocating an unreserved `Vec<BucketRun>`, running full `validate()`, and freeing the previous merged histogram. Because `ExpHistogram` bounds run count (`≤ 160` per sign) rather than offset span (scale 20 offsets span ±1.1B, `metrics_sketch/src/mapping.rt:8-9, 233-243`), an unbounded dense array would OOM on wide sparse inputs; instead, keeping two pre-allocated reusable sorted `Vec<BucketRun>` buffers (capped at `MAX_BUCKETS` per sign, swapping in place — optionally using a tiny fixed dense fast path only when `max_offset - min_offset <= 512`) eliminates steady-state heap traffic while remaining strictly `O(MAX_BUCKETS)` bounded and bit-exact (rejected: unbounded dense arrays; immutable per-sample `merge`/`sub_delta` clones).

- **1. Inverted view routing & direct ring point lookup (`rattle/metrics_live/src/{engine,view,route}.rt`):**
  - Replace the linear `for view in &mut self.views` loop (`engine.rt:176-179`) with a metric-name index (mapping exact metric names to matching view indices, plus a separate wildcard-metric list) and a compact per-series subscriber list so steady-state updates visit only views that match the series.
  - Avoid `ring.first_after(key, cursor - 1)` binary search per view on every histogram sample (`view.rt:171, 269-274`): use the point handle from `IngestDelta::Point` (or resolve once per delta in `Engine::absorb` before dispatching to views).
  - Avoid re-parsing/allocating `Scope` via `Scope::parse` on already-validated ring scopes during `route::place_in` (`route.rt:27-35, 95-122`).
- **2. Fuse `Evaluator::take` + `Member::settle` & specialize `Fold` (`rattle/metrics_live/src/{evaluator,member,fold,exact}.rt`):**
  - Fuse `member.insert()` and `self.settle(id)` (`evaluator.rt:169-173`, `member.rt:128-134, 176-184`) into a single state transition so gauge updates perform 1 `unrank` + 1 `ExactSum` transition instead of subtracting and immediately re-adding the unchanged old gauge value.
  - Replace the monolithic ~576 B `Fold` struct (`fold.rt:30-42` embedding `ExactSum` + `extrema` + `distinct` + 336 B `Buckets` regardless of operator) with an operator-specialized `Fold` enum so `sum`/`avg`/`count` views stay compact and cache-resident.
  - Add a zero-alloc fast path in `ExactSum` / `Member::value()` (`member.rt:240-260`, `exact.rt:7-130`) so integer sums and `delta(10s)` gauge checks do not heap-allocate a 288 B `ExactSum` on every step, and avoid copying 288 B `[0u64; 36]` onto the stack per float group during `Table::refresh` (`group.rt:272-292`).
- **3. Reusable zero-alloc histogram run accumulator (`rattle/metrics_live/src/fold.rt`):**
  - Replace `Buckets` allocating fresh `ExpHistogram`s on every sample and expiry (`fold.rt:59-92`) with reusable ping-pong sorted `Vec<BucketRun>` scratch buffers capped at `MAX_BUCKETS` per sign (merging/subtracting in place without re-allocating or re-running untrusted `validate()`, and optionally taking a bounded dense fast path only when `max_offset - min_offset <= 512` with automatic sparse fallback), preserving exact bit-identical quantile results against the oracle in `tests/metrics_live.rs` and bounding memory even for scale-20 ±1.1B offset spans.
  - Avoid per-view `bare(histogram)` → `ExpHistogram::from_runs` re-validation and cloning when multiple views track the same histogram series.
- **4. Fast ordered index & hierarchical timing wheel (`rattle/metrics_live/src/{order,wheel,group,frame}.rt`):**
  - Optimize `Order` (`order.rt:10-87`): track `self.top_level` instead of descending from hardcoded `HEIGHT - 1 = 9` on small lists, pack node links more tightly, and add single-pass `upsert`/`decrement_or_remove` so extremum updates (`fold.rt:156-166`) take 1 traversal instead of 4 (`get_mut` + `remove` + `get_mut` + `insert`). Use O(1) hash lookup for `Table::names`/`folded` (exact equality keys that do not require sorted iteration).
  - Replace the 512-slot single-level timing wheel (`wheel.rt:5, 33, 67-108` — whose slot width degrades to 59 ms at 30 s, 1,758 ms at 15 m, and 19.7 min at 7 d, causing slot pile-up and repeated unexpired rescans plus 64-bit `due_ms / width_ms` divisions on every sample) with a power-of-two hierarchical timing wheel (bit-shift slot indexing, zero divisions, millisecond precision for short windows, zero unexpired-member rescanning).
  - Optimize `Frame::decode` (`frame.rt:134-143, 191-236`) to use `u32::from_le_bytes`/`u64::from_le_bytes` slices instead of byte loops and validate UTF-8 once.
- **5. Verification & physics hillclimb:**
  - Use `just bench-live` (both spread and synchronized 10k-series expiry, plus a 100-view fan-out workload) as the frozen harness.
  - Gate every optimization with ≥ 5 alternating A/B trials via `quest gate`, reporting median and range, and revert non-wins.
  - Verify bit-exact differential equivalence against the independent scan oracle, OOM refusal sweeps, and wasm32 parity in `tests/metrics_live.{rs,mjs}`; regenerate and publish MIR and pass `nix develop --command just ci`.

## Related

- [Pack Tier-1 ring memory and eliminate hot-path ingest and wire overhead](/quest/m3/perf-ring-and-wire.md) - supplies the ring point handle in `IngestDelta::Point` and `metrics_sketch` trusted copy/merge helpers
- [Expose fallible bounded collection operations in std::collections](https://github.com/kixel-ai/rattle/issues/109) - upstream BTreeMap removal/iteration support tracked alongside `#142` and `#246`

## Hosts

- linux - Rattle proving, MIR regeneration, and benchmark hillclimbing require Linux
