# [S] Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics

## Goal

Mount the proven Rattle ingest decoders (`rattle/metrics_prom` and `rattle/metrics_otlp`) onto authenticated HTTP routes in `moq-metrics` (unblocked by upstream `kixel-net` work) so Prometheus servers that send Remote Write 2.0, historical text backfill imports, and OpenTelemetry SDK exporters can push directly into `moq-dev/metrics`:
- `POST /api/v1/write` — Prometheus Remote Write 2.0 (zstd/snappy decompression → `metrics_prom`)
- `POST /api/v1/import/prometheus` — timestamped Prometheus text import (`metrics_prom`, routing past-window samples to `metrics_store`'s direct-to-Tier-2 `ingest_historical`)
- `POST /v1/metrics` — OTLP/HTTP metrics protobuf and JSON (`metrics_otlp`)

Non-goals: writing the pure Rattle parsers (`/rattle/metrics_prom/README.md`, `/rattle/metrics_otlp/README.md`), the companion `moq-metrics-agent` scraper/shipper (`/quest/m3/metrics-agent-scraper.md`), journald full-text log shipping, or scraping remote fleet hosts over inbound firewalls.

## Plan

- **HTTP authentication, decompression, & scope enforcement (`rattle/metrics_server/`):**
  - Every HTTP ingest route (`/api/v1/write`, `/api/v1/import/prometheus`, `/v1/metrics`) requires an mTLS client cert or verified bearer token with explicit `push` permission on the target scopes. Construct `metrics_ring::Source` from the push grant and authenticated role. Refuse missing authentication with `401`.
  - Bound decompression of `zstd` and `snappy` bodies. Pass the authenticated `Grant` and `PrincipalRole` to `metrics_prom` or `metrics_otlp` and submit canonical `metrics_wire` v4 batches to the engine. Route historical text imports through `ingest_historical`, which deduplicates cumulative snapshots before differencing. Apply signal-specific deduplication within raw retention and additive-only rollups beyond it per the [compaction core](/rattle/metrics_compact/README.md).
  - **Atomic multi-batch admission & bounded HTTP request-digest dedup:** when a single HTTP OTLP/PRW2/text request spans multiple `metrics_wire` batches (`> MAX_BATCH_SAMPLES`) or splits between `HotRing` and `ingest_historical`, pre-check authorization, clock, and aggregate capacity across **every** chunk before committing any chunk so `429`/`503` backpressure leaves zero chunks applied. For post-commit transport-timeout retries, track committed `(principal_id, request_digest)` entries in a bounded HTTP-layer dedup ring for the configured retry horizon. Reserve space before admission and backpressure when full. In durable mode log the entire bounded request as one checksummed unit with its key and expiry, checkpoint live entries and restore them before accepting retries. Test a crash after commit before the HTTP response.
  - Validate client-derived scopes and reserved namespaces (`moq.*`, `.self`) both early during decoding and authoritatively inside `HotRing::ingest` / `metrics_store::ingest_historical`, mapping `IngestOutcome::ClockJump` to retryable `503` before admission, `IngestOutcome::Unauthorized` to `403 Forbidden`, `IngestOutcome::Backpressure` to `429 Too Many Requests` / `503 Service Unavailable` (without burning dedup state), and returning per-reason drop counts (`invalid_value`, `negative_counter`, `late`, `future`, `cardinality`, `kind`, `bytes`) via OTLP `partial_success.rejected_data_points` and PRW2/text diagnostic headers/JSON rather than silent `204` when any sample is dropped.
  - Keep `/api/v1/write` fail-closed on Remote Write 2.0: return `415 Unsupported Media Type` on Remote Write 1.0 payloads (`PromError::Unsupported` in `rattle/metrics_prom/src/prw2.rt:109-110`) and on malformed or unsupported `X-Prometheus-Remote-Write-Version` headers, without guessing metric types from names or silently reinterpreting PRW 1.0 samples. `vmagent` only speaks Remote Write 1.0 (`0.1.0`), so it is replaced by `moq-metrics-agent` (`/quest/m3/metrics-agent-scraper.md`) rather than served here.
- **Verification:**
  - Interop-test the compiled `moq-metrics` binary end to end against a Prometheus 3.x server sending Remote Write 2.0 (with `--enable-feature=st-storage,metadata-wal-records`, without which it sends no starts or types), Prometheus text import fixtures, and OpenTelemetry SDK OTLP/HTTP exporters — asserting Prometheus 3.x request headers, wire version, metric metadata/types, counter start timestamps, and HTTP response classification separately, alongside cross-tenant scope rejection (`403`), reserved `moq.*` rejection from non-relay principals, unknown-start counters establishing a zero-spike baseline, `STALE_NAN` → `EndOfSeries` clearing live series immediately, per-sample non-stale `NaN`/`±Inf` drop accounting, and past-timestamped `/api/v1/import/prometheus` dedup.
  - Add negative-compatibility HTTP tests on `/api/v1/write` verifying that the captured `tests/metrics_prom/vmagent.hex` payload (`X-Prometheus-Remote-Write-Version: 0.1.0`) and malformed or unsupported `X-Prometheus-Remote-Write-Version` headers return `415 Unsupported Media Type` with zero ingested samples.
  - Force capacity exhaustion on the last chunk of a mixed historical/live request. Verify no partial commit, then retry after a lost response and a restart within the retry horizon and check the increase is counted once.

## Closes

- [ingest: vmagent can't send Remote Write 2.0, so the planned interop test can't pass](https://github.com/moq-dev/metrics/issues/75)

## Required

- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - hosts the PRW2, text import, and OTLP/HTTP endpoints

## Related

- [Companion Prometheus scraper and shipper (moq-metrics-agent)](/quest/m3/metrics-agent-scraper.md) - shares `metrics_prom`'s OpenMetrics parser
- [Mount PromQL HTTP endpoints, alert loop, webhook delivery, and alert-test CLI](/quest/m4/promql-compat-and-alerts.md) - completes drop-in VictoriaMetrics/Prometheus replacement

## Hosts

- linux - native server binary build and HTTP interop tests run on Linux
- x86_64 - native executable backend targets x86-64 Linux
