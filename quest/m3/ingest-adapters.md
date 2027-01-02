# [M] Mount OTLP/HTTP and timestamped text import routes on moq-metrics

## Goal

Extend the [native server](/rattle/metrics_server/README.md#prometheus-remote-write-20) ingest path shared by Native v4 and Remote Write 2.0. Mount the proven parsers on these authenticated routes.

- `POST /api/v1/import/prometheus` — timestamped Prometheus text import (`metrics_prom`, routing past-window samples to `metrics_store`'s direct-to-Tier-2 `ingest_historical`)
- `POST /v1/metrics` — OTLP/HTTP metrics protobuf and JSON (`gzip`/`zstd`/plain → `metrics_otlp`)

Non-goals: writing the pure Rattle parsers (`/rattle/metrics_prom/README.md`, `/rattle/metrics_otlp/README.md`), native v4 and Remote Write 2.0 ingest ([native server](/rattle/metrics_server/README.md)), the companion `moq-metrics-agent` scraper/shipper ([Companion Prometheus scraper and shipper (moq-metrics-agent)](/quest/m4/metrics-agent-scraper.md)), journald full-text log shipping, or scraping remote fleet hosts over inbound firewalls.

## Plan

- **Per-route body caps & bounded decompression (`rattle/metrics_server_core/src/http.rt`, `rattle/metrics_server/`):**
  - Build on the shared HTTP ingest foundation in the [native server](/rattle/metrics_server/README.md) (head-first auth before large-body buffering, per-route `MAX_BODY`, `Action::Push` `Source` construction, `Envelope::set_request` dedup wiring, and `IngestOutcome` → HTTP status mapping).
  - Configure per-route decoded/compressed caps aligned with each parser's documented budgets (`8 MiB` decoded for `/api/v1/import/prometheus`, `4 MiB` decoded for `/v1/metrics`), failing closed with `413` on oversized bodies or decompression bombs before parsing.
  - Support `Content-Encoding` per route:
    - `zstd`: reuse the bounded `zstd::decompress_bounded(stored, max_bytes)` helper from the [native server](/rattle/metrics_server/README.md) (returning actual decoded length up to the route cap rather than requiring an exact `raw_len`).
    - `gzip` (sent by OTLP/HTTP exporters and optional text imports): support bounded `gzip` decompression (pure Rattle inflate with CRC-32 and ISIZE validation, without new foreign assumptions), refusing unknown `Content-Encoding` values with `415`.
- **HTTP route wiring & edge compatibility (`rattle/metrics_server_core/`, `rattle/metrics_server/`):**
  - Pass the authenticated `Grant` and `PrincipalRole` to `metrics_prom` or `metrics_otlp` and submit canonical `metrics_wire` v4 batches to the engine. Route historical text imports through `ingest_historical`, which deduplicates cumulative snapshots before differencing. Apply signal-specific deduplication within raw retention and additive-only rollups beyond it per the [compaction core](/rattle/metrics_compact/README.md).
  - Validate client-derived scopes and reserved namespaces (`moq.*`, `.self`) both early during decoding and authoritatively inside `HotRing::ingest` / `metrics_store::ingest_historical`, returning per-reason drop counts (`invalid_value`, `negative_counter`, `late`, `future`, `cardinality`, `kind`, `bytes`) via OTLP `partial_success.rejected_data_points` and text diagnostic headers/JSON rather than silent `204` when any sample is dropped.
- **Verification:**
  - Interop-test the compiled `moq-metrics` binary with timestamped text fixtures and real OpenTelemetry SDK OTLP/HTTP exporters from Nix (protobuf and JSON, plain and gzip). Verify response classification, cross-tenant and reserved-name refusal, unknown-start baselines, stale markers, non-finite drop accounting and historical text deduplication. Run the suites in parallel without sleeps or retries.
  - Fuzz bounded gzip with reference vectors, truncations, mutations and bombs. Verify the heap ceiling, OOM refusal and wasm32 parity. Profile realistic OTLP bodies against a memory copy in five alternating gated pairs and report input and output rates, CPU, median and range.
  - Test per-namespace admission shared with the existing writes. Document limits and minimal exporter configuration.
  - Force capacity exhaustion on the last chunk of a mixed historical/live request. Verify no partial commit, then retry after a lost response and a restart within the retry horizon and check the increase is counted once.

## Closes

- [ingest: vmagent can't send Remote Write 2.0, so the planned interop test can't pass](https://github.com/moq-dev/metrics/issues/75)

## Related

- [Companion Prometheus scraper and shipper (moq-metrics-agent)](/quest/m4/metrics-agent-scraper.md) - shares `metrics_prom`'s OpenMetrics parser
- [Mount live alert loop, HA webhook/SMTP delivery, and alert-test CLI on moq-metrics](/quest/m4/server-alerting-and-cli.md) - completes drop-in VictoriaMetrics/Prometheus replacement

## Hosts

- linux - native server binary build and HTTP interop tests run on Linux
- x86_64 - native executable backend targets x86-64 Linux
