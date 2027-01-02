# [S] Fix @moq/metrics restart resync and tighten pre-1.0 JS/WASM SDK API contract

## Goal

Fix the server-restart keyframe resync bug, unhandled promise rejection, and pre-1.0 API/error inconsistencies uncovered in `js/metrics/` and `rattle/metrics_sdk/` while auditing `#122` and `#146`, before [Wire @moq/metrics browser and JS push transport over @moq/net Service::MoqPush](/quest/m4/wasm-sdk-browser-push.md) builds on this API.

Non-goals: implementing the `@moq/net` `Service::MoqPush` browser write transport (owned by [Wire @moq/metrics browser and JS push transport over @moq/net Service::MoqPush](/quest/m4/wasm-sdk-browser-push.md)), or offline CI/build tooling for `js/metrics` ([Harden tests/crates.mjs guards and make test-sdk offline and isolated](/quest/m3/ci-guard-hardening-and-offline-sdk.md)).

## Plan

Decided 2027-01-02 (`Orchestrator:`, `/quest-plan` advice from `claude-opus-5-6` on SDK scope and API alignment):
- ✅ **Fix the restart resync bug and tighten the pre-1.0 `@moq/metrics` API contract in a dedicated `[S]` quest ahead of browser push:** Moving `runId`/`batchId` off per-sample `TelemetrySample` onto `TelemetryBatch`, unifying validation errors into `MetricsSdkError`, and fixing `client.ts:198` (`!== previousSequence + 1n`) now avoids cementing awkward pre-1.0 signatures into `m4/wasm-sdk-browser-push.md` (rejected: leaving raw `RangeError` leaks and silently ignored per-sample `runId`/`batchId` until after browser push ships; combining JS SDK edits with CI guard edits).

- **1. Fix query stream resync & lifecycle bugs (`js/metrics/src/client.ts`):**
  - Fix keyframe resync detection (`client.ts:198`): flag `resynced = awaitingKeyframe || (previousSequence !== undefined && decoded.sequence !== previousSequence + 1n)` instead of `>`, so a server restart sending a fresh keyframe at `sequence === 0n` immediately after `previousSequence >= 0n` sets `resynced: true`. (Document that a restart landing on exact `previousSequence + 1n` requires a wire epoch to distinguish.)
  - Fix `QueryResult.subscribe().unsubscribe()` (`client.ts:105-110`): attach `.catch(() => {})` or handle rejected cleanup from `iterator.return?.()` so transport `close()` failures cannot trigger an unhandled promise rejection.
  - Propagate `options.signal?.reason ?? cancel?.reason` consistently on post-`readFrame()` aborts (`client.ts:175`, matching lines 172–173).
- **2. Tighten the pre-1.0 `@moq/metrics` API, error contract, & WASM bridge (`js/metrics/src/{types,client,wasm,index}.ts`):**
  - Move batch-level `runId`/`batchId` off individual `TelemetrySample` items (`types.ts:201-207`) onto `TelemetryBatch` (aligned with `m4/wasm-sdk-browser-push.md`, eliminating silent field ignoring in `client.encodeBatch()`), and add `.histogram()`, `.event()`, and `.end()` helpers to `Emitter` alongside `.counter()`/`.gauge()`.
  - Normalize all SDK validation/bounds errors into `MetricsSdkError`: catch `snek` runtime `RangeError`/`TypeError` at the `wasm.ts` boundary, replace `MetricsConnectionError` in `Emitter.encode` (`client.ts:280-282`) with `MetricsSdkError`, and remove the duplicate JS `Number.isFinite` pre-check in `floatBits()` (`wasm.ts:299-304`) so Rattle's `Finite::from_bits` / `NonNegativeFinite::from_bits` is actually exercised end to end.
  - Cache singleton `TextEncoder`/`TextDecoder` and a reusable 8-byte `DataView` in `wasm.ts` instead of allocating per call/float (`wasm.ts:32,81,301-310`).
  - Allow `loadGeneratedMetricsWasm()` (`wasm.ts:363-365`) to accept an optional custom WASM URL or `BufferSource` and re-export `instantiate` from `js/metrics/src/index.ts` so CDN and edge-worker callers do not need deep `@moq/metrics/generated/index.mjs` imports.
- **3. Tests & docs (`js/metrics/package.json`, `js/metrics/test/metrics.mjs`, `rattle/metrics_sdk/README.md`):**
  - Wire `tsconfig.contract.json` into `js/metrics/package.json`'s `npm test` script so local `npm test` matches `justfile:84`.
  - Add regression tests for immediate keyframe `sequence === 0n` restart resync, `unsubscribe()` throwing cleanup without unhandled rejection, `AbortSignal` custom `reason` post-`readFrame`, Rattle-side non-finite rejection + `MetricsSdkError` normalization on out-of-range ints/empty batches, and `Emitter.{histogram,event,end}`.
  - Re-measure `rattle/metrics_sdk/README.md:53-62` latency/size numbers on the current `#146` `snek` runtime (and track upstream `kixel-ai/snek` gating `import("node:fs/promises")` on Node runtime detection rather than `at.protocol === "file:"` alone so Electron/Tauri/browser `file://` pages don't break).
  - Pass `nix develop --command just ci` (including `test-sdk` and webpack zero-warning bundle execution).

## Related

- [Wire @moq/metrics browser and JS push transport over @moq/net Service::MoqPush](/quest/m4/wasm-sdk-browser-push.md) - builds browser push and emitter state machine on this cleaned-up API
- [Harden tests/crates.mjs guards and make test-sdk offline and isolated](/quest/m3/ci-guard-hardening-and-offline-sdk.md) - makes `test-sdk` deterministic and offline in CI

## Hosts

- linux - runs `test-sdk`, Chromium/Node bundle checks, and `just ci`
