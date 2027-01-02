# [M] Serve the 10,000-series native PromQL histogram panel in bounded batches

## Goal

Serve the native quantile case in `just bench-promql` through HTTPS for 10,000 series, 240 steps of 15 seconds and 20 warmup samples. Preserve exact repeated-instant results, grant confinement and the independent work, memory and JSON limits.

## Plan

[PR #172](https://github.com/moq-dev/metrics/pull/172) added the frozen benchmark, keyed projections and columnar output. [PR #179](https://github.com/moq-dev/metrics/pull/179) admits the numeric panels and 500 ungrouped series through the server. The 10,000-series rate fixture uses exact integer runs. Sustained fractional counters still need direct additions and may exceed the work budget at that size. The remaining one-bucket histogram fixture costs at least 2,600,000 × (64 + 64) = 332,800,000 bytes (317.4 MiB) in Gather before labels, above 256 MiB. The evaluator also refuses the full input. Keep both limits.

1. Consume the store's ordered batches of complete series from one snapshot. Restore histogram runs only for matching windows. Account for all live input, partial groups, temporary merges and suffixes. `Gather` charges a histogram point 64 bytes plus its runs, but the decoded point alone exceeds 128. In both `push` and `measure` in `gather.rt`, charge the size and capacity it really retains, including merge space, or keep compact columns until evaluation. Keep the shared 16,777,216 work units across batches. Reduce actual visits and merges until the panel fits.
2. Fold live values in encounter order per step. Preserve direct left-to-right floating sums, including overflow, interval starts, kind ties, staleness and warning flags. Never join partial floating sums across batches. Fail the whole request on any refusal.
3. Add this panel to the two-reader HTTPS scale check in `tests/metrics_server/large-promql.mjs`. Check peak memory and time in at least five alternating gated pairs. Keep instant differentials, allocation sweeps, hostile mutations, grant proofs, `promtool test rules`, published MIR and `nix develop --command just ci` including x86-64 server tests.

## Related

- [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) - reader concurrency and streamed response budgets

## Hosts

- linux - Rattle proving, MIR regeneration, Prometheus oracle and native server scale checks
