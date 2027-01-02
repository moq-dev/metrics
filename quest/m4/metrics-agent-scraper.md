# [M] Companion Prometheus scraper and shipper (moq-metrics-agent)

## Goal

Ship `moq-metrics-agent`, a lightweight companion scraper/shipper (replacing `vmagent`) that scrapes loopback and authenticated remote HTTPS Prometheus `/metrics` endpoints, parses exposition text using the proven Rattle parser from `rattle/metrics_prom`, buffers recent batches in a bounded on-disk replay spool across collector restarts or certificate renewals, and pushes compact `metrics_wire` v4 batches over `kixel-net` `PUBLISH` (direct P2P or relayed, dual-pushing to HA collectors) — with optional HTTPS `POST /v1/ingest` mode for operators requiring strict per-batch post-`fsync` spool-trim confirmation.

Non-goals: server-side HTTP ingest routes (`/quest/m3/ingest-adapters.md`), journald full-text log shipping, or scraping remote fleet hosts over inbound firewalls (host telemetry stays push-only over `kixel-net` `PUBLISH`).

## Plan

- **Scraper & config (`rattle/metrics_agent/`):**
  - Scrape configured loopback targets (`node_exporter`, local services) and authenticated remote HTTPS targets (custom CA bundle + basic-auth or bearer credential files) on configurable intervals (e.g. 1s or 15s), using panic-free `std::env::{try_args, var_bytes}`, `std::time::Instant::try_now()`, `std::net::dns::Resolver`, `std::signal::Signals`, and a `calls_named [...]` syscall allowlist in `specs/Allows.antt`.
  - Reuse the proven OpenMetrics / Prometheus text parser in `rattle/metrics_prom` so `<name>_created` folds into `Cumulative { start_ms: Some(t) }` and plain Prometheus counters without `_created` emit `Cumulative { start_ms: None }` (preventing false spikes on agent restart).
- **Bounded on-disk replay spool & `PUBLISH` dual-push:**
  - Spool timestamped `metrics_wire` v4 frames into a strictly bounded segmented disk ring via native `std::os::linux` + `std::fs::logged` and `do { ... } finally { ... }` cleanup (dropping oldest segments with explicit diagnostic counters if disk cap is reached).
  - Because `Service::MoqPush` is unacked, retain sent segments on disk for a configurable `replay_window_ms` (default 60s) rather than trimming immediately on QUIC write, and on **every push reconnect** replay the retained window (plus unsent segments queued while disconnected) on the ascending `counters` track using its monotonic `batch_id` so `HotRing` deduplicates already-applied batches and `metrics_store`'s direct-to-Tier-2 `ingest_historical` absorbs older scrapes: cumulative counters and histograms on `counters` recover exact totals across arbitrary collector outages. On the `Order::Descending` `gauges` track, `HotRing`'s `Series::set_gauge` `is_past` guard rejects older in-window timestamps arriving after a newer gauge scrape as `Refusal::Late`, so unacked `Service::MoqPush` reconnects recover only the **latest** gauge snapshot on `gauges` (never replaying older in-window gauge points behind a newer tick). Support an optional HTTPS `POST /v1/ingest` sink (already mounted on `moq-metrics`) for operators who require strict synchronous post-`fsync` spool trimming or lossless ascending replay of every intermediate gauge scrape across collector crashes and outages.
  - Drive `rattle/metrics_push`'s unacked `Service::MoqPush` emitter (pushing to `<scope>` Broadcast Paths with per-stream `batch_id` isolation across canonical `counters` — carrying cumulative counters & histograms — and `gauges` tracks, dual-pushing to HA collectors directly or via `Offer::with_listener(identity)` on one canonical prefix, and adopting `Compression::Deflate` once [moq-dev/moq#15271](https://github.com/moq-dev/moq/issues/15271) and `Switch::listeners` once [moq-dev/moq#15272](https://github.com/moq-dev/moq/issues/15272) land).
- **Verification:**
  - Prove `#![never_panics]` and bounded queue/memory ceilings on the sans-IO scraper scheduler and spool ring in Rattle.
  - Interop-test against `prometheus-node-exporter` and an authenticated remote HTTPS `/metrics` target, explicitly verifying: agent restart with unknown-start counters producing zero fake spike, collector `SIGKILL` + reconnect over `Service::MoqPush` replaying `replay_window_ms` cleanly on `counters` with zero duplicate counting and latest-value `gauges` recovery (plus lossless intermediate gauge scrape replay and strict post-`fsync` spool trimming via the optional HTTPS `POST /v1/ingest` sink), and dual-push HA delivery over `kixel-net` `PUBLISH`.

## Required

- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - transport used by `moq-metrics-agent`

## Hosts

- linux - Rattle proving and native agent binary build run on Linux
