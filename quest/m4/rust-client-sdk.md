# [M] Rattle-first emitter and query client SDK (published to Rust via snek rs materialize)

## Goal

Build the proven native-Rattle client SDK crate (`rattle/metrics_client/`: emitter registry, bounded per-destination `kixel-net` `PUBLISH` batching, and typed `Service::Moq` stitched historical+live query subscriber built over `metrics_core`, `metrics_wire`, `metrics_sketch`, `metrics_query`, `metrics_serve`, and `metrics_push`), and publish the generated-only `moq-metrics-client` Rust crate for external Rust consumers via `snek rs materialize` / `snek rs verify-package` without introducing permanent hand-written Rust source in `moq-dev/metrics`.

Non-goals: browser/TypeScript WASM bindings (`/quest/m4/wasm-sdk-browser-push.md`), `moq-relay` semantic conventions and `moq-stats` replacement adapter (`/quest/m4/moq-relay-integration.md`), or hand-written Rust business logic in `rs/`.

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Build client emitter/subscriber logic in native Rattle (`rattle/metrics_client/`) and publish Rust crates strictly via `snek rs materialize`:** Keeps `moq-dev/metrics` at zero permanent hand-written Rust while still shipping a zero-divergence `moq-metrics-client` crate for Rust callers via `snek`/`mir2rs` (rejected: maintaining hand-written Rust emitter/subscriber shells in `rs/moq-metrics-client/`).

- **Native Rattle emitter & query client (`rattle/metrics_client/`):**
  - Implement the ergonomic typed registry API (`counter()`, `gauge()`, `histogram()`, `event()`, scoped handles with per-destination push routing and local cardinality ceilings) supporting both unacked `Service::MoqPush` tick batching (`<scope>` Broadcast Paths, independent per-`(scope, track)` `batch_id` sequences across canonical `counters`, `counters-shared`, `events`, and `gauges` tracks with `Cumulative { start_ms }` counters/histograms, and `Offer::with_listener` HA dual-push) and `Service::Moq` pull-source publication (bounded retention ring of `MW01` Delta batches with `Compression::Deflate` and `FetchHandler`, consumed by `/quest/m4/moq-relay-integration.md`).
  - Implement the typed `Service::Moq` query subscriber state machine over `metrics_query` and `metrics_serve` targeting Broadcast `.metrics/<scope>` Tracks `q/<b64url>` / `view/<name>` / `catalog` with deterministic epoch-aligned multi-frame keyframe+delta Groups, `origin.follow()`, split `SUBSCRIBE` + `FETCH`, and gap-honest `DataQuality` propagation.
- **Generated-only Rust crate publishing & narrow `mir2rs` gate (`snek rs materialize`):**
  - Export the complete client surface in `rattle/metrics_client/snek.toml` `[rs]` and wire `snek rs materialize` + `snek rs verify-package` (compiling and validating the generated tarball inside `.tmp/` via a dedicated `devShells.rs-publish` shell once `m5/native-rattle-tests-server-and-retire-rust.md` drops `rustc` from `devShells.default`, or via the current shell if this quest lands first) so external Rust consumers can depend on `moq-metrics-client` without keeping hand-written `.rs` files checked into this repository.
  - Add a narrow Linux `mir2rs` verification gate running inside `devShells.rs-publish` scoped strictly to the dependency closure of crates published as Rust (derived mechanically in `tests/crates.mjs`), running `snek rs verify-package` and replaying recorded answers/fixtures using generated Rust drivers only (if `snek rs verify-package` cannot replay `cases.txt`/`parity.bin`, file that upstream on `kixel-ai/snek`), so published Rust packages stay continuously tested after `m5` retires `rustc` from daily crate gates.
- **wasm32 `+simd128` guard:** emit snek's std-only `build.rs` probe (`mir2rs_wasm_simd128_lshr_ok`, [kixel-ai/snek#910](https://github.com/kixel-ai/snek/pull/910)) strictly inside the generated `snek rs materialize` package (never checked into git, preserving `m5`'s zero-`.rs` guard), so an affected `rustc` refuses `+simd128` instead of miscompiling narrow right shifts. Check both a compiler that fails the probe and one that passes.
- **Verification:**
  - Verify bit-for-bit parity between native Rattle, `snek rs verify-package` Rust execution (run through the publish/verify gate), and the WASM SDK using the same recorded wire frames, exponential histogram quantiles, canonical query track names, and `metrics_serve` timed groups. Check the `metrics_live` column offsets, little-endian values and UTF-8 table through the generated decoder.
  - End-to-end test emitter push and live+historical query subscriptions against `moq-metrics`.

Decided 2026-12-28 (afk, `/quest-afk` anti-misuse contract; updated 2027-01-02 for unacked `Service::MoqPush`):
- ✅ Expose typed bounded instruments and per-destination emitter configuration (replacing the retired per-destination ACK typestate), propagate scoped `DataQuality` through query streams, and enforce local cardinality ceilings before enqueueing.

## Required

- [Mount Service::Moq query tracks on moq-metrics and relay fan-out soak](/quest/m3/moq-query-tracks.md) - supplies the live `Service::Moq` timed query track server endpoint tested end to end
- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - supplies the native `PUBLISH` wire contract and collector target for the Rust emitter SDK

## Related

- [Standard MoQ relay metric conventions and moq-stats replacement adapter](/quest/m4/moq-relay-integration.md) - first Rust SDK consumer

## Hosts

- linux - `snek` builds and proves the generated Rust artifacts on Linux
