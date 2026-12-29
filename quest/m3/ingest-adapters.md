# [M] Server-side Prometheus Remote Write 2.0, text import, and OTLP/HTTP ingest adapters

## Goal

Provide drop-in server-side ecosystem HTTP ingestion on `moq-metrics` (unblocked by upstream `kixel-net` work) so existing Prometheus shippers (`vmagent`), historical backfill imports, and OTel-instrumented apps can feed `moq-dev/metrics` directly:
1. Authenticated server-side HTTP ingest endpoints accepting **Prometheus Remote Write 2.0** (including Native Histograms, `STALE_NAN` translation, and zstd/snappy), **Prometheus text import** with explicit past timestamps (`/api/v1/import/prometheus`), and **OTLP/HTTP** metrics (Delta + Cumulative + ExponentialHistograms), translating directly into canonical `metrics_wire` v3 batches strictly bounded by the caller's authenticated scope grant.
2. Shared proven Rattle parsers (`rattle/metrics_adapters/`) reused by the companion scraper (`/quest/m3/metrics-agent-scraper.md`).

Non-goals: the companion `moq-metrics-agent` scraper/shipper (`/quest/m3/metrics-agent-scraper.md`), journald full-text log shipping, or scraping remote fleet hosts over inbound firewalls.

## Plan

- **HTTP authentication, scope enforcement, and reserved-prefix checks:**
  - Every HTTP ingest route (`/api/v1/write`, `/api/v1/import/prometheus`, `/v1/metrics`) requires an authenticated identity (mTLS client cert or verified bearer token) with explicit `push` scope grants and principal role.
  - Intersect every client-derived scope (including OTLP resource attributes and Prometheus labels) with the caller's granted scope prefix, rejecting out-of-scope writes with `403 Forbidden` and refusing reserved `moq.*` metric names from non-relay principals.
- **Proven parser cores in Rattle (`rattle/metrics_adapters/`):**
  - **OpenMetrics / Prometheus text exposition parser:** uses **`core::slice::words::find_byte`** only for single-hit searches (such as scanning to end-of-line `b'\n'`, keeping plain byte loops for intra-line delimiters to avoid ~17× slowdown on hostile delimiter-dense peer input per `snek`'s `rattle/GUIDE.md`), `std`'s `Decimal` round-trip lemmas, and `bytes`/`joining` rulesets; handles `# TYPE`, OpenMetrics 1.0 `<name>_created` samples (folded into the matching counter's `Cumulative { start_ms: Some(t) }` rather than stored as separate series), and plain Prometheus counters lacking `_created` samples (`Cumulative { start_ms: None }` so agent restarts establish a baseline without turning a counter's lifetime total into a fake spike), gauges, classic histograms, and explicit sample timestamps for past-bucket imports routed through `metrics_store`'s direct-to-Tier-2 `ingest_historical` path when older than `metrics_ring`'s hot window (deduplicated by `(series, ts_ms)` within raw retention; past raw retention, imports are additive-only on rollups per `/quest/m2/compaction-and-rollups.md` unless raw blocks are retained for the import window).
  - **Prometheus Remote Write 2.0 protobuf decoder:** preserves Native Histograms directly into `metrics_sketch::ExpHistogram` and created timestamps into `Cumulative { start_ms }`; translates Prometheus's `STALE_NAN` bit pattern (`0x7ff0000000000002`) into `metrics_wire::SampleValue::EndOfSeries`, and drops other raw `NaN`/`±Inf` samples **per-sample** with an explicit `metrics.invalid_value_dropped` counter rather than aborting valid samples in the same batch.
  - **OTLP/HTTP metrics protobuf/JSON decoder:** preserves `Sum` (Delta + Cumulative with optional start timestamp), `Gauge`, `ExponentialHistogram` (including `zero_threshold` and `min`/`max`), and resource/scope attributes intersected against the caller's scope grant. (Once `kixel-ai/snek#661` lands, execute per-request parsing in a bounded `arena::Arena` with O(1) `reset()`.)
- **Verification:**
  - Prove `#![never_panics]` and bounded decode memory on hostile text/protobuf payloads in Rattle.
  - Interop-test against `vmagent` remote-write output, Prometheus text fixtures, and OpenTelemetry SDK OTLP/HTTP exporters, explicitly verifying: cross-tenant scope rejection (`403`), reserved `moq.*` rejection from non-relay principals, unknown-start counters establishing a zero-spike baseline, `STALE_NAN` → `EndOfSeries` clearing live series immediately, per-sample non-stale `NaN`/`Inf` handling, and past-timestamped `/api/v1/import/prometheus` dedup.

## Required

- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - hosts the PRW2, text import, and OTLP/HTTP endpoints

## Related

- [Companion Prometheus scraper and shipper (moq-metrics-agent)](/quest/m3/metrics-agent-scraper.md) - reuses `rattle/metrics_adapters`'s OpenMetrics parser and pushes over `kixel-net` `PUBLISH`
- [PromQL read compatibility and typed alerting rules](/quest/m4/promql-compat-and-alerts.md) - completes drop-in VictoriaMetrics/Prometheus replacement

## Hosts

- linux - Rattle proving and native server binary build run on Linux
