# [M] Finish direct range evaluation

## Goal

Finish the **≥ 10×** cut of range query evaluation and JSON latency against cff53048 for every aggregation, with the same answers as the live views. [#188](https://github.com/moq-dev/metrics/pull/188) reached 18.3× for a global sum and 6.9× for a sum by 512 regions. [#194](https://github.com/moq-dev/metrics/pull/194) made a grouped max 2.4× and a global max 3.2× faster than replay.

Non-goals: the store read path and recovery, which stay in [the store engine quest](/quest/m3/perf-store-engine-and-query-path.md).

## Plan

Work in `rattle/metrics_server_core/src/{columns,evaluate,text,answer}.rt`.

- ✅ `min` and `max` now fold over ordered columns, preserving admission and staleness semantics. Five gated A/B pairs on an AMD Ryzen 9 9950X measured grouped max at a 25.32 ms median versus 60.25 ms for replay, with 18.01–138.89 ms and 44.40–96.17 ms ranges under concurrent load. Global max measured 13.67 ms versus 43.99 ms medians.
- Grouped answers remain unmet. Rendering and cleanup take 6.5 ms for 122,880 points, with 6.17–7.70 ms across five gated A/B pairs, against the 5.8 ms target. The 48-byte one-shot sizing experiment was reverted after it showed no reliable gain and over-reserved admission-charged memory. The full grouped-sum response remains 15.1 ms at the median and 6.9× against the cff53048 baseline, below the 10× goal. Profile and cut the per-point rendering and cleanup work.
- `top-k`, histograms, distinct and event counts remain replay paths. Five gated A/B pairs measured grouped top-k at 32.7 ms median (31.6–36.0 ms), count-distinct at 11.5 ms (10.9–12.4 ms), histogram quantile at 64.9 ms (46.2–126.1 ms), and event count at 105.6 ms end to end (97.9–134.0 ms). Fold each over ordered columns or measure and document why it does not pay while preserving the live ordering and keyed-set contracts.
- Keep admission order, ties, staleness, resets and returning series equal to `reference` in `sim.rt`, and keep every answer limit.
- Measure with `just bench-range` through `quest gate`, at least five alternating pairs per step, and revert steps without a gain. Regenerate and publish MIR and pass `nix develop --command just ci`.

## Related

- [Fix metrics_store hot-path bugs, direct ring reads and recovery seeding](/quest/m3/perf-store-engine-and-query-path.md) - supplies the columns

## Hosts

- linux - Rattle proving, MIR regeneration, and benchmark verification require Linux
