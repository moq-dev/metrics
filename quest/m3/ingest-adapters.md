# [M] Prometheus Remote Write 2.0, OTLP/HTTP, and scrape ingest adapters

## Goal

Provide drop-in ecosystem ingestion so existing hosts, exporters (`node_exporter`, `/metrics`, managed HTTPS Prometheus endpoints), and OTel-instrumented apps can feed `moq-dev/metrics` without code changes:
1. Authenticated server-side HTTP ingest endpoints accepting **Prometheus Remote Write 2.0** (including Native Histograms, `STALE_NAN` translation, and zstd/snappy), **Prometheus text import** with explicit past timestamps (`/api/v1/import/prometheus`), and **OTLP/HTTP** metrics (Delta + Cumulative + ExponentialHistograms), translating directly into canonical `metrics_wire` batches strictly bounded by the caller's authenticated scope grant.
2. A lightweight companion scraper/shipper (`moq-metrics-agent`, replacing `vmagent`) that scrapes loopback and authenticated remote HTTPS Prometheus `/metrics` endpoints (custom CA + basic-auth/bearer credentials), buffers unsent batches in a bounded on-disk queue across collector restarts, and pushes them over `kixel-net` `PUBLISH` (direct P2P or relayed, dual-pushing to HA collectors).

Non-goals: journald full-text log shipping or scraping remote fleet hosts over inbound firewalls (host telemetry stays push-only over `kixel-net` `PUBLISH` so host firewalls stay default-drop).

## Plan

- **HTTP authentication, scope enforcement, and reserved-prefix checks:**
  - Every HTTP ingest route (`/api/v1/write`, `/api/v1/import/prometheus`, `/v1/metrics`) requires an authenticated identity (mTLS client cert or verified bearer token) with explicit `push` scope grants and principal role.
  - Intersect every client-derived scope (including OTLP resource attributes and Prometheus labels) with the caller's granted scope prefix, rejecting out-of-scope writes with `403 Forbidden` and refusing reserved `moq.*` metric names from non-relay principals.
- **Proven parser cores in Rattle (`rattle/metrics_adapters/`):**
  - **OpenMetrics / Prometheus text exposition parser:** handles `# TYPE`, OpenMetrics 1.0 `<name>_created` samples (folded into the matching counter's `Cumulative { start_ms: Some(t) }` rather than stored as separate series), and plain Prometheus counters lacking `_created` samples (`Cumulative { start_ms: None }` so agent restarts establish a baseline without turning a counter's lifetime total into a fake spike), gauges, classic histograms, and explicit sample timestamps for past-bucket imports (deduplicated by `(series, ts_ms)`).
  - **Prometheus Remote Write 2.0 protobuf decoder:** preserves Native Histograms directly into `metrics_sketch::ExpHistogram` and created timestamps into `Cumulative { start_ms }`; translates Prometheus's `STALE_NAN` bit pattern (`0x7ff0000000000002`) into `metrics_wire::SampleValue::EndOfSeries`, and drops other raw `NaN`/`±Inf` samples **per-sample** with an explicit `metrics.invalid_value_dropped` counter rather than aborting valid samples in the same batch.
  - **OTLP/HTTP metrics protobuf/JSON decoder:** preserves `Sum` (Delta + Cumulative with optional start timestamp), `Gauge`, `ExponentialHistogram` (including `zero_threshold` and `min`/`max`), and resource/scope attributes intersected against the caller's scope grant.
- **Companion shipper (`moq-metrics-agent`):**
  - Scrapes configured loopback targets and authenticated remote HTTPS targets (custom CA bundle + basic-auth/bearer credential files) on configurable intervals (e.g. 1s or 15s), parses exposition text in Rattle, spools unsent timestamped batches to a bounded on-disk queue across collector restarts or certificate renewals, and pushes compact `metrics_wire` batches via `kixel-net` `PUBLISH`.
- **Verification:**
  - Prove `#![never_panics]` and bounded decode memory on hostile text/protobuf payloads in Rattle.
  - Interop-test against real `prometheus-node-exporter`, `vmagent` remote-write output, and OpenTelemetry SDK OTLP/HTTP exporters, explicitly verifying: cross-tenant scope rejection (`403`), agent restart with unknown-start counters producing zero spike, `STALE_NAN` → `EndOfSeries` clearing live series immediately, per-sample non-stale `NaN`/`Inf` handling, past-timestamped `/api/v1/import/prometheus` dedup, authenticated remote HTTPS scrape, and bounded disk queue replay across a collector restart.

## Required

- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - transport used by `moq-metrics-agent`
- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - hosts the optional PRW2 / OTLP HTTP endpoints

## Related

- [PromQL read compatibility and typed alerting rules](/quest/m4/promql-compat-and-alerts.md) - completes drop-in VictoriaMetrics/Prometheus replacement

## Hosts

- linux - Rattle proving and native agent binary build run on Linux
