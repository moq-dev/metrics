# [M] Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API

## Goal

Assemble `moq-metrics`: a single static native x86-64 Linux server binary compiled from Rattle via `snek` (`epoll` + `timerfd` + Landlock confinement + `specs/Allows.antt` OOM-abort freedom on Rattle allocations, with small audited `native_ffi` seams only for TLS/AEAD, batched UDP, disk fsync, HTTP, zstd, and S3/B2 HTTP) that runs `kixel-net` `PUBLISH` ingest, 3-tier storage + background compaction, stateless `Service::Moq` timed query tracks, and an authenticated HTTP/JSON query API for CLI and agents.

Non-goals: PromQL HTTP endpoints (`/quest/m4/promql-compat-and-alerts.md`) or distributed sharding rings (HA runs as a dual-push active/active pair where emitters push to both nodes' distinct prefixes or endpoints — e.g. `ingest/a` and `ingest/b` — so each node holds a complete independent copy without splitting `Service::MoqPush` traffic).

## Plan

- **Native event loop & confinement (`rattle/metrics_server/src/main.rt`):**
  - Follow `rattle/native_relay` and `rattle/native_moq`: single-binary worker loop with explicit config (listen addresses, TLS/mTLS identity, revocation/grant table watcher, local WAL/Tier 2 data directory, optional S3/B2 Tier 3 bucket, retention & cardinality budgets).
  - Lock down filesystem paths (data dir + cert dir only) with `rattle/lockdown` (Landlock) before accepting any peer packet, and handle `SIGTERM`/`SIGINT` via `std::signal::Signals` to flush hot rings and seal WAL cleanly.
  - Document every foreign axiom explicitly in `.verdict.axioms` and `README.md` (`<!-- proven -->` table).
- **Authenticated HTTP/JSON API for CLI and agents:**
  - Every HTTP route requires an authenticated identity (mTLS client cert or verified `moq-auth` bearer token) carrying explicit granted `Scope` prefixes and principal role; unauthenticated or out-of-scope requests fail closed (`401`/`403`).
  - `POST /v1/query` — execute one-shot range/instant pipeline query intersected with the caller's granted scope and return compact JSON/columnar response (alongside the deterministic stateless MoQ track path `<scope>/.metrics/q/<canonical-b64url>` if the caller wants to upgrade to a live subscription — zero server-side registration state).
  - `GET /health` and self-metrics (the server emits its own operational metrics into its own local ring under `.self/`).
- **Verification:**
  - Prove `#![never_panics]` and confinement on the native Rattle loop (modulo documented foreign axioms).
  - Integration-test HTTP auth enforcement (unauthenticated 401, cross-tenant scope 403, revoked cert rejection) and dual-push HA failover (killing node A while node B serves identical totals with stateless track paths).
  - Soak-test the compiled binary on x86-64 Linux under sustained 100k samples/sec ingest + concurrent live MoQ subscribers + background compaction + `SIGKILL` crash/recovery, recording memory RSS, bytes/sample, and p99 tick latency.

## Required

- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - native ingest path
- [Serve canonical live+historical queries over Service::Moq timed tracks](/quest/m3/moq-query-tracks.md) - native query track serving

## Related

- [Prometheus Remote Write 2.0, OTLP/HTTP, and local scrape ingest adapters](/quest/m3/ingest-adapters.md) - mounts optional HTTP ingest endpoints and ships the companion local shipper
- [PromQL read compatibility and typed alerting rules](/quest/m4/promql-compat-and-alerts.md) - adds PromQL routes and alert evaluation to this binary

## Hosts

- linux - native Rattle binary and Landlock confinement require Linux
- x86_64 - Rattle's native executable backend targets x86-64 Linux
