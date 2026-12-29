# [M] Companion Prometheus scraper and shipper (moq-metrics-agent)

## Goal

Ship `moq-metrics-agent`, a lightweight companion scraper/shipper (replacing `vmagent`) that scrapes loopback and authenticated remote HTTPS Prometheus `/metrics` endpoints, parses exposition text using the proven Rattle parser from `rattle/metrics_adapters`, buffers unsent batches in a bounded on-disk queue across collector restarts or certificate renewals, and pushes compact `metrics_wire` v3 batches over `kixel-net` `PUBLISH` (direct P2P or relayed, dual-pushing to HA collectors).

Non-goals: server-side HTTP ingest routes (`/quest/m3/ingest-adapters.md`), journald full-text log shipping, or scraping remote fleet hosts over inbound firewalls (host telemetry stays push-only over `kixel-net` `PUBLISH`).

## Plan

- **Scraper & config (`rattle/metrics_agent/`):**
  - Scrape configured loopback targets (`node_exporter`, local services) and authenticated remote HTTPS targets (custom CA bundle + basic-auth or bearer credential files) on configurable intervals (e.g. 1s or 15s), using panic-free `std::env::{try_args, var_bytes}`, `std::time::Instant::try_now()`, `std::net::dns::Resolver`, `std::signal::Signals`, and a `calls_named [...]` syscall allowlist in `specs/Allows.antt`.
  - Reuse the proven OpenMetrics / Prometheus text parser in `rattle/metrics_adapters` so `<name>_created` folds into `Cumulative { start_ms: Some(t) }` and plain Prometheus counters without `_created` emit `Cumulative { start_ms: None }` (preventing false spikes on agent restart).
- **Bounded on-disk replay queue & `PUBLISH` dual-push:**
  - Spool unsent timestamped `metrics_wire` v3 frames into a strictly bounded segmented disk queue via native `std::os::linux` + `std::fs::logged` and `do { ... } finally { ... }` cleanup (dropping oldest segments with explicit diagnostic counters if disk cap is reached) so collector restarts or cert renewals lose no recent scrape intervals.
  - Drive `rattle/metrics_push`'s emitter state machine to dual-push to configured HA collectors (direct P2P mTLS or relayed prefixes) with independent per-destination retry/backpressure handling; replayed batches whose timestamps are older than the collector's hot-ring window route through `metrics_store`'s direct-to-Tier-2 `ingest_historical` path rather than being dropped by `metrics_ring`.
- **Verification:**
  - Prove `#![never_panics]` and bounded queue/memory ceilings on the sans-IO scraper scheduler and spool ring in Rattle.
  - Interop-test against `prometheus-node-exporter` and an authenticated remote HTTPS `/metrics` target, explicitly verifying: agent restart with unknown-start counters producing zero fake spike, bounded disk queue replay across a collector restart, and dual-push HA delivery over `kixel-net` `PUBLISH`.

## Required

- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - transport used by `moq-metrics-agent`
- [Server-side Prometheus Remote Write 2.0, text import, and OTLP/HTTP ingest adapters](/quest/m3/ingest-adapters.md) - provides the shared proven OpenMetrics/Prometheus text parser in `rattle/metrics_adapters`

## Related

- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - receives batches pushed by the agent

## Hosts

- linux - Rattle proving and native agent binary build run on Linux
