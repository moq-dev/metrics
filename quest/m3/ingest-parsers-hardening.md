# [M] Fix metrics_prom and metrics_otlp parser correctness, memory-amplification, and budget bugs

## Goal

Fix the verified parser, histogram-validation, transient-memory-amplification, OTLP/JSON compatibility, explicit-histogram budget/protobuf, and drop-quality bugs in `rattle/metrics_prom` and `rattle/metrics_otlp` before mounting them on `moq-metrics`'s HTTP ingest routes (`/quest/m3/ingest-adapters.md`) and `moq-metrics-agent` (`/quest/m3/metrics-agent-scraper.md`).

Non-goals: adding Remote Write 1.0 decoding (`metrics_prom` stays fail-closed on PRW 2.0 per issue `#75`) or implementing HTTP route handlers (`/quest/m3/ingest-adapters.md`).

## Plan

- **`metrics_prom` parser & DoS fixes (`rattle/metrics_prom/src/{text,native,prw2,auth,collect}.rt`):**
  - **Require whitespace after unbraced metric names and `# TYPE` names (`text.rt:95-100, 160-200, 365-368`):** require at least one blank (`is_blank`) after an unbraced metric name before the sample value and after `# TYPE` metric names in both formats (rejecting `foo-1`, `foo.5`, `foo+1`, `# TYPE "a"counter` with `PromError::Invalid`); for braced series (`a{b="c"}1`), require whitespace after `}` in OpenMetrics and check Prometheus 0.0.4 behavior against the pinned Prometheus parser before rejecting it there.
  - **Validate wide native histograms before halving (`native.rt:52-116`):** enforce strictly increasing `offset` in `Side::runs()` (and reject negative span offsets after span 0), and validate original-scale domain bounds, `zero_boundary`, and populated subnormals **before** `halve()` so overlapping or out-of-domain wide (>160 bucket) histograms cannot fold into valid-looking buckets.
  - **Bound PRW2 native histogram transient memory (`prw2.rt:240-286`, `native.rt:76-97`):** validate `schema` and domain bounds while decoding deltas and fold/halve streaming into bounded runs (eliminating the ~48x / ~384 MiB peak heap amplification from an 8 MiB request that ignores `max_batches`).
  - **Fix label dedup, `STALE_NAN`, OpenMetrics edge cases, and PRW2 diagnostics:**
    - Check duplicate label keys (including empty-value keys) consistently in `Series::add`/`Series::labels` (`auth.rt:125-183`) before early-returning `Ok(None)` for oversized labels, invalid names, or invalid keys.
    - Check `self.unsupported` / unsupported schema / `GaugeHistogram` **before** returning `CumulativeHistogram` `EndOfSeries` for `STALE_NAN` (`native.rt:42-45`).
    - In `text.rt:94, 97, 279-280`: call `line.finish()?` on OpenMetrics `# EOF`, reject empty `# TYPE ""` family names, and discard `_created` lines when `read_time` returns `Time::Outside`.
    - In `prw2.rt:21, 203-207`: distinguish truncated varints (`PromError::Truncated`) from overlong/overflowing varints (`Invalid`), and call `collector.discard_start()` on negative `start_timestamp` for cumulative samples.
    - Add `ghost valid` budget invariants on `Collector` (`collect.rt`) matching `metrics_otlp`'s `Room`/`Spent`.
