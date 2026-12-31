# [S] Translate OTLP explicit-bucket Histograms into classic counter series (metrics_otlp)

## Goal

Stop dropping default OpenTelemetry SDK explicit-bucket `Histogram` metrics (`#76`) in `rattle/metrics_otlp`: translate both protobuf and JSON OTLP `Histogram` data points into `<name>_bucket{le}`, `<name>_sum`, and `<name>_count` float counter series matching `metrics_prom`'s classic histogram representation so default OTLP exporters work out of the box with `metrics_promql`'s `histogram_quantile` without inventing fake positions inside `ExpHistogram` buckets.

Non-goals: converting explicit-bucket histograms into `ExpHistogram` (which breaks bounded quantile error guarantees), supporting OTLP `Summary` (legacy field 11 remains dropped as `Reason::Kind`), or altering native `metrics_wire` v4 framing.

## Plan

Decided 2026-12-30 (maintainer, `/quest-plan`):
- ✅ **Translate OTLP explicit-bucket `Histogram` to classic `<name>_bucket{le}` / `_sum` / `_count` counters in `m4` (`#76`):** Aligns `metrics_otlp` with `metrics_prom` classic histograms without weakening `ExpHistogram` accuracy bounds, while staying ranked in `m4` so it never preempts the `m2`→`m3` `moq-metrics` server vertical slice (rejected: scheduling in `m3`; closing `#76` as won't-fix).

- **JSON transcoding & protobuf decoding (`rattle/metrics_otlp/src/json.rt`, `export.rt`):**
  - Split `Message::Histogram` (Metric field 9) from `Message::Summary` (Metric field 11, kept `Opaque` and dropped as `Reason::Kind`) in `rattle/metrics_otlp/src/json.rt`.
  - Transcode `Histogram` JSON fields (`dataPoints` → field 1, `aggregationTemporality` → field 2) and `HistogramDataPoint` fields (`attributes` → 9, `startTimeUnixNano` → 2, `timeUnixNano` → 3, `count` → 4, `sum` → 5, `bucketCounts` → 6, `explicitBounds` → 7, `flags` → 10) into the exact OTLP protobuf wire layout so both JSON and protobuf share one decoder.
  - Decode `Metric` field 9 with `temporality(order, true)` (supporting both `DELTA` → `DeltaCounterFloat` with `window_ms` and `CUMULATIVE` → `CumulativeCounterFloat` with `start_ms`, rejecting unspecified temporality as `Reason::Kind`).
- **Classic counter expansion, signed-sum handling, & budgets (`rattle/metrics_otlp/src/export.rt`):**
  - Validate each `HistogramDataPoint`:
    - Honor `NO_RECORDED_VALUE` flag by emitting `UntypedEndOfSeries` on `<name>_count`, `<name>_sum`, and each `<name>_bucket{le}` for the explicit bounds carried on the point plus `le="+Inf"` when `explicit_bounds` is non-empty (if `explicit_bounds` is empty, emit end markers only for `<name>_count` and `<name>_sum`, since unknown bucket `le` labels cannot be invented; drop as `Reason::Timestamp` if timestamps are invalid).
    - Cap `explicit_bounds.len()` per data point at `MAX_EXPLICIT_BOUNDS` (e.g. `160`, matching `metrics_sketch`'s bucket budget), dropping over-wide histogram points individually as `Reason::Histogram` rather than refusing unrelated metrics in the request.
    - Require `explicit_bounds` strictly increasing and finite (`Finite::from_bits`, no `NaN`/`±Inf`), and require `bucket_counts.len() == explicit_bounds.len() + 1` (or empty `bucket_counts` with `explicit_bounds.is_empty()` when only `_count`/`_sum` are present), with `sum(bucket_counts) == count` (or `u64` overflow rejected as `Reason::Histogram`).
    - Enforce `MAX_NAME_BYTES` for `<name>_bucket`, `<name>_count`, `<name>_sum` (dropping as `Reason::Metadata` if suffixing exceeds the wire limit) and require `labels.len() < MAX_LABELS` and no pre-existing `"le"` label on `<name>_bucket` (dropping as `Reason::Metadata` on collision).
  - Convert OTLP per-bucket counts into cumulative Prometheus-style counts (`acc += bucket_counts[i]`), emitting:
    - `<name>_bucket` with `le="<bound>"` formatted with shortest round-trip float text for each bound plus `le="+Inf"` for the final bucket;
    - `<name>_count` with `count as f64`;
    - `<name>_sum` whenever `sum` is present, finite, and non-negative (even if `explicit_bounds` includes negative boundaries, matching `metrics_prom`). When `sum` is negative (`sum < 0`), **omit `<name>_sum` while retaining all `<name>_bucket{le}` and `<name>_count` series**, incrementing a dedicated `sums_omitted()` diagnostic counter (mirroring `bounds_dropped()`, without inflating `partial_success.rejected_data_points`) and unioning `DataQuality::TYPE_MISMATCH_SKIPPED` on the scope. Reject non-finite (`NaN`/`±Inf`) `sum` values under `Reason::InvalidValue`. Document in `rattle/metrics_otlp/README.md` that OTLP `ExponentialHistogram` preserves signed sums natively.
  - **Request, expanded-sample, and decoded budgets (never refusing normal Collector batches):**
    - Keep `MAX_REQUEST_POINTS` (`16,384`) strictly per **OTLP input data point** (not per expanded wire sample) so default 8,192-point OpenTelemetry Collector batches with SDK-default 15-bound histograms are never refused whole.
    - Track expanded wire samples against a dedicated `MAX_EXPANDED_SAMPLES` budget (`>= 163,840`, fitting a full 8,192-point Collector batch of 15-bound histograms at 18 samples/point) and size `MAX_REQUEST_DECODED_BYTES` so that same 8,192-point batch with realistic resource labels fits across wire batches split by `Room` (`MAX_BATCH_SAMPLES = 1,024`). When an individual histogram point's expansion would exceed either `MAX_EXPANDED_SAMPLES` or `MAX_REQUEST_DECODED_BYTES`, drop only that histogram point (counted under `Reason::Histogram`) instead of refusing unrelated gauges and counters in the same request.
- **Verification:**
  - Keep `#![never_panics]`, `#![total]`, and function-level `("", no_more)` / `fallible_allocations` in `rattle/metrics_otlp/specs/Allows.antt`.
  - Update `rattle/metrics_otlp/README.md`, add real OTel SDK explicit-bucket histogram captures (both protobuf and JSON, delta and cumulative) to `tests/metrics_otlp.rs` and `tests/metrics_otlp.mjs`, and add tests for: an end-to-end OTLP explicit-bucket → `HotRing` → `metrics_promql` `histogram_quantile(0.99, sum by (le) (rate(<name>_bucket[5m])))` pipeline, a full default 8,192-point Collector batch of 15-bound explicit histograms carrying realistic resource labels, negative observations (`sum < 0` → `sums_omitted()` with retained `_bucket` and `_count`), negative bucket bounds with a valid non-negative sum (preserving `_sum`), `NO_RECORDED_VALUE` end markers on `_count`/`_sum`/`_bucket`, `le` label collisions, non-monotonic bounds, over-wide bound counts (`> MAX_EXPLICIT_BOUNDS`), decoded/expanded-sample per-point drops preserving sibling gauges/counters, and allocation-refusal sweeps via `tests/common/`.
  - Regenerate and publish MIR (`nix develop --command quest gate snek prove --write --affected metrics_otlp`, `quest gate snek upload`) and pass `nix develop --command just ci --all`.

## Closes

- [metrics_otlp drops explicit-bucket histograms, the OpenTelemetry SDK default](https://github.com/moq-dev/metrics/issues/76)

## Required

- [Normalize OTLP numbers to float, preserve CoreError in Principal, and prune dead wire lemmas](/quest/m4/otlp-float-normalization-and-wire-hygiene.md) - establishes float-normalized OTLP counters and typed `Principal` errors in `metrics_otlp`
- [Support classic bucket vectors in metrics_promql histogram_quantile](/quest/m4/promql-classic-histogram-quantile.md) - enables `metrics_promql` `histogram_quantile` to evaluate the classic `_bucket{le}` series produced here end to end

## Related

- [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) - exposes `metrics_otlp` over HTTP

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux
