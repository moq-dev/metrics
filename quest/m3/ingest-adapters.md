# [S] Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics

## Goal

Mount the proven Rattle ingest decoders (`rattle/metrics_prom` and `rattle/metrics_otlp`) onto authenticated HTTP routes in `moq-metrics` (unblocked by upstream `kixel-net` work) so existing Prometheus shippers (`vmagent`), historical text backfill imports, and OpenTelemetry SDK exporters can push directly into `moq-dev/metrics`:
- `POST /api/v1/write` — Prometheus Remote Write 2.0 (zstd/snappy decompression → `metrics_prom`)
- `POST /api/v1/import/prometheus` — timestamped Prometheus text import (`metrics_prom`, routing past-window samples to `metrics_store`'s direct-to-Tier-2 `ingest_historical`)
- `POST /v1/metrics` — OTLP/HTTP metrics protobuf and JSON (`metrics_otlp`)

Non-goals: writing the pure Rattle parsers (`/quest/m3/prom-and-openmetrics-parsers.md`, `/quest/m3/otlp-parser.md`), the companion `moq-metrics-agent` scraper/shipper (`/quest/m3/metrics-agent-scraper.md`), journald full-text log shipping, or scraping remote fleet hosts over inbound firewalls.

## Plan

- **HTTP authentication, decompression, & scope enforcement (`rattle/metrics_server/`):**
  - Require an authenticated identity (mTLS client cert or verified bearer token) carrying explicit `push` scope grants and principal role on `/api/v1/write`, `/api/v1/import/prometheus`, and `/v1/metrics`; fail closed (`401`/`403`) on missing auth, out-of-scope writes, or reserved `moq.*` writes from non-relay principals.
  - Decode bounded `zstd` / `snappy` HTTP request bodies, invoke `metrics_prom` / `metrics_otlp` with the caller's granted `ScopeSelector` and principal role, and feed the resulting canonical `metrics_wire` v3 batches into `Engine` (routing out-of-window historical timestamps on `/api/v1/import/prometheus` through `metrics_store`'s direct-to-Tier-2 `ingest_historical`, deduplicated by `(series, ts_ms)` within raw retention and additive-only past raw retention per `/quest/m2/compaction-and-rollups.md`).
- **Verification:**
  - Interop-test the compiled `moq-metrics` binary end to end against `vmagent` remote-write output, Prometheus text import fixtures, and OpenTelemetry SDK OTLP/HTTP exporters, explicitly verifying: cross-tenant scope rejection (`403`), reserved `moq.*` rejection from non-relay principals, unknown-start counters establishing a zero-spike baseline, `STALE_NAN` → `EndOfSeries` clearing live series immediately, per-sample non-stale `NaN`/`±Inf` drop accounting, and past-timestamped `/api/v1/import/prometheus` dedup.

## Required

- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - hosts the PRW2, text import, and OTLP/HTTP endpoints
- [Proven OpenMetrics text and Prometheus Remote Write 2.0 parsers (metrics_prom)](/quest/m3/prom-and-openmetrics-parsers.md) - provides the proven OpenMetrics text and PRW 2.0 decoders
- [Proven OTLP/HTTP metrics protobuf and JSON parser (metrics_otlp)](/quest/m3/otlp-parser.md) - provides the proven OTLP/HTTP protobuf and JSON decoders

## Related

- [Companion Prometheus scraper and shipper (moq-metrics-agent)](/quest/m3/metrics-agent-scraper.md) - shares `metrics_prom`'s OpenMetrics parser
- [Mount PromQL HTTP endpoints, alert loop, webhook delivery, and alert-test CLI](/quest/m4/promql-compat-and-alerts.md) - completes drop-in VictoriaMetrics/Prometheus replacement

## Hosts

- linux - native server binary build and HTTP interop tests run on Linux
- x86_64 - native executable backend targets x86-64 Linux
