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
- **Browser / Node / Bun WASM SDK (`rattle/metrics_sdk/` + `js/metrics/` via `snek js`):**
  - Wrap `metrics_core`, `metrics_wire`, `metrics_sketch`, `metrics_query`, and `metrics_live`'s frame decoder inside one thin `rattle/metrics_sdk` facade crate compiled into a single small `wasm32` module via native **`snek js`** (`mir2llvm`, unlocked by `/quest/m0/bump-snek-pin-and-wasm32-cutover.md`, with multi-crate `library.toml` joining and `--size` optimization). Keep `metrics_sdk` free of mutable statics and thread-locals so `mir2llvm`'s zero-dispose JS `api.arena(...)` stays enabled, and mark exported error enums `#[non_exhaustive]`.
  - Exchange **flat columnar binary frames** across the JS↔WASM boundary: `metrics_live` writes explicit 8-byte-aligned little-endian numeric columns + one UTF-8 string table + header offsets into a `Vec<u8>`, inbound wire bytes pass into a single decode call via `snek js`'s zero-copy `reserve(len)` regions, and decoded frames copy out **once** via **`copyOut` / `copyBytes`** into an owned JS `ArrayBuffer` (8-byte aligned from offset 0 so `Float64Array`/`BigInt64Array` views never throw `RangeError` and remain valid across async-iterable ticks after subsequent WASM calls or memory growth, instead of returning ephemeral `view(handle)` subarrays), so decoding a 1,000-row live tick takes **1 WASM call + 1 copy + 1 `TextDecoder.decode`** with zero per-field `Symbol.dispose()` boilerplate.
  - Expose a clean TypeScript API accepting any `@moq/net` connection/origin: `client.query("metrics('...') | rate(10s) | sum by (region)")` returns an async iterable / reactive signal of stitched history + 1s live updates, plus client-side quantile/delta helpers.
- **Verification:**
  - Verify bit-for-bit parity between native Rattle, `mir2rs` Rust, and `wasm32` (Node, Bun, headless Chromium) across recorded wire frames, exponential histogram quantiles, and canonical query track names.
  - Measure `.wasm` gzipped bundle size and per-frame decode latency in browser benchmarks.

## Required

- [Serve canonical live+historical queries over Service::Moq timed tracks](/quest/m3/moq-query-tracks.md) - wire contract consumed by both SDKs
- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - supplies the native `PUBLISH` wire contract and collector target for the Rust emitter SDK

## Related

- [Standard MoQ relay metric conventions and moq-stats replacement adapter](/quest/m4/moq-relay-integration.md) - first Rust SDK consumer

## Hosts

- linux - `snek` builds and proves the generated Rust and WASM artifacts on Linux
