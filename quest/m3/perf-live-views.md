# [M] Reduce per-member work in live windows and synchronized expiry

## Goal

On the frozen `just bench-live` workloads, bring spread apply for 20 views down to **400 ns/sample** and synchronized expiry over 10,000 series to **1.5 ms**. Keep steady histogram merges and expiries allocation-free. Preserve bit-exact results, ML01 compatibility, grant and scope confinement, totality, panic freedom and fallible allocation.

## Plan

[PR #190](https://github.com/moq-dev/metrics/pull/190) routes points by metric and ring slot and events by kind, fuses updates, specializes group state, packs ordered links and schedules deadlines on a radix wheel. The 80 additional absent names now cost little. Both absolute targets remain open.

Five alternating pairs on one Intel Core Ultra 7 270K Plus P-core per comparison, median [min, max]. Compare within rows only. The 20-view spread measurement includes expiry between ticks. The synchronized measurement excludes frame construction.

| Change | 20 spread ns/sample | 20 synchronized expiry µs | 100 spread ns/sample |
| --- | --- | --- | --- |
| Subscriber routing | 1305 [1106, 1492] → 1271 [1039, 1291] | 5806 [5609, 6296] → 4956 [4928, 5599] | 2043 [1768, 2340] → 1236 [1079, 1557] |
| Fused update and folds | 1157 [1004, 1176] → 1001 [834, 1069] | 4287 [4036, 4440] → 4048 [4020, 4432] | 1181 [1151, 1234] → 1021 [855, 1067] |
| Ordered links, names and frame reads | 1229 [1196, 1338] → 1087 [1016, 1196] | 5285 [5078, 6013] → 5221 [5183, 5443] | 1270 [1058, 1448] → 1156 [1013, 1573] |
| Wheel alone (exploratory) | 1087 [1036, 1132] → 1069 [1041, 1147] | 5104 [4941, 5350] → 5270 [5000, 5511] | 1061 [1045, 1129] → 1076 [1043, 1151] |
| Wheel and active window update vs ordered index | 1038 [1031, 1078] → 1029 [990, 1127] | 4937 [4757, 5654] → 4469 [4326, 4981] | 1051 [1022, 1075] → 1058 [1003, 1232] |
| Through wheel vs d257c67b | 2242 [1627, 2363] → 1450 [1267, 1835] | 7693 [7172, 7913] → 6040 [5625, 6184] | 2984 [2687, 4035] → 1501 [1374, 1717] |
| Event routing | 1360 [1230, 1788] → 1534 [1158, 1890] | 5715 [4587, 6468] → 6052 [5638, 6693] | 1314 [1029, 1877] → 1492 [1181, 1816] |
| Event routing repeat | 1243 [1030, 1552] → 1316 [992, 1627] | 5491 [4497, 6189] → 5387 [4727, 6026] | 1320 [1031, 1434] → 1209 [1008, 1423] |
| Final vs d257c67b | 1348 [1224, 2511] → 985 [868, 1071] | 6726 [5902, 7163] → 5137 [4740, 5278] | 2263 [2211, 2687] → 987 [904, 1010] |

Frame construction was timed separately.

| Change | 20 spread µs | 20 synchronized µs | 100 spread µs |
| --- | --- | --- | --- |
| Subscriber routing | 76 [72, 88] → 79 [71, 83] | 115 [107, 119] → 111 [101, 125] | 95 [92, 101] → 91 [86, 132] |
| Fused update and folds | 63 [60, 68] → 60 [54, 60] | 79 [73, 94] → 73 [70, 80] | 73 [69, 90] → 66 [63, 72] |
| Ordered links, names and frame reads | 76 [71, 84] → 74 [73, 78] | 117 [113, 141] → 116 [110, 123] | 102 [99, 114] → 96 [91, 101] |
| Wheel alone (exploratory) | 72 [68, 76] → 70 [66, 76] | 110 [100, 120] → 109 [98, 118] | 86 [84, 95] → 89 [83, 97] |
| Wheel and active window update vs ordered index | 69 [68, 83] → 72 [66, 77] | 100 [90, 127] → 106 [91, 122] | 84 [79, 110] → 95 [84, 115] |
| Through wheel vs d257c67b | 121 [101, 124] → 95 [86, 100] | 166 [145, 171] → 153 [145, 156] | 129 [125, 155] → 122 [114, 131] |
| Event routing | 85 [84, 108] → 97 [84, 113] | 147 [104, 167] → 155 [148, 160] | 115 [90, 144] → 130 [111, 158] |
| Event routing repeat | 88 [61, 101] → 87 [67, 92] | 137 [109, 177] → 127 [110, 148] | 115 [80, 118] → 107 [85, 121] |
| Final vs d257c67b | 88 [84, 118] → 73 [71, 75] | 139 [120, 152] → 129 [108, 141] | 112 [106, 127] → 100 [91, 105] |

The frozen inputs have no events. Across five alternating pairs with 100 unrelated metric subscriptions and one matching event plan, median absorb time fell from 521 [499, 652] to 399 [366, 584] ns/event. Each run used 40 fresh rings with eight batches of 128 events per ring, without evictions. The two metric-only comparisons of this step were mixed. The 20-view spread medians rose in both, while expiry and 100 views moved in opposite directions across runs. The gain for this step is in event dispatch.

The focused cycles profile, including setup and ingestion, put 14.0% in `Evaluator::transition`, 8.5% in `Evaluator::take`, 7.9% in ordered search and 4.6% in `Engine::absorb`. The earlier 10.8% in `MetricView::find` disappeared from the top functions. Even the fastest retained wheel trial exceeds both budgets.

- At 5.5 GHz, 1.5 ms allows about 190 cycles per expiring member. The harness has roughly 43,500 window memberships across counters, gauges and histograms. The emitted x86-64 `Member` is 192 bytes, and each ring entry is 32 bytes. Sixteen slots per full ten-sample window plus the members alone take about 29 MiB of a shared 36 MiB L3, before histogram runs, ring storage or indexes. Measure moving cold per-series state out of the update path and sharing time-ordered entries across compatible windows. Account for joins, per-view budgets, late points, differing admission times and independent recovery.
- Spread apply allows 2,200 cycles per sample for about six matching plans plus expiry between ticks. Profile the cost of repeated histogram copies and ordered extrema searches. Keep the sparse per-sign `MAX_BUCKETS` bound and full comparisons on keyed hashes. Preserve tenant marks on every drain and eviction attribution independent of series membership.
- Build both sides with the same `just bench-live` recipe. Alternate retained executables with `--focused` through one `quest gate` on one core for at least five pairs per change. Keep only measured gains, reporting median and range for both targets, 100 views and frame construction. Check the independent scan, subscription churn, allocation refusal and wasm32 parity, regenerate and publish affected MIR and run `nix develop --command just ci`.

## Related

- [Pack Tier-1 ring memory and speed up steady-state ingest](/quest/m3/perf-ring-and-wire.md) - ring point handles and histogram copy costs

## Hosts

- linux - Rattle proofs, MIR regeneration and profiling
