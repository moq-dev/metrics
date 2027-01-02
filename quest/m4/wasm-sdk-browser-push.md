# [S] Wire @moq/metrics browser and JS push transport over @moq/net Service::MoqPush

## Goal

Complete the browser/JS telemetry write path in `@moq/metrics` (`js/metrics/`): implement a `PublishTransport` backed by `@moq/net`'s `Service::MoqPush` (`PUBLISH` + `PUBLISH_UPDATE` backpressure) paired with a zero-divergence per-destination `RunId`/`batch_id` emitter state machine (backed by `rattle/metrics_sdk` WASM) so browser and Node clients can push live metrics and structured `Event`s over MoQ with zero double-counting or silent drops.

Non-goals: changing `metrics_sdk`'s validation and wire encoder, which already cover every sample kind and event, or implementing `@moq/net`'s wire protocol itself (tracked upstream in `moq-dev/moq#14679`).

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Track browser MoQ push explicitly in `m4`:** `m3/wasm-sdk-zero-divergence.md` declared browser push a non-goal while waiting on `moq-dev/moq#14679`, leaving `@moq/metrics`'s write transport untracked. Adding a dedicated `Waiting` quest in `m4` ensures browser/JS emitters close the loop once `@moq/net` gains `Service::MoqPush`.

- **Zero-divergence emitter state & `@moq/net` `PUBLISH` transport (`rattle/metrics_sdk/`, `js/metrics/src/`):**
  - Export the bounded per-destination `Ready -> InFlight(BatchId) -> Ambiguous(BatchId)` `RunId`/monotonic `batch_id` emitter state transitions from `rattle/metrics_sdk` (or mirror `rattle/metrics_push`'s proven sans-IO state machine via WASM) so browser `Delta` counters cannot overlap `current - last_acked` diffs or reuse `run_id` across reloads.
  - Implement a concrete `MoqPushTransport` in `js/metrics/src/` targeting `@moq/net`'s `Service::MoqPush` session API, honoring `PUBLISH_UPDATE` freshness/backpressure resets (`OLD`/`TOO_FAR_BEHIND` folding Delta counts forward cleanly) and ambiguous-disconnect retries under the same `(emitter_id, run_id, batch_id)`.
  - Enforce bounded local queue/batch memory limits and clean `AbortSignal` / graceful track-end shutdown.
- **Verification:**
  - Interop-test `@moq/metrics` `Emitter` end to end in Node and headless Chromium against `moq-metrics` + `moq-relay` over `Service::MoqPush`: counters (`Delta` and `Cumulative`), gauges, `ExponentialHistogram`s, structured `Event`s, slow collector ACKs, `PUBLISH_UPDATE` shedding with zero lost counts, and reconnect retry deduplication.
  - Regenerate `rattle/metrics_sdk/mir/` and `js/metrics/generated/` if WASM exports change; pass `nix develop --command just ci`.

## Waiting

- moq-dev/moq: `@moq/net` browser/JS `Service::MoqPush` (`PUBLISH` + `PUBLISH_UPDATE`) client transport alongside [moq-dev/moq#14679](https://github.com/moq-dev/moq/issues/14679)

## Required

- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - provides the collector-side `Service::MoqPush` listener tested end to end
- [Fix @moq/metrics restart resync and tighten pre-1.0 JS/WASM SDK API contract](/quest/m3/sdk-resync-and-api-contract.md) - settles the `TelemetryBatch` `runId`/`batchId` and `MetricsSdkError` API contract before browser push builds on it

## Hosts

- linux - Rattle proving, WASM regeneration, and end-to-end `moq-metrics` interop tests run on Linux
