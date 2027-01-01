# [S] Bump snek pin to v0.3.0

## Goal

Bump `flake.lock`'s `rattle2` (`kixel-ai/snek`) pin to `snek-v0.3.0` (`d365086ff`), resolve `metrics_sdk::api::SdkError`'s `#[non_exhaustive]` web-target refusal under `snek#799`, regenerate and publish `rpkg` v3 MIR (`rattle/*/mir/`) and committed `@moq/metrics` WASM bindings (`js/metrics/generated/`), and verify full Rust, wasm32, and upload checks across all crates.

Non-goals: tracking `kixel-ai/snek` `main` past `snek-v0.3.0`, or committing redundant upstream `snek` stale-MIR/schema parser fixtures in this repo.

## Plan

Decided 2026-12-31 (orchestrator, `/quest-import`):
- ✅ **Pin exact `snek-v0.3.0` (`d365086ff6a24bdb2ec04ad92686643d0d7663aa`):** Keeps `moq-dev/metrics` synchronized with sibling public `moq-dev` repositories (`moq-dev/moq`, `moq-dev/kodecs`) on one toolchain revision without pulling post-release breaking changes (`snek#825`, `snek#849`) from `snek` `main` (alternatives: tracking `snek` `main`; deferring the cutover).
- ✅ **Remove `#[non_exhaustive]` from `rattle/metrics_sdk/src/api.rt:16` (`SdkError`):** Satisfies `snek#799`'s fail-closed web-target check; `metrics_sdk` is the internal browser WASM facade wrapped by `MetricsSdkError { code: string }` in `js/metrics/src/wasm.ts`, not the public Rust SDK ([Zero-divergence Rust emitter and query SDK (moq-metrics-client)](/quest/m4/rust-client-sdk.md)) (alternatives: converting `SdkError` to an opaque handle with an accessor).
- ✅ **Run a one-time negative freshness check instead of committing duplicate upstream parser fixtures:** Verify `snek prove --check` fails closed on stale v2 MIR right after updating `flake.lock` and before `--write`, rather than duplicating upstream `snek` stale-MIR/schema fixtures in `moq-dev/metrics` (alternatives: committing repo-local stale-MIR/missing-ledger test fixtures).

- **1. Bump `flake.lock` to exact `snek-v0.3.0`:**
  - Update the `rattle2` (`kixel-ai/snek`) pin in `flake.lock:69-83` (`flake.nix:12-15`) to `d365086ff6a24bdb2ec04ad92686643d0d7663aa` (`snek-v0.3.0`).
  - Verified repo inventory on `main`: `snek.toml:1-3` already uses `mir-url` and inherits `[rattle]` from `flake.lock`; `.gitattributes:1-2` already sets `rattle/** -text`; `snek#702`, `#705`, `#706`, `#717`, and `#752` are already adopted; and there are no committed `.rpkg.zst`, CI release archive pins, `Cargo.toml`/`build.rs` consumers, or `[rs.stand-ins]` to migrate.

- **2. Resolve `SdkError` `#[non_exhaustive]` for web targets (`snek#799`):**
  - Remove `#[non_exhaustive]` from `SdkError` in `rattle/metrics_sdk/src/api.rt:16-30` (exported via `rattle/metrics_sdk/snek.toml:8-22`, wrapped by `MetricsSdkError` in `js/metrics/src/wasm.ts:24,53-71`, and exercised in `tests/metrics_sdk.mjs:11-15`), updating its doc comment to match.
  - Re-verify via grep that no other `#[non_exhaustive]` types exist under `rattle/`.

- **3. Regenerate JS/WASM bindings and verify `snek#787` typed arrays:**
  - Re-emit committed `js/metrics/generated/` via `snek js --size --out js/metrics/generated metrics_sdk` (matching `justfile:92-100`).
  - Verify `js/metrics/src/` (`tsc -p js/metrics/tsconfig.build.json`, `tsc -p js/metrics/tsconfig.contract.json`, `node js/metrics/test/metrics.mjs`) and check `tests/*.mjs` for `snek#787` typed-array compatibility (notably `Slice_u64.split` and `Vec_*` call sites in `tests/metrics_block.mjs:92,103,289,304-305` and `tests/metrics_compact.mjs:96`).

- **4. Regenerate and publish `rpkg` v3 MIR in one pass:**
  - Before running `--write`, run `nix develop --command snek prove --check` once against the pre-bump v2 MIR and confirm it fails closed.
  - Run `nix develop --command quest gate snek prove --write` on Linux for every crate on `main` (including `metrics_server` and `metrics_server_core` if PR `#101` has already landed), committing all updated `rattle/*/mir/` files (`rpkg.sha256`, `sources.sha256`, and `cases.txt`).
  - Publish missing `rpkg` v3 packages to `https://mir.moq.dev` via `nix develop --command snek upload` (using `SNEK_R2_*`), then verify `nix develop --command snek prove --check`, `nix develop --command snek upload --check`, and `nix develop --command just ci --all`.

- **5. Wire `flake.lock` into `quest.toml` proof, upload, and crate-suite path triggers:**
  - Add `"flake.lock"` to `[tests.published]`, `[tests.prove]`, and every `[tests.test-*]` crate suite's `paths` in `quest.toml:64-77` (matching `[tests.test-promql]` at `quest.toml:180-190`) so future `snek` pin bumps never silently skip proof, upload, or `mir2rs`/`snek js` codegen tests in diff-scoped `just ci`.
  - Optionally measure native `macos/aarch64` proving under `snek#835`; keep `[tests.prove]` Linux-only unless measured fast and reliable.

## Related

- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - adds `metrics_server` and `metrics_server_core`; prove and upload them in the same pass if already merged
- [Zero-divergence Rust emitter and query SDK (moq-metrics-client)](/quest/m4/rust-client-sdk.md) - future public Rust client crate (no `Cargo.toml`/`build.rs` exists yet)

## Closes

- [Upgrade snek pin to snek-v0.3.0 (rpkg v3 + sources.sha256)](https://github.com/moq-dev/metrics/issues/106)

## Hosts

- linux - regenerating `rpkg` v3 MIR with `snek prove --write` requires Linux
