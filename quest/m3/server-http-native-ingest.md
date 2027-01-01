# [S] Mount authenticated HTTPS native metrics_wire v4 ingest (POST /v1/ingest) and shared HTTP ingest foundation

## Goal

Lay down the shared HTTP ingest foundation in `rattle/metrics_server_core` and `rattle/metrics_server` and mount authenticated `POST /v1/ingest` accepting native `metrics_wire` v4 frames (optionally `zstd`-compressed) so relays, services, CI pipelines, and autonomous agents can push exact 64-bit counters, `Delta` counters, `ExponentialHistogram`s, `EndOfSeries` markers, and structured `Event`s into `moq-metrics` over HTTPS immediately—without waiting on upstream `kixel-net` `PUBLISH` (`moq-dev/moq#14679`).

Non-goals: Prometheus Remote Write 2.0, Prometheus text import, or OTLP/HTTP adapters (tracked in [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md), which builds on this HTTP ingest foundation), or `kixel-net` `PUBLISH` QUIC transport ([kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md)).

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Add authenticated `POST /v1/ingest` for native `metrics_wire` v4 in `m3` ahead of PRW2/OTLP route mounting:** Prometheus and OTLP adapters normalize numbers to floats and cannot carry structured `Event`s, leaving 100% of native wire v4 and structured-event ingest blocked on `moq-dev/moq#14679`. Building `POST /v1/ingest` first also establishes head-first authenticated HTTP body caps, bounded `Content-Encoding: zstd` decompression, `Envelope::set_request` wiring onto `metrics_store`'s existing durable request-digest dedup, and `IngestOutcome` → HTTP status mapping cleanly once for all HTTP ingest routes (rejected: waiting on `moq#14679` with zero native/event network ingest).

- **Shared HTTP ingest foundation (`rattle/metrics_server_core/src/http.rt`, `rattle/metrics_server/src/{serve,store,zstd}.rt`):**
  - **Head-first authorization before large-body buffering:** split `http::parse` / `serve.rt:174-176` so request headers are parsed and `route` + `authorize` run on the head *before* buffering any body above the existing 128 KiB limit—rejecting unauthenticated (`401`), unauthorized (`403`), unknown-route (`404`), wrong-method (`405`), unsupported-encoding (`415`), or oversized (`413`) requests immediately without allocating multi-megabyte buffers for anonymous peers.
  - Replace the single global `MAX_BODY = 128 KiB` cap and blanket `Content-Encoding => 415` rejection in `http.rt:16,74-75` with explicit per-route body caps (keeping `/v1/query` at 128 KiB and bounding `/v1/ingest` at 4 MiB compressed / 8 MiB decoded) and `Content-Encoding` negotiation (`identity` and bounded `zstd`, rejecting unknown encodings with `415`). Add a `zstd::decompress_bounded(stored, max_bytes)` helper alongside `zstd::decompress(stored, raw_len)` (since HTTP bodies do not declare an exact decoded length) that caps allocation at `max_bytes` and truncates to the actual byte count returned by `metrics_zstd_decompress`.
  - **Wire existing `metrics_store` durable request dedup and whole-envelope pre-check (no duplicate dedup layer):** compute the `(principal_id, request_digest)` key at the HTTP edge and pass it into `metrics_store::Envelope::set_request(digest, expires_ms)` (`rattle/metrics_store/src/source.rt:162`), relying on `metrics_store`'s existing atomic log record, `Engine::admit` whole-envelope authorization/capacity/`has_request_room` pre-check (`engine.rt:202-222`), and `DedupCheckpoint` persistence (`dedup.rt:192-215`) rather than adding a second HTTP dedup ring or log format. Wire `rattle/metrics_server/src/store.rt` to propagate `Envelope::set_request` cleanly across both live and mixed `ingest_historical` requests so capacity exhaustion leaves zero chunks applied.
  - Map `IngestOutcome` consistently across all HTTP ingest routes: `ClockJump` → retryable `503`, `Unauthorized` → `403 Forbidden`, `Backpressure` → `429`/`503` (without burning dedup state), `Stale` → `409`/`422`, and missing credentials → `401`.
- **Mount `POST /v1/ingest` (`metrics_wire` v4) with stable per-sender `emitter_id`:**
  - Require `Action::Push` (mTLS client cert or verified bearer token) and derive a stable per-sender `emitter_id` for `metrics_ring::Source::new` (`rattle/metrics_ring/src/source.rt:19`) by hashing `(principal_id, X-Moq-Emitter-Id)` (requiring a validated bounded `X-Moq-Emitter-Id` header on any batch carrying `Delta` series so multiple workers sharing one bearer token never evict each other's 2-run `emitter.rt` dedup slots and double-count retries; falling back to principal-scoped ID only for non-`Delta` batches or returning `400` if omitted on `Delta`).
  - Enforce reserved `moq.*` for `Relay`/`System` and `.self` for `System`, decode `metrics_wire` v4 batches (`application/x-moq-metrics-v4` or `application/octet-stream`), route past-window batches to `ingest_historical`, and return structured JSON diagnostics including per-reason drop counts rather than silent `204` when samples are dropped.
- **Verification:**
  - Integration-test `POST /v1/ingest` against the compiled `moq-metrics` binary over TLS: counters (`Delta` and `Cumulative`), gauges, `ExponentialHistogram`s, `EndOfSeries`, and structured `Event`s round-tripped back through `POST /v1/query`; unauthenticated >128 KiB body rejected immediately at header parse without buffering; `Content-Encoding: zstd` (varying decoded sizes below the cap) and oversized-expansion rejection; cross-tenant `403` and non-relay `moq.*` refusal; multi-worker shared-token `Delta` pushes with distinct `X-Moq-Emitter-Id` headers retrying re-chunked batches without double-counting (and missing `X-Moq-Emitter-Id` on `Delta` rejected with `400`); mixed historical/live capacity exhaustion leaving zero partial commits; and crash-after-commit retry within the retry horizon counting exactly once via `Envelope::set_request`.
  - Regenerate and publish MIR for `metrics_server_core` and `metrics_server`; pass `nix develop --command just ci` on x86-64 Linux.

## Required

- [Fix metrics_server NTP clock-jump wedge, Landlock <6.12 fallback, lock/buffer bounds, and sleep tests](/quest/m3/server-hardening-and-landlock-compat.md) - settles server concurrency, response-buffer bounds, and clock handling before mounting HTTP ingest routes
- [Fix metrics_store clock/admit bugs, O(N) dedup DoS, BlockCache eviction, and native_ffi edges](/quest/m2/store-durability-and-cache-hardening.md) - replaces `DedupCheckpoint`'s `O(65,536)` linear scans before HTTP ingest routes activate `Envelope::set_request` in production

## Related

- [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) - reuses this shared HTTP ingest foundation, per-route body caps, and durable request-digest dedup

## Hosts

- linux - native server binary build and HTTPS integration tests run on Linux
- x86_64 - native executable backend targets x86-64 Linux
