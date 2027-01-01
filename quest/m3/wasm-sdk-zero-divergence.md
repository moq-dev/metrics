# [S] Close js/metrics validation divergence, path traversal, and generated-binding drift

## Goal

Restore the "zero divergence / no core logic outside Rattle" invariant in `rattle/metrics_sdk` and `js/metrics/`: replace divergent TypeScript scope/metric/preset validation (which allows `client.preset("acme", "../q/...")` path traversal) with proven `metrics_sdk` WASM exports, consume the generated `index.d.ts` `Api` directly instead of hand-written `any` shims (while preserving bundler-safe literal asset URLs), expand `metrics_sdk`'s encoder beyond `CumulativeCounterInt`/`GaugeFloat`, and add `mir/cases.txt` coverage.

Non-goals: adding browser MoQ push transport (tracked in [Wire @moq/metrics browser and JS push transport over @moq/net Service::MoqPush](/quest/m4/wasm-sdk-browser-push.md), waiting on `moq-dev/moq#14679` / `@moq/net` push support), or rewriting the Rust client SDK ([Zero-divergence Rust emitter and query SDK (moq-metrics-client)](/quest/m4/rust-client-sdk.md)).

## Plan

- **Eliminate divergent JS validation and close preset path traversal (`rattle/metrics_sdk/src/api.rt`, `js/metrics/src/client.ts`):**
  - Export proven `validate_scope`, `validate_metric_name`, and `preset_track(scope, name)` (delegating directly to `metrics_core::Scope` and `metrics_serve::tracks::is_name`) from `rattle/metrics_sdk/src/api.rt`.
  - Delete hand-written `validateScope` and `validateMetricName` in `js/metrics/src/client.ts:302-310` (which mischeck UTF-16 vs UTF-8 byte lengths, break escaped `\/`, miss C1/`.overflow`/`*`/`>32` segments, and allow `/` and `..` in `presetPath` at `client.ts:224-228`).
- **Use generated WASM types and keep bundler-safe literal asset URLs (`js/metrics/src/wasm.ts`):**
  - Delete the 40-line `any`/`unknown`-typed `RawApi` interface (`wasm.ts:11-50`) and import `Api` directly from `../generated/index.d.ts`.
  - Keep `loadGeneratedMetricsWasm()`'s static literal `new URL("../generated/index.wasm", import.meta.url)` and `new URL("../generated/index.json", import.meta.url)` (`wasm.ts:304-305`) so bundlers like Vite/webpack emit the WASM/JSON assets (the generated `index.mjs:14-27` `load()` currently passes a variable to `new URL(name, import.meta.url)`). File an upstream `kixel-ai/snek` issue requesting literal asset URLs in `snek js` so `load()` can be reused directly later, and add a bundler-resolution regression check.
  - Keep binary frame decoding and resync sequence tracking minimal and verified against `metrics_live` / `metrics_serve` golden fixtures (moving any complex frame/resync state logic into `metrics_sdk` where cleanly expressible without widening the WASM ABI).
- **Complete `metrics_sdk` encoder & test hygiene (`rattle/metrics_sdk/`):**
  - Expand `encode_batch` (`rattle/metrics_sdk/src/api.rt:234-269`) beyond `CumulativeCounterInt` and `GaugeFloat` to support `Delta` counters, `GaugeInt`, `ExponentialHistogram`, structured `Event`s, `EndOfSeries`, and per-sample labels.
  - Add `mir/cases.txt` coverage (`interpreted = [...]` in `rattle/metrics_sdk/snek.toml:23`) exercising encoding, validation, preset tracks, and frame decoding under miri.
  - Refresh stale pre-v0.3.0 bundle-size and browser-runtime notes in `rattle/metrics_sdk/README.md:37-48`.
- **Verification:**
  - Add negative tests in `js/metrics/test/metrics.mjs` and `tests/metrics_sdk.{rs,mjs}` proving `client.preset("acme", "../q/foo")`, C1 controls, `.overflow`, `*`, `>32` segments, and escaped `\/` match `metrics_core::Scope` and `metrics_serve::tracks::is_name` identically.
  - Regenerate `rattle/metrics_sdk/mir/` and `js/metrics/generated/`, upload MIR, and pass `nix develop --command just ci`.

## Related

- [Gate x86-64 test-server in merge queue and close crates.mjs/quest.toml guard gaps](/quest/m3/ci-x86-server-gate-and-guard-fixes.md) - ensures `test-crate metrics_sdk` diff-checks `js/metrics/generated/` instead of mutating it in-place
- [Wire @moq/metrics browser and JS push transport over @moq/net Service::MoqPush](/quest/m4/wasm-sdk-browser-push.md) - wires browser push transport on top of this zero-divergence SDK

## Hosts

- linux - Rattle proving, MIR regeneration, and `snek js` WASM regeneration require Linux
