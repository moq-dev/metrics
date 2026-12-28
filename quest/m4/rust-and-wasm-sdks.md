# [M] Zero-divergence Rust (mir2rs) and browser WASM (snek js) SDKs

## Goal

Publish ergonomic, zero-divergence client SDKs compiled straight from the proven Rattle cores via `snek`:
1. **Rust crates (`mir2rs`):** `moq-metrics-client` (high-throughput lock-free/atomic emitter pushing over `kixel-net` `PUBLISH`, plus query subscriber consuming `Service::Moq` timed tracks) for services, relays, and agents.
2. **Browser / TypeScript package (`snek js` / `mir2llvm -> wasm32`):** `@moq/metrics` enabling web dashboards and apps to subscribe to live+historical MoQ query tracks over WebTransport, decode compact columnar/delta frames in WASM with zero hand-written JS codec duplication, and optionally push client-side telemetry.

Non-goals: hand-maintained TypeScript reimplementations of codecs, histograms, or query canonicalizers, or framework-specific chart components (keep `@moq/metrics` headless and UI-agnostic).

## Plan

- **Rust emitter & consumer (`rs/moq-metrics-client/`):**
  - Wrap `mir2rs`-generated `metrics_wire`, `metrics_sketch`, and `metrics_query` behind an ergonomic Rust registry API (`counter()`, `gauge()`, `histogram()`, `event()`, scoped handles) that batches and pushes via `kixel-net` `PUBLISH` on a configurable tick (default 1s) without blocking hot media/request threads.
  - Provide typed query subscription streams over `moq-net` / `kixel-net` returning stitched historical + live frames.
- **Browser / Node / Bun WASM SDK (`js/metrics/` via `snek js`):**
  - Compile `metrics_wire`, `metrics_sketch`, `metrics_query`, and `metrics_live`'s frame decoder into one small `wasm32` module via `mir2llvm`. The bootstrap pin uses `mir2llvm-web` for this. Use `snek js` once the pin includes [the wasm32 backend](https://github.com/kixel-ai/rattle2/issues/568).
  - Expose a clean TypeScript API accepting any `@moq/net` connection/origin: `client.query("metrics('...') | rate(10s) | sum by (region)")` returns an async iterable / reactive signal of stitched history + 1s live updates, plus client-side quantile/delta helpers.
- **Verification:**
  - Verify bit-for-bit parity between native Rattle, `mir2rs` Rust, and `wasm32` (Node, Bun, headless Chromium) across recorded wire frames, exponential histogram quantiles, and canonical query track names.
  - Measure `.wasm` gzipped bundle size and per-frame decode latency in browser benchmarks.

## Required

- [Serve canonical live+historical queries over Service::Moq timed tracks](/quest/m3/moq-query-tracks.md) - wire contract consumed by both SDKs

## Related

- [Standard MoQ relay metric conventions and moq-stats replacement adapter](/quest/m4/moq-relay-integration.md) - first Rust SDK consumer

## Hosts

- linux - `snek` builds and proves the generated Rust and WASM artifacts on Linux
