# [S] Raise distinct-series Prometheus ingest throughput

## Goal

Reach 200–400 MB/s per x86-64 core on the `prw2-distinct` and `prometheus-distinct` workloads in `just bench-ingest`. Both have 1,024 series and one point per series. Preserve grant checks, refusal order, exact dictionary admission, heap and request budgets, allocation safety and wasm32 parity.

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` full hot-path physics suite): keep optimizing the parsers and batch builder on a single core instead of adding ingest worker threads, pack batches by their active dictionary, and share labels across points.

Optimize group lookup and construction on one core. On an AMD Ryzen 9 9950X, gated `perf record` attributed 14–15% of samples to byte comparison, another 7–8% to comparing series keys, and 7–8% to wire group insertion. Profile comparisons of common key prefixes and the remaining eight allocations per new series. Keep full key comparisons and stable first-use order under hostile input.

At the reported maximum clock of 5.76 GHz, 200 MB/s allows 28.8 cycles per byte. Gated `perf stat` over 4,096 requests counted 48.91 billion instructions for 179,703,808 PRW2 bytes and 51.83 billion for 263,987,200 text bytes. At those instruction counts the target requires 9.45 and 6.82 instructions per cycle respectively. The runs sustained 4.72 and 3.26. Reduce work per series and measure again.

Compare at least five alternating pairs through `quest gate` with the same optimized translation, and report medians and ranges for all ingest workloads. Verify valid, truncated and mutated requests byte for byte against the previous decoders. Run allocation refusal sweeps, heap bounds, native and wasm32 parity, affected MIR proofs and publication, and `nix develop --command just ci`.

Use these regression baselines from [#189](https://github.com/moq-dev/metrics/pull/189) on the same CPU class. Five alternating gated rounds measured decode through drop, in median MB/s [range]. All eight original workloads cleared 200 MB/s.

| Workload | Main 3908f828 | #189 |
|---|---:|---:|
| prw2 | 90.58 [50.49–91.44] | 310.16 [203.57–318.36] |
| prw2-distinct | 87.20 [75.38–88.29] | 92.23 [82.25–100.20] |
| prometheus | 160.81 [158.56–163.31] | 365.66 [343.81–371.41] |
| prometheus-distinct | 118.78 [117.34–120.11] | 127.71 [122.49–130.66] |
| openmetrics | 136.26 [132.84–137.40] | 229.35 [223.00–237.40] |
| protobuf | 118.62 [117.54–122.01] | 235.80 [221.66–237.71] |
| json | 252.09 [245.40–254.09] | 382.73 [369.39–390.69] |
| valid-bounds | 198.90 [192.60–200.85] | 411.05 [275.12–417.67] |
| exponential | 198.78 [188.16–200.15] | 411.60 [219.49–421.69] |
| explicit | 39.13 [37.74–39.89] | 513.70 [332.05–530.43] |

Keep descriptor-last protobuf requests in the profile. With the metric name after the data, five alternating pairs measured 228.16 [178.01–240.57] MB/s on gauges and 503.54 [286.07–532.16] on explicit histograms. The field cursor took 10.02% and 7.61% of sampled cycles respectively, including sibling scans.

## Related

- [Ring memory and steady-state ingest](/quest/m3/perf-ring-and-wire.md) - coordinates changes to batch insertion and validation
- [Ingest routes](/quest/m3/ingest-adapters.md) - mounts the parsers on the HTTP server
- [Native Rattle benchmarks](/quest/m5/native-rattle-benchmarks.md) - ports the Rust harness

## Hosts

- linux - Rattle proving, MIR regeneration and gated profiling
