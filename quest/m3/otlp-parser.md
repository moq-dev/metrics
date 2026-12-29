# [M] Proven OTLP/HTTP metrics protobuf and JSON parser (metrics_otlp)

## Goal

Ship `rattle/metrics_otlp`: a pure, zero-I/O proven Rattle crate decoding OpenTelemetry Protocol (OTLP/HTTP) metrics payloads (protobuf and JSON) directly into canonical `metrics_wire` v4 batches while enforcing caller scope grants and reserved `moq.*` metric namespace rules, running in parallel with `metrics_prom`, `m1`, and `m2` without waiting on `metrics_server`.

Non-goals: Prometheus/OpenMetrics parsing (`/quest/m3/prom-and-openmetrics-parsers.md`), HTTP server routing or transport decompression (`/quest/m3/ingest-adapters.md`), or OTLP logs/traces decoding.

## Plan

- **OTLP/HTTP protobuf & JSON metrics decoders (`rattle/metrics_otlp/src/`):**
  - Decode `ExportMetricsServiceRequest` in both protobuf (bounded wire cursor built on `metrics_core::varint`) and JSON encodings with hard payload/nesting/series budgets.
  - Once `kixel-ai/snek#661` lands, parse in a bounded per-request `arena::Arena` with O(1) `reset()`. Keep the output batch independent of scratch storage.
  - Validate each derived scope and metric against the authenticated `Grant` and `PrincipalRole`. Reject the whole request on a scope or reserved namespace violation (`moq.*`, leading `.self`). Use the strict wire v4 builders for labels and typed `SeriesKind` groups. Gauges have no temporality. Require `NonNegativeFinite` float counters. Preserve scoped `DataQuality` separately from per-reason drop counts.
  - Preserve OTLP metric semantics into canonical `metrics_wire` v4:
    - `Sum` → `Counter` (`Delta { window_ms }` or `Cumulative { start_ms }` preserving optional `start_time_unix_nano` → `start_ms`).
    - `Gauge` → `Gauge` (`Integer` or `metrics_core::Finite` float).
    - `ExponentialHistogram` → sparse `metrics_sketch::ExpHistogram` preserving `scale`, `NonNegativeFinite` `zero_threshold`, positive/negative bucket runs, `zero_count`, `sum`, and optional `min`/`max`. Validate optional `Bounds`. When exporter rounding at a bucket edge causes `SketchError::InvalidBounds`, drop only the optional bounds, count the correction and keep the exact bucket runs.
  - Map resource and scope attributes to validated `Scope` and bounded `Labels`.
  - Drop invalid `NaN`/`±Inf` data points and negative counters **per-sample** with an explicit `metrics.invalid_value_dropped` diagnostic counter rather than aborting valid points in the same batch.
- **Proofs & verification:**
  - Prove `#![never_panics]`, `#![total]`, OOM-abort freedom under `specs/Allows.antt` (`fallible_allocations` for output buffers and `no_more` for cursor reads), and bounded decode memory on hostile protobuf and JSON payloads in Rattle.
  - Test against fixtures emitted by OpenTelemetry SDK OTLP/HTTP exporters (both protobuf and JSON), explicitly verifying Delta/Cumulative sums, exponential histograms with `zero_threshold` and `min`/`max`, cross-tenant scope rejection, reserved `moq.*` refusal, and per-sample `NaN`/`±Inf` drop accounting.
  - Verify rounded bounds preserve bucket counts and rejected points contribute to OTLP `partial_success`.

## Required

- [Typed series and strict schema](/quest/m0/wire-typed-series-and-strict-schema.md) - supplies wire v4 groups, validated labels and non-zero `RunId`
- [Typed auth, range, and quality primitives](/quest/m0/core-auth-and-range-primitives.md) - supplies `Grant`, `PrincipalRole`, `NonNegativeFinite` and `DataQuality`

## Related

- [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) - exposes this decoder on `/v1/metrics`
- [Proven OpenMetrics text and Prometheus Remote Write 2.0 parsers (metrics_prom)](/quest/m3/prom-and-openmetrics-parsers.md) - sibling pure ingest parser crate

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
