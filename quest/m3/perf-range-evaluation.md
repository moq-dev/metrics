# [M] Finish direct range evaluation

## Goal

Finish the **≥ 10×** cut of range query evaluation and JSON latency against cff53048 for every aggregation, with the same answers as the live views. [#188](https://github.com/moq-dev/metrics/pull/188) reached 18.3× for a global sum and 6.9× for a sum by 512 regions. [#194](https://github.com/moq-dev/metrics/pull/194) made a grouped max 2.4× and a global max 3.2× faster than replay.

Non-goals: the store read path and recovery, which stay in [the store engine quest](/quest/m3/perf-store-engine-and-query-path.md).

## Plan

Work in `rattle/metrics_server_core/src/{columns,evaluate,text,answer}.rt`.

- ✅ `min` and `max` now fold over ordered columns, preserving admission and staleness semantics. Five gated A/B pairs on an AMD Ryzen 9 9950X measured grouped max at a 25.32 ms median versus 60.25 ms for replay, with 18.01–138.89 ms and 44.40–96.17 ms ranges under concurrent load. Global max measured 13.67 ms versus 43.99 ms medians.
- ✅ Grouped answer rendering and cleanup now beat the 5.848 ms (10× against cff53048's 58.478 ms) `answer + JSON` target by pre-formatting step timestamps once, buffering ASCII point formatting into a reused 4 KiB `Vec<u8>`, and streaming direct-fold rows straight into the output `String`. Five gated A/B pairs on an AMD Ryzen 9 9950X against `a32ba355` measured grouped `sum by (region)` `answer + JSON` at 4.086 ms median (4.015–4.505 ms) versus 7.168 ms (7.004–7.514 ms), 14.3× against cff53048 (and `LONG_RANGE=1` grouped sum at 4.976 ms versus 10.540 ms; grouped gauge `max` at 2.506 ms versus 4.863 ms). Full grouped-sum simulated HTTP dropped from 16.992 ms (16.252–18.326 ms) to 14.610 ms (14.341–17.138 ms); the remaining ~10.5 ms is in the store read path ([the store engine quest](/quest/m3/perf-store-engine-and-query-path.md)).
- ✅ `top-k`, `count_distinct`, and `events | count` now fold directly over ordered columns while preserving seeded tie-breaking, keyed-set, missing-label, staleness, reset, and refusal contracts. Five gated A/B pairs on an AMD Ryzen 9 9950X measured `answer + JSON` for `topk(10, value) by (region)` at 2.064 ms median (1.837–3.100 ms) versus 36.241 ms (35.007–48.384 ms, 17.56×), `count_distinct(region)` at 0.347 ms (0.296–0.372 ms) versus 10.752 ms (10.248–11.473 ms, 30.98×), and `events('a/**') | count | every 1s` at 0.019 ms (0.017–0.021 ms) versus 0.055 ms (0.049–0.062 ms, 2.90×; 99.98% of the ~100 ms HTTP total is store event scanning, out of scope here).
- `histogram_quantile` remains a replay path (61.2 ms median, 60.8–66.4 ms grouped; 52.4 ms, 48.7–57.0 ms global on an AMD Ryzen 9 9950X) and still needs the ≥ 10× cut against cff53048. Share the canonical histogram merge logic with `metrics_live` through a borrowed-run interface rather than duplicating `Runs::combine` (building on canonical target-`(min_scale, max_threshold)` projection from [Make live histogram merging canonical across straddling thresholds and clean up live hygiene](/quest/m3/live-histogram-canonical-merge-and-expiry.md) so range and live answers are permutation-invariant across differing scales and zero thresholds), and address the per-sample untrusted-block validation cost (`StoredHistogram::restore` / `raw_bucket_index`) without weakening validation or proofs.
- Keep ties, staleness, resets and returning series equal to `reference` in `sim.rt`, and keep every answer limit.
- Measure with `just bench-range` through `quest gate`, at least five alternating pairs per step, and revert steps without a gain. Regenerate and publish MIR and pass `nix develop --command just ci`.

## Related

- [Fix metrics_store hot-path bugs, direct ring reads and recovery seeding](/quest/m3/perf-store-engine-and-query-path.md) - supplies the columns
- [Make live histogram merging canonical across straddling thresholds and clean up live hygiene](/quest/m3/live-histogram-canonical-merge-and-expiry.md) - establishes canonical permutation-invariant histogram merging shared with range evaluation

## Hosts

- linux - Rattle proving, MIR regeneration, and benchmark verification require Linux