- **`metrics_otlp` budget, JSON, explicit-histogram, and perf fixes (`rattle/metrics_otlp/src/{export,json,principal,histogram}.rt`):**
  - **Charge `MAX_EXPANDED_SAMPLES` for ordinary points (`export.rt:51-76, 1018-1044`):** charge `self.export.spent.with_expanded(1)` on every ordinary sample (inside `Builder::push` or `Builder::point`) so mixed explicit-histogram + ordinary-point requests cannot exceed `MAX_EXPANDED_SAMPLES = 262,144`.
  - **Fix OTLP/JSON string unescaping & `explicitBounds` packing (`json.rt:296, 366-391, 416`):** unescape quoted JSON strings via `unescape` before parsing numeric fields in `Transcoder::scalar()` (fixing valid escaped numeric strings like `"\u0031\u0030"`), and emit packed `Kind::Doubles` (matching `Kind::FixedCounts`) so `"explicitBounds"` does not expand 4.5× past the 2× transcoding cap (keeping `aggregationTemporality` integer-only per the OTLP/JSON specification).
  - **Fix explicit-histogram protobuf validation & `NO_RECORDED_VALUE` (`export.rt:482-614, 873-907`):** return `Stop::Request(OtlpError::Malformed)` when packed `bucket_counts` or `explicit_bounds` length is not a multiple of 8; parse raw `sum: Option<u64>` with `once()` before finiteness checks so duplicate `sum` is never masked by a leading `NaN`; validate wire types/duplicates on fields 4/5/6 even under `NO_RECORDED_VALUE`; emit `+Inf` `EndOfSeries` when `NO_RECORDED_VALUE` has `explicitBounds = []` and non-empty `bucketCounts`.
  - **Rewrite explicit-histogram cost accounting & label cloning (`export.rt:254-270, 842-1020`):** charge shared point-label dictionary entries plus `_bucket`/`_count`/`_sum`/`"le"` once per batch boundary (eliminating the ~34x dictionary overcharge that splits single 160-bound histograms across batches and burns `MAX_HISTOGRAM_DECODED_BYTES` 10x fast), merge `ensure_costs` + `push_many`, avoid re-sorting already-canonical base labels 163x per point, and remove duplicate `omit_sum` / unused `bound`.
  - **Fix `DataQuality` drop mapping, scope attributes, O(R²·L) scan, and `Principal` proofs:**
    - Map `Reason` to distinct `DataQuality` flags in `Builder::metric` (`export.rt:826-831`: `Timestamp -> LATE_OR_LAGGED`, `Metadata`/budget -> `CARDINALITY_SHED`, invalid/mismatch -> `TYPE_MISMATCH_SKIPPED`).
    - Omit empty `InstrumentationScope` attribute keys before prefixing `"otel.scope."` and resolve `"name"`/`"version"` attribute collisions with explicit `scope.name`/`scope.version` without failing the whole request (`export.rt:411-430`).
    - Replace `Builder::report`'s linear scan over `self.export.scopes` (`export.rt:746-757`) with a sorted lookup index (eliminating ~2.14 GB byte-comparison DoS from 1,024 long scopes).
    - Avoid redundant `Vec<BucketRun>` clones in `histogram.rt:61-65` (and decide/document omitted `sum` on negative-value `ExponentialHistogramDataPoint`).
    - Add Tier-A `ghost valid` and `ensures` scope/`moq.*` confinement contracts to `rattle/metrics_otlp/src/principal.rt` (matching `metrics_prom/src/auth.rt`).
- **Verification:**
  - Add explicit `Histogram` generation (including packed `explicit_bounds`) to `arbitrary_metric` in `tests/metrics_otlp.rs:1700` (protobuf↔JSON equivalence fuzzing) and expand OOM sweeps to cover negative-sum, `NO_RECORDED_VALUE`, and multi-batch explicit histograms.
  - Add targeted regression tests in `tests/metrics_prom.{rs,mjs}` and `tests/metrics_otlp.{rs,mjs}` for every bug above.
  - Regenerate and upload MIR for `metrics_prom` and `metrics_otlp`; pass `nix develop --command just ci`.

## Related

- [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) - mounts `metrics_prom` and `metrics_otlp` onto HTTP endpoints
- [Companion Prometheus scraper and shipper (moq-metrics-agent)](/quest/m3/metrics-agent-scraper.md) - reuses `metrics_prom`'s OpenMetrics text parser

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux
