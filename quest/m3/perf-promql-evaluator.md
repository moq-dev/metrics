# [M] Finish PromQL sliding windows and byte-budgeted admission

## Goal

Finish range evaluation for 10,000 input series at 240 steps of 15 seconds, including grouped rates, joins, regex filters and native and classic histogram quantiles. Also serve 500 ungrouped series at 240 steps when the answer fits in 64 MiB. Target 10–50× faster panels and at least 10× less peak memory. Preserve exact instant semantics, grant confinement, allocation refusal and hostile input limits.

## Plan

[PR #172](https://github.com/moq-dev/metrics/pull/172) freezes `just bench-promql`, replaces sorted insertion with keyed open addressing, returns columnar matrices, advances plain selectors by cursor and precomputes direct group membership. The server sorts only matrix headers. Keep the remaining work here until the large fixtures pass.

Five alternating pairs on a shared x86-64 Linux Ryzen 9 9950X, generated Rust at opt-level 3. Each panel below has 240 input series, 240 steps and 20 warmup points per series. Times are medians [min, max] in ms. Peak live heap excludes the immutable input. Speedup is the median of within-pair ratios. Baseline is the first frozen harness on #153. The 10,000-series and 500-series inputs were refused both before and after, so there is no timing claim at those sizes.

| Panel | Baseline ms | #172 ms | Paired speedup | Peak bytes before → after |
| --- | ---: | ---: | ---: | ---: |
| Grouped rate | 20.07 [19.25, 21.40] | 6.36 [6.14, 7.50] | 3.07× | 519,946 → 44,672 |
| Join | 26.72 [25.40, 27.22] | 23.27 [22.17, 24.00] | 1.15× | 585,378 → 202,434 |
| Regex and sum | 17.42 [16.56, 19.67] | 2.00 [1.78, 2.45] | 8.65× | 520,978 → 44,672 |
| Native quantile | 44.44 [42.59, 48.29] | 29.68 [25.55, 30.42] | 1.61× | 1,508,738 → 1,026,272 |
| Classic quantile | 24.07 [23.10, 24.37] | 6.31 [5.98, 6.54] | 3.85× | 534,392 → 50,048 |
| Raw | 16.62 [16.03, 17.87] | 1.44 [1.25, 1.46] | 11.66× | 27,407,456 → 1,860,960 |
| Topk and sum | 18.49 [17.82, 20.92] | 17.81 [17.16, 22.48] | 1.07× | 199,432 → 153,542 |

Remaining work, in safety order (Maintainer and Orchestrator decisions of 2027-01-02):

1. Eliminate remaining per-step intermediate label copies, especially joins. Use binary search for sorted label keys and an O(S log k) heap for topk, preserving order on ties. Restore store histograms only when needed. Measure each change against the frozen harness.
2. Advance window bounds incrementally. Use monotonic deques for min/max and two pointers for last, delta, idelta, irate and count where supported. Use prefix sums only for exact arithmetic. For rates, increases, over-time averages and sums, including histogram sums, preserve the direct left-to-right rounding and overflow at every step. Joining two partial sums changes the last bits on [1e16, 1, 1]. Keep direct addition wherever no bit-identical shortcut is established. Minimize histogram copies and preserve interval starts, whole-window delta rates and kind-change warnings.
3. Share generation-stamped Thompson frontiers across a selector. Measure exact, prefix, suffix and literal alternation paths. Avoid decoding glob patterns on every input character and clearing full scratch arrays for short patterns.
4. Bound input, intermediate, cache and output memory in bytes across the evaluator and server before lifting 1,024 series, 65,536 points or 65,536 output rows. Cover hostile wide labels, repeated scans, many empty series, live intermediate vectors and histogram growth. Keep MAX_WORK independently at 16,777,216, MAX_ANSWER at 64 MiB, MAX_QUERY_BYTES at 16 KiB, MAX_NFA_STATES at 512 and MAX_MATCH_STEPS at 16,384. Preserve keyed hashing for every peer-controlled name.
5. Run at least five alternating A/B pairs per step through `quest gate`, retain measured gains, and check the large panels. Keep seeded instant differentials, `promtool test rules`, hostile mutations, OOM sweeps and grant proofs. Regenerate and publish MIR and run `nix develop --command just ci` including the x86-64 server suite. The [native benchmark port](/quest/m5/native-rattle-benchmarks.md) covers this Rust harness.

## Related

- [Fix metrics_store hot-path bugs, direct ring reads, batch query eval, and recovery seeding](/quest/m3/perf-store-engine-and-query-path.md) - accelerates the raw-series scan feeding `metrics_promql`
- [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) - scales PromQL HTTP queries across cores with streaming response budgets

## Hosts

- linux - Rattle proving, MIR regeneration, `promtool` oracle verification, and benchmark hillclimbing require Linux
