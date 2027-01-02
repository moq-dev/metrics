# [M] Reach 5× on metrics_store ingest

## Goal

Cut store-engine ingest CPU (`Engine::prepare` plus `commit_append`, excluding disk sync) to at most a fifth of what it took at ab626155, on both 10,000-series benchmarks of `just bench-store`. So far it takes 1/2.4 without live readers and 1/2.0 with them.

Direct ring reads, recovery in at most 200 ms and shared block directories have landed. Log size on `ingest_151` must stay at or below 677,472 bytes.

## Plan

Medians of five alternating pairs on an Intel Xeon 6975P-C that other jobs shared, in ns/sample:

| Benchmark | ab626155 | Now | Goal |
|---|---:|---:|---:|
| `ingest_10k` | 2,078 | 865 | 416 |
| `ingest_10k_live` | 2,256 | 1,141 | 451 |
| `ingest_151` | 577 | 360 | - |

- The profile is flat. No function takes over 8% of its samples, and encoding the benchmark's own frames is part of them. First time `prepare` and `commit_append` apart from that, by phase: frame decoding, placement, ring writes, record encoding and coverage.
- Expect gains only from doing less per sample across these phases, such as resolving a group's series once per frame. Frame decoding and ring layout belong to [Pack Tier-1 ring memory and eliminate hot-path ingest and wire overhead](/quest/m3/perf-ring-and-wire.md), so measure again after it lands.
- `needs_catch_up` in `metrics_store/src/engine.rt` never clears. After one eviction, import or recovery, the process stays on the slower path, which no benchmark shows. Add one that evicts first, then clear the flag once the ring and coverage agree again.
- Gate each step on at least five alternating pairs through `quest gate`, and revert those without a gain. Keep the crash and HA simulations, restart regressions, refusal sweeps and wasm32 parity.

## Related

- [Pack Tier-1 ring memory and eliminate hot-path ingest and wire overhead](/quest/m3/perf-ring-and-wire.md) - owns the decoding and ring share of ingest
- [Finish direct range evaluation](/quest/m3/perf-range-evaluation.md) - folds the columns that ring and block reads return
- [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) - runs this engine on more cores

## Hosts

- linux - Rattle proving, MIR regeneration, and benchmark verification require Linux
