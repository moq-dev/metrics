# [M] Zero-divergence browser and JS WASM SDK (metrics_sdk and @moq/metrics)

## Goal

Publish `@moq/metrics` (`js/metrics/` backed by a single proven `rattle/metrics_sdk/` WASM module via `snek js` / `mir2llvm -> wasm32`), enabling browser dashboards, Node, and Bun apps to subscribe to live+historical `Service::Moq` query tracks over `@moq/net` (WebTransport), decode compact flat columnar/delta frames in WASM with zero hand-written JS codec duplication, and encode client-side telemetry batches in WASM — unblocked independently of native Rattle `kixel-net` `PUBLISH` (`moq-dev/moq#14679`).

Non-goals: hand-maintained TypeScript reimplementations of codecs, histograms, or query canonicalizers, framework-specific chart components (keep `@moq/metrics` headless and UI-agnostic), the Rust client SDK (`/quest/m4/rust-client-sdk.md`), or browser `kixel-net` `PUBLISH` push transport (deferred to a follow-up once `/quest/m3/kixel-push-ingest.md` and `@kixel/net` browser push in `moq-dev/moq`'s `quest/0.23/kixel-net/js-kixel-push.md` land).

## Plan

- **Flat-buffer WASM facade (`rattle/metrics_sdk/`):**
  - Wrap `metrics_core`, `metrics_wire`, `metrics_sketch`, `metrics_query`, `metrics_live`'s frame decoder, and `metrics_serve`'s timed-group codec inside one thin `rattle/metrics_sdk` facade crate compiled into a single small `wasm32` module via native **`snek js`** (`mir2llvm`, with multi-crate `library.toml` joining and `--size` optimization). Keep `metrics_sdk` free of mutable statics and thread-locals so `mir2llvm`'s zero-dispose JS `api.arena(...)` stays enabled, and mark exported error enums `#[non_exhaustive]`.
  - Exchange **flat columnar binary frames** across the JS↔WASM boundary: `metrics_live` writes explicit 8-byte-aligned little-endian numeric columns + one UTF-8 string table + header offsets into a `Vec<u8>`, inbound wire bytes pass into a single decode call via a `snek js` `Region` (scoped `fill` to receive bytes in place, or checked `write` / `readBytes` copies), and decoded frames copy out **once** via **`copyBytes`** into an owned JS `ArrayBuffer` (8-byte aligned from offset 0 so `Float64Array`/`BigInt64Array` views never throw `RangeError` and remain valid across async-iterable ticks after subsequent WASM calls or memory growth, instead of using `withView`, whose view expires when its synchronous callback returns), so decoding a 1,000-row live tick takes **1 WASM call + 1 copy + 1 `TextDecoder.decode`** with zero per-field `Symbol.dispose()` boilerplate. Outside frames, `copyText` gives a string and `copyOut` gives a numeric list as a plain JS array, so neither replaces `copyBytes` for columns.
- **Headless TypeScript SDK (`js/metrics/` — `@moq/metrics`):**
  - Expose a clean TypeScript API accepting any `@moq/net` connection/origin: `client.query("metrics('scope','metric') | rate(10s) | sum by (region)")` returns an async iterable / reactive signal of stitched history + 1s live updates, plus client-side quantile/delta helpers and batch encoding.
- **Verification:**
  - Verify bit-for-bit parity between native Rattle, `mir2rs` Rust, and `wasm32` (Node, Bun, headless Chromium) across recorded `metrics_wire` v4 frames, `metrics_serve` timed groups, exponential histogram quantiles, and canonical metrics query v3 track names.
  - Retain typed-array views across asynchronous ticks and forced WASM memory growth. Verify column alignment and that older frames retain their original bytes.
  - Measure `.wasm` gzipped bundle size and per-frame decode latency in browser benchmarks.

Decided 2026-12-28 (afk, `/quest-afk` anti-misuse contract):
- ✅ Preserve scoped `DataQuality` in decoded frames and use typed bounded client APIs. Emitter handles carry per-destination typestate so invalid publish destinations fail before transport.

## Required

- [Sans-IO MoQ query track router and timed group framing (metrics_serve)](/quest/m3/moq-query-tracks-core.md) - supplies the canonical timed-group wire framing and track-name contract

## Related

- [Mount Service::Moq query tracks on moq-metrics and relay fan-out soak](/quest/m3/moq-query-tracks.md) - mounts `metrics_serve` on `moq-metrics` for live end-to-end browser subscriptions
- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - deferred browser `PUBLISH` telemetry push transport follows native `PUBLISH` ingest and `@kixel/net` browser push
- [Zero-divergence Rust emitter and query SDK (moq-metrics-client)](/quest/m4/rust-client-sdk.md) - Rust sibling SDK generated from the same Rattle cores

## Hosts

- linux - `snek` builds and proves the generated WASM artifacts on Linux
