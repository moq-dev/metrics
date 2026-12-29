# [S] Mount Service::Moq query tracks on moq-metrics and relay fan-out soak

## Goal

Mount `rattle/metrics_serve` onto `moq-metrics`'s transport-agnostic `Engine` and native event loop so any subscriber holding a MoQ `Subscribe` grant on `<scope>` can subscribe to `<scope>/.metrics/q/<canonical-b64url>` or `<scope>/.metrics/view/<name>` over `Service::Moq`, receiving faster-than-real-time historical backfill transitioning seamlessly onto Tier 1's 1-second live tail — cached and fanned out by `moq-relay` at O(1) server evaluation cost.

Non-goals: sans-IO track addressing, grant containment, or timed group framing (`/quest/m3/moq-query-tracks-core.md`), PromQL syntax parsing (`/quest/m4/promql-evaluator-core.md`), or browser SDK bindings (`/quest/m4/wasm-sdk.md`).

## Plan

- **Server binary mounting (`rattle/metrics_server/`):**
  - Wire `rattle/metrics_serve` into `moq-metrics`'s `Engine` and native `Service::Moq` event loop, passing each subscriber's authenticated MoQ `Subscribe` grant on `<scope>`, serving historical backfill and live `Timescale::MILLI` timed groups, and driving demand-driven `metrics_live` view creation and idle-grace teardown.
- **Verification:**
  - Run an end-to-end relay fan-out & soak test against the compiled `moq-metrics` binary through `moq-relay`: 100 concurrent subscribers watching the same canonical query trigger exactly 1 live view evaluation on the metrics server, sustaining 100k samples/sec ingest + concurrent live MoQ subscribers + background compaction without missed ticks or memory growth.

## Required

- [Sans-IO MoQ query track router and timed group framing (metrics_serve)](/quest/m3/moq-query-tracks-core.md) - supplies the proven sans-IO track router, grant checks, and timed group framing
- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - hosts `Service::Moq` query tracks on its transport-agnostic `Engine`

## Related

- [Zero-divergence browser and JS WASM SDK (metrics_sdk and @moq/metrics)](/quest/m4/wasm-sdk.md) - consumes these timed tracks in browsers
- [Zero-divergence Rust emitter and query SDK (moq-metrics-client)](/quest/m4/rust-client-sdk.md) - consumes these timed tracks in Rust

## Hosts

- linux - native Rattle server binary and relay soak run on Linux
- x86_64 - native executable backend targets x86-64 Linux
