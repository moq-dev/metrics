# [M] Eliminate O(V) fan-out and wheel pile-up in metrics_live

## Goal

Push `rattle/metrics_live` toward single-core hardware limits for incremental materialized views and synchronized window expiry:
- Cut `just bench-live` 20-view per-sample apply cost from the measured **1,792 ns/sample** (~9,850 cycles/sample on 5.5 GHz x86-64) to **≤ 400 ns/sample** (≥ 4.5× speedup).
- Cut synchronized 10,000-series expiry latency from the measured **7.7–8.7 ms** (11 ms on Neoverse-V3) to **≤ 1.5 ms** (≥ 5× speedup), with zero heap allocations on steady-state histogram merges and expiries.

Non-goals: weakening `metrics_live`'s `#![never_panics]`, `#![total]`, `no_more` / `fallible_allocations`, or grant/scope confinement proofs, or changing `ML01` frame binary compatibility.

## Plan

The frozen benchmark in [#171](https://github.com/moq-dev/metrics/pull/171) adds 80 distinct absent metric names to the same spread traffic, keeping the matching views fixed. Use the emitted benchmark's `--focused` flag for the three timed workloads. Build with the same `just bench-live` recipe on each side, retain the executables and run them alternately through one gate on the same core. The 20-view spread apply measurement includes expiry between ticks. The synchronized column is the median of the per-run median advances before the next second, excluding frames.

On an Intel Core Ultra 7 270K Plus P-core (48 KiB L1d, 3 MiB L2, shared 36 MiB L3, up to 5.5 GHz), the targets allow at most 2,200 cycles/sample and 825 cycles/series for simultaneous expiry. A 24-byte index entry per series and view costs 4.8 MB across 20 views or 24 MB across 100, before the members and their rings. Sequential access alone touches about 7.5 or 37.5 distinct 64-byte lines per sample just for these tables. A baseline `perf stat` counted 234M cache misses across 1.2M samples including setup, ingest and teardown. The baseline profile put 8.9% of cycles in `Evaluator::take` and 8.2% in `MetricView::find` across all three workloads. Profile again after each change.

Five alternating pairs per step except where noted, median [min, max]. Compare only within a row on this shared host.

| Change | 20 spread ns/sample | 20 synchronized expiry µs | 100 spread ns/sample |
| --- | --- | --- | --- |
| Recycled points and sparse merge | 2157 [1869, 2693] → 1648 [1461, 1927] | 9269 [8786, 10491] → 7024 [6624, 7881] | 3094 [2617, 3837] → 2630 [2410, 3666] |
| Covered intervals in place | 1502 [1483, 1670] → 1382 [1330, 1456] | 6691 [6399, 6840] → 5872 [5630, 6117] | 2343 [2275, 2564] → 2169 [1946, 2645] |
| Eager per-delta lookup (reverted, 5 AB + 5 BA) | 1399.5 [1294, 1553] → 1404.5 [1263, 1610] | 5722.5 [5328, 6744] → 5728 [5404, 6163] | 2168.5 [1929, 2555] → 2072.5 [1790, 2434] |
| Before review vs frozen baseline | 2879 [1980, 3388] → 2098 [1486, 2274] | 13369 [9572, 13772] → 7501 [5863, 8799] | 3725 [2987, 4888] → 3284 [2113, 4255] |
| After review vs frozen baseline | 1867 [1767, 2160] → 1583 [1298, 2313] | 8832 [8492, 12667] → 5894 [5773, 8087] | 2585 [2310, 3305] → 2110 [1966, 2699] |
| With #147 on both sides (5 AB + 5 BA) | 2106 [1858, 4050] → 1512 [1369, 2003] | 10113 [8539, 16519] → 6227.5 [5788, 9964] | 3222 [2590, 4071] → 2595 [2049, 5782] |

The ten pairs against 5d50eed use the same committed-frame ring on both sides. Median within-pair reductions were 31.5% for spread apply (10/10 wins), 37.9% for synchronized expiry (10/10), and 20.6% for 100 views (9/10). All runs are included. Frame times were 87.5 [69, 146] → 87.5 [77, 122] µs for 20 spread views, 126.5 [96, 197] → 133.5 [104, 219] µs for synchronized expiry and 87.5 [74, 122] → 110 [91, 156] µs for 100 views. Both targets remain open.

The five pairs after review and before #147 include right-sizing buffers on slot reuse and preserving scratch space through scale recovery. Median within-pair reductions were 15.4% for spread apply (4/5 wins), 33.3% for synchronized expiry (5/5), and 18.4% for 100 views (5/5). Frame construction rose from 75 [74, 90] to 88 [72, 120] µs for 20 spread views, from 108 [106, 143] to 126 [113, 183] µs for synchronized expiry and from 80 [72, 102] to 99 [93, 121] µs for 100 views. Preserve the separate frame measurement.

Eagerly calling `first_after` once per histogram delta before scanning all views helped 100 views (median paired reduction 4.8%) but lost 7 of 10 spread pairs at 20 views (median paired increase 1.9%). Resolve once **on demand** with the subscriber index, including tails and joins. Verify the cursor before passing on the borrowed point and preserve the missing-point path. The ring point handle is separate work.

Quantile views now keep only the runs needed to undo each point, reuse their buffers, and merge both signs at the common scale and wider zero interval. A covered contiguous interval updates in place. Keep the per-sign `MAX_BUCKETS` bound for hostile sparse offsets, and preserve the zero-allocation update/expiry tests. Frame construction still materializes a checked sketch per dirty quantile group. Measure the cost of the remaining copies into each view before sharing their ownership across windows.

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` full hot-path physics suite):
- Route `IngestDelta`s through an inverted metric-name index and per-series subscriber list. Reject keeping O(V) fan-out as view count grows. Steady-state routing must cost O(matching views).
- Use reusable sorted sparse run buffers capped at `MAX_BUCKETS` per sign. Reject unbounded dense arrays and allocating a fresh merged sketch on every update or expiry.

Remaining work

- **1. Inverted view routing (`rattle/metrics_live/src/{engine,view,route}.rt`):**
  - Replace the per-delta scan with a metric-name index and compact per-series subscriber lists. The current query grammar matches metric names exactly and allows wildcard scopes. Keep a separate list for any wildcard metrics. Bound the index by configured views and ring slots, never by all metric names ever observed.
  - Preserve all loss paths. Include excluded and mismatched overflow, joins, ends, eviction after the key stops resolving, slot reuse, lag/rebuild and idle views. Scope-wide drop marks reach every affected plan regardless of name. Check against the seeded subscription churn test and the independent scan.
  - Handle losses in `Engine::absorb` before filtering by subscribers. After each committed frame, an eviction may need to reach a tenant's views and tails even when no view saw the series. Keep the tenant lookup independent of series membership and consult tenant marks even on a drain with no matching points. See [tenant loss attribution](/quest/m3/live-ring-tenant-loss-attribution.md).
  - Avoid re-parsing/allocating `Scope` via `Scope::parse` on already-validated ring scopes during `route::place_in` (`route.rt:27-35, 95-122`).
- **2. Fuse `Evaluator::take` + `Member::settle` & specialize `Fold` (`rattle/metrics_live/src/{evaluator,member,fold,exact}.rt`):**
  - Fuse `member.insert()` and `self.settle(id)` (`evaluator.rt:169-173`, `member.rt:128-134, 176-184`) into a single state transition so gauge updates perform 1 `unrank` + 1 `ExactSum` transition instead of subtracting and immediately re-adding the unchanged old gauge value.
  - Replace the monolithic `Fold` struct (embedding `ExactSum`, `extrema`, `distinct` and `Buckets` regardless of operator) with an operator-specialized `Fold` enum so `sum`/`avg`/`count` views stay compact and cache-resident.
  - Add a zero-alloc fast path in `ExactSum` / `Member::value()` (`member.rt:240-260`, `exact.rt:7-130`) so integer sums and `delta(10s)` gauge checks do not heap-allocate a 288 B `ExactSum` on every step, and avoid copying 288 B `[0u64; 36]` onto the stack per float group during `Table::refresh` (`group.rt:272-292`).
- **3. Fast ordered index & hierarchical timing wheel (`rattle/metrics_live/src/{order,wheel,group,frame}.rt`):**
  - Optimize `Order` (`order.rt:10-87`): track `self.top_level` instead of descending from hardcoded `HEIGHT - 1 = 9` on small lists, pack node links more tightly, and add single-pass `upsert`/`decrement_or_remove` so extremum updates (`fold.rt:156-166`) take 1 traversal instead of 4 (`get_mut` + `remove` + `get_mut` + `insert`). Use O(1) hash lookup for equality keys in `Table::names` and `folded`, preserving ordered iteration of `Table::names` for keyframes and top-k by key.
  - Replace the 512-slot single-level timing wheel (`wheel.rt:5, 33, 67-108` — whose slot width degrades to 59 ms at 30 s, 1,758 ms at 15 m, and 19.7 min at 7 d, causing slot pile-up and repeated unexpired rescans plus 64-bit `due_ms / width_ms` divisions on every sample) with a power-of-two hierarchical timing wheel (bit-shift slot indexing, zero divisions, millisecond precision for short windows, zero unexpired-member rescanning).
  - Optimize `Frame::decode` (`frame.rt:134-143, 191-236`) to use `u32::from_le_bytes`/`u64::from_le_bytes` slices instead of byte loops and validate UTF-8 once.
- **4. Verification & physics hillclimb:**
  - Use `just bench-live` (both spread and synchronized 10k-series expiry, plus a 100-view fan-out workload) as the frozen harness.
  - Gate every optimization with ≥ 5 alternating A/B trials via `quest gate`, reporting median and range, and revert non-wins.
  - Verify bit-exact differential equivalence against the independent scan oracle, OOM refusal sweeps, and wasm32 parity in `tests/metrics_live.{rs,mjs}`; regenerate and publish MIR and pass `nix develop --command just ci`.

## Related

- [Pack Tier-1 ring memory and eliminate hot-path ingest and wire overhead](/quest/m3/perf-ring-and-wire.md) - supplies the ring point handle in `IngestDelta::Point` and `metrics_sketch` trusted copy/merge helpers
- [Expose fallible bounded collection operations in std::collections](https://github.com/kixel-ai/rattle/issues/109) - upstream BTreeMap removal/iteration support tracked alongside `#142` and `#246`

## Hosts

- linux - Rattle proving, MIR regeneration, and benchmark hillclimbing require Linux
