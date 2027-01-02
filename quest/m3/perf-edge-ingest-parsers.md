# [S] Share series labels and finish edge ingest batch packing

## Goal

Reach 200–400 MB/s per x86-64 core for PRW 2.0, Prometheus/OpenMetrics text and OTLP ingest. Preserve validation, grant checks, wire invariants, heap bounds, request budgets and refusal precedence. HTTP routing belongs to the ingest adapters.

[PR #154](https://github.com/moq-dev/metrics/pull/154) shortened the scans, borrowed unescaped text and removed padded JSON lengths. It kept the original batch boundaries and refusals. On a shared Ryzen 9 9950X, the eight decode-through-drop cases together took 14.1% less time at the paired median (7.0–30.0% less across 26 alternating pairs). No median hit the target.

| just bench-ingest workload | Original MB/s, median [range] | After #154 MB/s, median [range] |
|---|---:|---:|
| PRW2 | 48.3 [26.5–59.4] | 51.8 [26.0–70.8] |
| Prometheus | 88.3 [39.6–105.9] | 110.4 [66.5–140.2] |
| OpenMetrics | 81.2 [37.4–97.4] | 92.0 [62.3–111.5] |
| OTLP protobuf | 74.1 [42.0–88.3] | 82.3 [56.9–103.1] |
| OTLP JSON | 143.5 [86.5–173.8] | 174.1 [107.1–215.1] |
| Exponential, valid bounds | 112.6 [66.5–146.0] | 138.4 [79.7–183.3] |
| Exponential, half invalid bounds | 105.2 [50.8–123.1] | 138.6 [96.1–169.9] |
| Explicit histogram | 24.8 [16.9–30.5] | 26.3 [15.8–30.5] |

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` full hot-path physics suite): keep optimizing the parsers and batch builder on a single core instead of adding ingest worker threads, pack batches by their active dictionary, and share labels across points.

Proposed in [PR #154](https://github.com/moq-dev/metrics/pull/154) from its measurements, as the way to get there (`Orchestrator:` chose to land the packing change by itself):

- Use [#183](https://github.com/moq-dev/metrics/pull/183)'s `Batch::push_series` and `push_point` for repeated keys. Discard the group index at each batch boundary. Prepare labels once per PRW2 TimeSeries and move them only when creating a group.
- Merge resource and instrumentation labels once per OTLP scope. Preserve point conflicts, resource prefixes, omissions and budget charges. Share the base across up to 163 expanded explicit histogram samples. Measure allocations on repeated series and large label sets. Profile remaining sibling scans when protobuf descriptors come last.
- Revisit the conservative OTLP rollover estimate in `metrics_otlp/src/export.rt` for ordinary points and explicit expansions together. It still budgets 128 + 160 bytes to preserve existing batch boundaries. The wire now charges 132 per group plus 8–136 per point. Verify admission one byte either side of a full batch, including a 163-sample expansion.
- Track distinct active dictionary strings in `metrics_prom/src/collect.rt` across every group, resetting on rollover. Isolate the observable packing change from the other optimizations. Today `repeated_series_keep_the_same_batch_charges` shows that interleaved a, b, then 430 a samples split into two batches and fail with `max_batches = 1`. Update that example to expect one batch and document the change to batch IDs and admission. Cover both PRW2 and text with interleaved series and exact limit tests.
- Re-run the frozen benchmark in at least five alternating pairs through `quest gate`. Report medians and ranges, retaining only measured wins. Compare randomized valid, mutated and truncated requests against the prior decoders byte for byte, accounting for the isolated packing change. Keep the Rattle proofs, allocation sweeps, heap tests and wasm32 parity, publish affected MIR and run `nix develop --command just ci`.

## Related

- [Ring memory and steady-state ingest](/quest/m3/perf-ring-and-wire.md) - coordinates changes to batch insertion and validation
- [Ingest routes](/quest/m3/ingest-adapters.md) - mounts the parsers on the HTTP server
- [Native Rattle benchmarks](/quest/m5/native-rattle-benchmarks.md) - ports the Rust harness

## Hosts

- linux - Rattle proving, MIR regeneration and benchmarks
