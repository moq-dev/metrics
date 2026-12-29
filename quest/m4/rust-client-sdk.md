# [M] Zero-divergence Rust emitter and query SDK (moq-metrics-client)

## Goal

Publish `rs/moq-metrics-client/`: an ergonomic, zero-divergence Rust client SDK compiled straight from the proven Rattle cores via `mir2rs` (`metrics_core`, `metrics_wire`, `metrics_sketch`, `metrics_query`, `metrics_serve`, and `metrics_push`), providing a lock-free/atomic high-throughput emitter pushing over `kixel-net` `PUBLISH` and a typed query subscriber consuming `Service::Moq` timed tracks for services, relays, and agents.

Non-goals: browser/TypeScript WASM bindings (`/quest/m4/wasm-sdk.md`) or `moq-relay` semantic conventions and `moq-stats` replacement adapter (`/quest/m4/moq-relay-integration.md`).

## Plan

- **Rust emitter (`rs/moq-metrics-client/`):**
  - Wrap `mir2rs`-generated `metrics_core`, `metrics_wire`, `metrics_sketch`, and `metrics_push` behind an ergonomic Rust registry API (`counter()`, `gauge()`, `histogram()`, `event()`, scoped handles) that batches and pushes via `kixel-net` `PUBLISH` on a configurable tick (default 1s) without blocking hot media/request threads.
- **Rust query subscriber (`rs/moq-metrics-client/`):**
  - Wrap `mir2rs`-generated `metrics_query` and `metrics_serve` decoders to provide typed query subscription streams over `moq-net` / `kixel-net` returning stitched historical + live frames from `Service::Moq` timed tracks.
- **Verification:**
  - Verify bit-for-bit parity between native Rattle and `mir2rs` Rust using the same recorded wire frames, exponential histogram quantiles, canonical query track names, and `metrics_serve` timed groups as the WASM SDK. Check the `metrics_live` column offsets, little-endian values and UTF-8 table through the generated decoder.
  - End-to-end test emitter push and live+historical query subscriptions against `moq-metrics`.

Decided 2026-12-28 (afk, `/quest-afk` anti-misuse contract):
- ✅ Expose typed bounded instruments and per-destination emitter typestate, propagate scoped `DataQuality` through query streams, and enforce local cardinality ceilings before enqueueing.

## Required
- [Typed auth, range, and quality primitives](/quest/m0/core-auth-and-range-primitives.md) - supplies `DataQuality`

- [Mount Service::Moq query tracks on moq-metrics and relay fan-out soak](/quest/m3/moq-query-tracks.md) - supplies the live `Service::Moq` timed query track server endpoint tested end to end
- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - supplies the native `PUBLISH` wire contract and collector target for the Rust emitter SDK

## Related

- [Standard MoQ relay metric conventions and moq-stats replacement adapter](/quest/m4/moq-relay-integration.md) - first Rust SDK consumer
- [Zero-divergence browser and JS WASM SDK (metrics_sdk and @moq/metrics)](/quest/m4/wasm-sdk.md) - browser/TS sibling SDK generated from the same Rattle cores

## Hosts

- linux - `snek` builds and proves the generated Rust artifacts on Linux
