# [M] Pack Tier-1 ring memory and speed up steady-state ingest

## Goal

Bring Tier-1 `metrics_ring` memory density and ingest throughput near hardware limits by fixing the root layout and algorithmic bottlenecks instead of compensating with larger rings or tiny batch caps:
- Cut Tier-1 RAM from the measured **116.3 B/sample** (`just soak`: 1,330 MiB for 12M samples) to **≤ 24 B/sample** (≥ 4.8× reduction).
- Cut `HotRing::ingest` single-core CPU cost from the measured **531 ns/sample** (`just bench-live` on 5.5 GHz x86-64, ~2,900 cycles/sample) to **≤ 120 ns/sample** (≥ 4.4× speedup), with zero steady-state heap allocations per batch.

Non-goals: weakening `metrics_ring` formal conservation, grant containment, or OOM-rollback proofs, relaxing wire frame byte ceilings (`MAX_FRAME_BYTES = 1 MiB`, `MAX_DECODED_BYTES = 2 MiB`), or changing wire v4 on-the-wire encoding.

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` full hot-path physics suite; `Orchestrator:`, byte-budgeted limits over static crutches):
- ✅ **Replace tagged 64 B `Ring<Point>` doubling buffers with typed chunked/columnar storage per `StreamKind`:** Every `Series` already fixes its `StreamKind`; storing a 64 B `Option<Point>` (39–47 B of redundant `PointValue` nested enum tags, per-slot `start_ms: Option<u64>`, and padding) inside a power-of-2 doubling `Vec<Option<Point>>` (2,048 slots for 1,200 points = 517.6 MiB empty in soak) accounts for 94% of Tier-1 RAM. Storing homogeneous fixed-size segments/typed rings without `Option<T>` wrappers and moving changes in interval starts to a sparse side list cuts RAM 5×–6× and L2/L3 cache traffic proportionally (rejected: keeping `Ring<Point>` and raising `--ring-bytes`; compressing Tier 1 on every append before fixing the uncompressed layout).
- ✅ **Replace static crutches (`MAX_BATCH_SAMPLES = 1024` stack coupling, `BATCH_WINDOW = 128`, `max_deltas = 4096` nuclear drop, `RECLAIM_SCAN = 64`) with byte-bounded and O(1) structures:** Keep `MAX_FRAME_BYTES = 1 MiB` and `MAX_DECODED_BYTES = 2 MiB` intact as genuine hostile-peer DoS bounds while decoupling ring scratch and dedup/delta capacity from artificial small constants (rejected: keeping small constants that force 10k-sample ticks into 10 batches and trigger full-view rebuilds).

- **3. Typed compact Tier-1 ring storage (`rattle/metrics_ring/src/`):**
  - Replace `Ring<Point>` (`ring.rt:8-13`, `series.rt:96-112, 159`) with typed per-`StreamKind` circular/segmented buffers (e.g., fixed-size chunks of 64–128 points or exact-capacity segments) storing raw `u64`/`i64`/`f64` values with no `Option<T>` wrapper, compact cursor storage (e.g. chunk base cursor + delta or packed parallel column), compact kind bits only where needed (zero overhead for uniform Delta/Gauge streams), and a sparse change list for `start_ms` (preserve #153 delta interval starts, including gaps and changing windows, without a full option in every slot).
  - Move `last_histogram: Option<ExpHistogram>` (112 B) and `histograms: Ring<Option<ExpHistogram>>` (40 B) out of `Series` (`series.rt:155-160`) into a histogram-only side arena indexed by series slot, shrinking non-histogram `Series` by 152 B and eliminating wasted `State` padding (`series.rt:127-141`).
  - Grow `Slab` (`slab.rt:193-203`) lazily instead of reserving all `max_series` slots (80 MiB at 100k cap) upfront, and size hash bucket arrays to powers of two so `head()` uses `& (cap - 1)` instead of 64-bit `% capacity` modulo (`slab.rt:154-156`, `symbol.rt:154`).
  - Preserve unflushed-point retention under capacity pressure (keep the #147 undo journal and outcome trace, preserve the pin guards and retention proofs from [#182](https://github.com/moq-dev/metrics/pull/182)).
  - Account for wire point staging when lifting the 1,024-sample limit. `metrics_wire/src/model.rt` still inserts earlier timestamps into a sorted vector, so a descending series shifts every prior point. Bound that cost before widening batches. The four-byte group index in `metrics_wire/src/batch.rt` uses 11 bits for a group number and five for the origin of a 32-entry block. Revisit the split and block size before allowing more than 2,048 groups. Keep immediate sorted access and stable ties. Compare ascending, descending and shuffled series and verify every allocation refusal leaves the batch unchanged.
- **4. Fast steady-state `HotRing::ingest` & crutch removal (`rattle/metrics_ring/src/`):**
  - Avoid `link_groups` double SipHash-1-3 (`table.rt:115-134, 399`) on the common fast path: when `Source`'s verified metadata keys appear in no peer label of the batch (so verified stamping cannot make two non-adjacent wire groups share one series identity), visit sibling groups in one linear pass over the logical ranks of the sorted wire group index; fall back to the stamped hash lookup only when a verified key overrides a peer label.
  - Eliminate double emitter lookup (`knows` + `welcome`, `table.rt:242, 363`), skip `tombstones.first(tag)` whenever `series.state.last.is_some()` (`table.rt:544-553`), and replace `RECLAIM_SCAN = 64` (`place.rt:19`) with an O(1) intrusive ended-series list so ended series are always reclaimed before dropping active cardinality.
  - Eliminate the per-batch 448 KiB heap `Journal` (`Vec<Op>`, 224 B/Op) and per-sample 176 B `Stats` copy (`table.rt:365, 421, 505`) on the steady-state fast path: reuse a ring-owned compact scratch journal across batches and pre-check capacity/budget so steady-state appends into existing series execute zero heap allocations and minimal undo recording while keeping full proven `Backpressure` atomicity.
  - Replace hardcoded `BATCH_WINDOW = 128` across **both** `rattle/metrics_ring/src/emitter.rt:4` and `rattle/metrics_store/src/dedup.rt:7,14` (updating `rattle/metrics_store/README.md` and bumping the persisted checkpoint format version for the wider dedup bitmap and preserving #151 resolved log replay) with a wider multi-word dedup window (e.g., ≥ 1,024 batches/run so 100 batches/s has ≥ 10 s retry tolerance), size `max_deltas` to absorb multi-batch ticks without nuclear `clear()` + full-view rebuilds (`delta.rt:38-45`), include the ring point slot/index in `IngestDelta::Point` for `metrics_live` to avoid binary searches, and decouple `HotRing`'s merge scratch from `MAX_BATCH_SAMPLES = 1024` (`table.rt:397-398`).
  - Carry checked dictionary storage or indices through to ingest so repeated scope, metric and label strings can share storage across decoded groups. Each group still owns its scope and metric name. Each label stores up to 24 bytes of key and value inline and uses one allocation for longer pairs. Preserve independent ownership of a returned batch, peer-label proofs, decoder byte accounting and refusal sweeps.

### Frozen baseline

Repeat the frozen `nix develop --command quest gate just bench-ring` workload below, plus `just bench-live` and `just soak`. Keep at least five alternating pairs per step and only measured improvements. Preserve the ring's formal proofs, allocation refusal sweeps, wasm32 parity and grant containment. Regenerate and publish affected MIR, then run `nix develop --command just ci`.

[PR #183](https://github.com/moq-dev/metrics/pull/183) froze the benchmark on a Ryzen 9 9950X. The ring workload appends 1,200 ticks across 512 series in reverse key order, with 4,096 slots allowed per series. It drains and checks all 512 point deltas after each tick, asserts the reader never lags, times only ingest over the second half and counts the whole ring's live heap, including tables. The 64-byte numeric slots each include a 16-byte optional start, even on gauges. Doubling leaves 2,048 slots for 1,200 samples, so the start alone costs 27.31 bytes per retained sample. #151's 339.5 ns/sample measures a different workload in `tests/metrics_store/bench.rs`.

The tables give medians [minimum–maximum] across alternating runs through `quest gate` on the same shared host. Ring pairs compare #183 to cff53048 after #182. The first five pairs were unpinned and the next fifteen used CPU 11 to reduce migration. Other pairs compare to 9ba91b8, which has the same core, sketch, wire and adapter sources as cff53048. The CPU reports a 5.76 GHz boost ceiling, so 120 ns allows at most 691 cycles. The current 64-byte slot alone takes a full cache line before metadata, journal and delta writes. A 24-byte target needs a layout change. Numeric timings overlap across builds. The cumulative histogram path removes two copies per sample, or 1,024 allocations per batch.

| Twenty pairs, ring | Before ns/sample | After ns/sample | Live B/sample, both | Allocations/batch |
|---|---:|---:|---:|---:|
| ring-gauge | 206.78 [175.14–358.17] | 184.37 [173.39–309.96] | 112.220 | 9.855 → 9.855 |
| ring-delta | 202.92 [177.28–356.67] | 215.79 [178.14–316.39] | 112.220 | 9.855 → 9.855 |
| ring-cumulative | 227.46 [201.93–409.62] | 203.38 [180.79–345.24] | 112.220 | 9.855 → 9.855 |
| ring-hist-delta | 446.40 [339.34–799.62] | 373.08 [331.27–778.29] | 431.367 | 522.708 → 522.708 |
| ring-hist-cumulative | 532.71 [451.03–1168.32] | 503.10 [416.85–1034.21] | 431.474 | 2571.707 → 1547.707 |

The wire cases build gauges with two labels per group. `shuffled` uses 1,024 distinct keys in a seeded permutation. The other cases use 512 points. `reverse` uses one point per group and `repeated` uses one group. The first index with separate sorted runs regressed shuffled builds from 1,120 to 1,213 ns/sample over five pairs, so #183 replaces it with one sorted index in circular blocks. The index case reuses that group's metadata, reducing allocations per batch from 4,106 to 17. Before inline label storage, decoding the reverse case needed 4,100 allocations for the groups, strings and points. A 64-run merge now allocates once instead of five times. Each operand contributes 1,024 bytes of runs.

| Five pairs for varints and joins, ten for wire | Before ns/op | After ns/op |
|---|---:|---:|
| get1 | 3.68 [3.61–3.91] | 3.58 [3.54–3.79] |
| put1 | 10.01 [7.02–12.00] | 7.09 [6.95–8.28] |
| subtract64 | 216.94 [213.51–242.57] | 195.94 [192.60–232.16] |
| merge64 | 217.25 [205.55–222.80] | 193.20 [190.44–195.74] |
| build-shuffled | 709.85 [667.31–1598.02] | 499.89 [453.64–1298.99] |
| build-reverse | 492.59 [479.94–890.42] | 337.95 [288.11–743.73] |
| encode-reverse | 218.90 [209.91–347.97] | 148.16 [132.64–267.99] |
| decode-reverse | 383.52 [355.46–550.62] | 262.07 [231.96–493.32] |
| build-repeated | 173.03 [163.52–329.90] | 168.06 [159.05–486.47] |
| encode-repeated | 6.07 [5.92–12.06] | 4.80 [4.55–20.72] |
| decode-repeated | 15.10 [14.31–19.53] | 14.40 [13.53–38.90] |
| build-by-index | — | 13.68 [13.22–32.96] |

`just bench-ingest` includes parsing, authorization, batch building and drop. The two exponential histogram medians were lower with overlapping ranges. Exporting the existing extrema check lets OTLP reuse the same proven rule. The edge parsers now reuse group indexes for repeated series while preserving the existing validation and budget checks.

| Fifteen pairs | Before MB/s | After MB/s |
|---|---:|---:|
| prw2 | 68.62 [26.23–72.90] | 86.23 [23.66–91.46] |
| prometheus | 137.93 [83.65–144.17] | 149.82 [97.38–169.16] |
| openmetrics | 106.42 [84.44–115.56] | 122.79 [53.21–137.41] |
| protobuf | 103.98 [87.81–107.46] | 112.98 [69.21–128.70] |
| json | 204.93 [111.00–222.29] | 235.20 [105.93–262.59] |
| valid-bounds | 189.64 [103.82–203.02] | 181.85 [108.56–199.23] |
| exponential | 186.93 [117.68–199.38] | 184.77 [109.00–196.34] |
| explicit | 29.94 [20.01–32.86] | 36.02 [24.66–38.77] |
| hot-copy | 121933.63 [98618.31–123626.68] | 116433.39 [96247.35–121991.66] |

The trusted sketch operations apply to validated `ExpHistogram` values. #171 keeps mutable runs in `metrics_live`, so it still needs the import checks when materializing a sketch.

## Related

- [Fix metrics_store hot-path bugs, direct ring reads, batch query eval, and recovery seeding](/quest/m3/perf-store-engine-and-query-path.md) - reads the new compact Tier-1 ring directly without per-query `BlockBuilder` serialization
- [metrics_ring: capacity pressure can evict acknowledged unflushed points](https://github.com/moq-dev/metrics/issues/141) - ensure the new typed ring buffer preserves the unflushed-point retention invariant

## Hosts

- linux - Rattle proving, MIR regeneration, and x86-64/ARM64 benchmark hillclimbing require Linux
