# [M] Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics

## Goal

Mount the proven Rattle ingest decoders (`rattle/metrics_prom` and `rattle/metrics_otlp`) onto authenticated HTTP routes in `moq-metrics` on top of the shared HTTP ingest foundation (`m3/server-http-native-ingest.md`), so Prometheus servers sending Remote Write 2.0, historical text backfill imports, and OpenTelemetry SDK exporters can push directly into `moq-dev/metrics`:
- `POST /api/v1/write` — Prometheus Remote Write 2.0 (`zstd`/`snappy` decompression → `metrics_prom`)
- `POST /api/v1/import/prometheus` — timestamped Prometheus text import (`metrics_prom`, routing past-window samples to `metrics_store`'s direct-to-Tier-2 `ingest_historical`)
- `POST /v1/metrics` — OTLP/HTTP metrics protobuf and JSON (`gzip`/`zstd`/plain → `metrics_otlp`)

Non-goals: writing the pure Rattle parsers (`/rattle/metrics_prom/README.md`, `/rattle/metrics_otlp/README.md`), native `metrics_wire` v4 HTTPS ingest ([Mount authenticated HTTPS native metrics_wire v4 ingest (POST /v1/ingest) and shared HTTP ingest foundation](/quest/m3/server-http-native-ingest.md)), the companion `moq-metrics-agent` scraper/shipper ([Companion Prometheus scraper and shipper (moq-metrics-agent)](/quest/m4/metrics-agent-scraper.md)), journald full-text log shipping, or scraping remote fleet hosts over inbound firewalls.

## Plan

- **Per-route body caps & bounded decompression (`rattle/metrics_server_core/src/http.rt`, `rattle/metrics_server/`):**
  - Build on the shared HTTP ingest foundation from [Mount authenticated HTTPS native metrics_wire v4 ingest (POST /v1/ingest) and shared HTTP ingest foundation](/quest/m3/server-http-native-ingest.md) (head-first auth before large-body buffering, per-route `MAX_BODY`, `Action::Push` `Source` construction, `Envelope::set_request` dedup wiring, and `IngestOutcome` → HTTP status mapping).
  - Configure per-route decoded/compressed caps aligned with each parser's documented budgets (`8 MiB` decoded for `/api/v1/write` and `/api/v1/import/prometheus`, `4 MiB` decoded for `/v1/metrics`), failing closed with `413` on oversized bodies or decompression bombs before parsing.
  - Support `Content-Encoding` per route:
    - `zstd`: reuse the bounded `zstd::decompress_bounded(stored, max_bytes)` helper from `m3/server-http-native-ingest.md` (returning actual decoded length up to the route cap rather than requiring an exact `raw_len`).
    - `snappy` (required by Prometheus Remote Write 2.0): implement a bounded, panic-free, `#![total]` pure-Rattle Snappy block decoder (no new C FFI dependency) verifying varint uncompressed length against the route ceiling before reserving.
    - `gzip` (sent by OTLP/HTTP exporters and optional text imports): support bounded `gzip` decompression (via Rattle stdlib if available, pure-Rattle inflate, or an audited bounded `seam.c` axiom matching `zstd`), refusing unknown `Content-Encoding` values with `415`.
- **HTTP route wiring & edge compatibility (`rattle/metrics_server_core/`, `rattle/metrics_server/`):**
  - Pass the authenticated `Grant` and `PrincipalRole` to `metrics_prom` or `metrics_otlp` and submit canonical `metrics_wire` v4 batches to the engine. Route historical text imports through `ingest_historical`, which deduplicates cumulative snapshots before differencing. Apply signal-specific deduplication within raw retention and additive-only rollups beyond it per the [compaction core](/rattle/metrics_compact/README.md).
  - Validate client-derived scopes and reserved namespaces (`moq.*`, `.self`) both early during decoding and authoritatively inside `HotRing::ingest` / `metrics_store::ingest_historical`, returning per-reason drop counts (`invalid_value`, `negative_counter`, `late`, `future`, `cardinality`, `kind`, `bytes`) via OTLP `partial_success.rejected_data_points` and PRW2/text diagnostic headers/JSON rather than silent `204` when any sample is dropped.
  - Keep `/api/v1/write` fail-closed on Remote Write 2.0: return `415 Unsupported Media Type` on Remote Write 1.0 payloads (`PromError::Unsupported` in `rattle/metrics_prom/src/prw2.rt:109-110`) and on malformed or unsupported `X-Prometheus-Remote-Write-Version` headers, without guessing metric types from names or silently reinterpreting PRW 1.0 samples. `vmagent` only speaks Remote Write 1.0 (`0.1.0`), so it is replaced by `moq-metrics-agent` ([Companion Prometheus scraper and shipper (moq-metrics-agent)](/quest/m4/metrics-agent-scraper.md)) rather than served here.
- **Verification:**
  - Interop-test the compiled `moq-metrics` binary end to end against a Prometheus 3.x server sending Remote Write 2.0 (`snappy`, with `--enable-feature=st-storage,metadata-wal-records`, without which it sends no starts or types), a `zstd`-re-encoded captured Prometheus 3.x PRW 2.0 body (and live Prometheus `zstd` if supported by the pinned Prometheus version), Prometheus text import fixtures, and OpenTelemetry SDK OTLP/HTTP exporters (protobuf + JSON, plain + `gzip`) — asserting Prometheus 3.x request headers, wire version, metric metadata/types, counter start timestamps, and HTTP response classification separately, alongside cross-tenant scope rejection (`403`), reserved `moq.*` rejection from non-relay principals, unknown-start counters establishing a zero-spike baseline, `STALE_NAN` → `EndOfSeries` clearing live series immediately, per-sample non-stale `NaN`/`±Inf` drop accounting, and past-timestamped `/api/v1/import/prometheus` dedup.
  - Fuzz the bounded `snappy` (and `gzip`) decoders against hostile/bomb payloads verifying zero heap amplification and OOM refusal safety.
  - Add negative-compatibility HTTP tests on `/api/v1/write` verifying that the captured `tests/metrics_prom/vmagent.hex` payload (`X-Prometheus-Remote-Write-Version: 0.1.0`) and malformed or unsupported `X-Prometheus-Remote-Write-Version` headers return `415 Unsupported Media Type` with zero ingested samples.
  - Force capacity exhaustion on the last chunk of a mixed historical/live request. Verify no partial commit, then retry after a lost response and a restart within the retry horizon and check the increase is counted once.

## Required

- [Mount authenticated HTTPS native metrics_wire v4 ingest (POST /v1/ingest) and shared HTTP ingest foundation](/quest/m3/server-http-native-ingest.md) - provides the shared HTTP ingest foundation (per-route body limits, durable request-digest dedup, multi-batch pre-checks, `IngestOutcome` status mapping)
- [Strip email wire framing from metrics_alert, fix HA double-page, and fix OTLP/PRW2/PromQL regressions](/quest/m3/adapters-promql-and-alert-cleanup.md) - fixes PRW2 `side.spans`/`symbols` DoS caps and OTLP per-number allocation/drop-attribution bugs before mounting them on HTTP

## Closes

- [ingest: vmagent can't send Remote Write 2.0, so the planned interop test can't pass](https://github.com/moq-dev/metrics/issues/75)

## Related

- [Companion Prometheus scraper and shipper (moq-metrics-agent)](/quest/m4/metrics-agent-scraper.md) - shares `metrics_prom`'s OpenMetrics parser
- [Mount PromQL HTTP read and metadata endpoints on moq-metrics](/quest/m4/server-promql-http.md) - completes Prometheus/Grafana read compatibility over ingested metrics
- [Mount live alert loop, HA webhook/SMTP delivery, and alert-test CLI on moq-metrics](/quest/m4/server-alerting-and-cli.md) - completes drop-in VictoriaMetrics/Prometheus replacement

## Hosts

- linux - native server binary build and HTTP interop tests run on Linux
- x86_64 - native executable backend targets x86-64 Linux
