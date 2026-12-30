# [S] Bump snek pin for hardened web runtime and qualified TypeScript bindings

## Goal

Bump `flake.lock`'s `rattle2` (`kixel-ai/snek`) pin past merged [kixel-ai/snek#676](https://github.com/kixel-ai/snek/pull/676), migrate all `tests/*.mjs` wasm32 contract suites from removed unqualified `types.Slice`/`types.Vec` aliases to deterministic qualified `snek-ts` names, align [`quest/m4/wasm-sdk.md`](/quest/m4/wasm-sdk.md) with `Region.{write,readBytes,fill}` and `withView`/`copyOut`/`copyBytes`/`copyText`, and regenerate and publish matching MIR hashes for all crates on Linux.

Non-goals: adding native `snek-ffi` (`borrowBytes`) tests (no native JS consumers exist in this repository), checking generated wasm32 bindings into git (they remain generated under `.tmp/crates/<crate>/wasm32/`), duplicating upstream `kixel-ai/snek#676` `web.mjs` runtime tests (downstream `@moq/metrics` async retention and memory-growth tests stay in [`/quest/m4/wasm-sdk.md`](/quest/m4/wasm-sdk.md)), or adding grep-based CI guards.

## Plan

Decided 2026-12-30 (maintainer, `/quest-plan`, superseding 2026-12-29 orchestrator batching in PR `#68`):
- ✅ **Split `#64` (`snek#717`), `#65` (`snek#705`), and `#66` (`snek#702`) out into required prerequisite `/quest/m0/bump-snek-pin-for-schema-v2-and-kebab-manifest.md`:** Those three breaking `snek` updates are already merged on `kixel-ai/snek` `main`, so landing them now cuts `mir/sources.sha256` churn and avoids accumulating drift across 5+ upcoming `m1`–`m3` crates while this quest waits strictly on `kixel-ai/snek#676` (`#36`) (rejected: bundling `#64`–`#66` behind still-open `snek#676`).

- **Pin bump & upstream API verification (`flake.lock`):**
  - Update `flake.lock`'s `rattle2` (`github:kixel-ai/snek`) to a `main` commit containing merged [kixel-ai/snek#676](https://github.com/kixel-ai/snek/pull/676) (`nix flake update rattle2` or pinning the exact merged revision). Because `/quest/m0/bump-snek-pin-for-schema-v2-and-kebab-manifest.md` is required first, `snek.toml` kebab-case keys, `.rpkg.zst` schema v2, and host-independent `mir/sources.sha256` are already in place when this quest runs.
  - Re-verify the final merged `kixel-ai/snek#676` web runtime and `snek-ts` naming rules before editing callers, in case conflict resolution or review changed any exported names prior to merge. Under `kixel-ai/snek#676`, `snek-ts/src/lib.rs` stops emitting short `types.Slice`/`types.Vec` aliases for single-use generic/tuple/slice types (`<`, `(`, `[`) and hardens `web.mjs` (`api.withView`, `region.{write,readBytes,fill}`, `api.copyText`, authenticated `snek.index` custom section, and removing untyped `call`/`make`/`copyIn` from `.d.ts`).
  - Today `js/metrics/` does not exist, zero `api.view`, `region.bytes`, or `borrowBytes` call sites exist in the repo, and no struct/enum base-name collisions exist across `rattle/*/snek.toml`. Audit the repo at execution time for any new web/wasm32 callers added before this quest runs.
- **Migrate `tests/*.mjs` wasm32 contract suites (`#36` / `kixel-ai/snek#676`):**
  - Replace every removed unqualified `types.Slice` and `types.Vec` reference across `tests/*.mjs` (and any newly added crate `.mjs` suites) with the deterministic qualified names emitted by `snek-ts`:
    - `tests/sketch.mjs:137` — `types.Slice.make(...)` (2×) → `types.Slice_metrics_sketch_exp_BucketRun.make(...)`
    - `tests/metrics_wire.mjs:76` — `types.Slice.make(...)` → `types.Slice_metrics_sketch_exp_BucketRun.make(...)`; `tests/metrics_wire.mjs:92` — `types.Vec.split(bytes)` → `types.Vec_u8.split(bytes)`
    - `tests/ring.mjs:64` — `types.Slice.make(...)` (2×) → `types.Slice_metrics_sketch_exp_BucketRun.make(...)`
    - `tests/metrics_query.mjs:36,41,45,50,128` — `types.Vec.split(...)` (5×: `encode`, `decodeEncode`, `canonical`, `authorizedEncode`, and parity `bytes`) → `types.Vec_u8.split(...)`
    - `tests/metrics_alert.mjs:67,74,131` — `types.Slice.make(...)` (3×) → `types.Slice_metrics_alert_eval_EvaluatedSeries.make(...)`; `tests/metrics_alert.mjs:76,149` — `types.Vec.split(...)` (2×) → `types.Vec_metrics_alert_eval_AlertEvent.split(...)`
  - `tests/core.mjs`, `tests/metrics_block.mjs`, and `tests/metrics_compact.mjs` already avoid unqualified `Slice`/`Vec` aliases (`tests/metrics_block.mjs` and `tests/metrics_compact.mjs` already use qualified `types.Vec_*`/`types.Slice_*`, and `tests/core.mjs` uses qualified `Option_*` names while `types.str`/`types.String` stay unqualified).
- **Update SDK quest wording (`quest/m4/wasm-sdk.md`):**
  - If [`quest/m4/wasm-sdk.md`](/quest/m4/wasm-sdk.md) still exists when this quest runs, update line 13 (which currently mentions `reserve(len)` and obsolete `view(handle)`) to describe `Region.{write,readBytes,fill}` and `withView`/`copyOut`/`copyBytes`/`copyText`.
- **MIR regeneration & verification:**
  - On x86-64 or ARM64 Linux, regenerate all committed `rattle/*/mir/` packages if the updated pin changes any digests (`quest gate snek prove --write`), publish any missing packages to `https://mir.moq.dev` with `quest gate snek upload` (documenting the maintainer upload step if the host lacks MIR store write credentials), and pass `nix develop --command just ci --all`.

## Waiting

- kixel-ai/snek: https://github.com/kixel-ai/snek/pull/676 merges to main (check with `gh pr view 676 --repo kixel-ai/snek --json state,mergedAt`)

## Required

- [Bump snek pin for rpkg schema v2, host-independent MIR hashes, and kebab-case manifests](/quest/m0/bump-snek-pin-for-schema-v2-and-kebab-manifest.md) - lands the `#717`/`#705`/`#702` manifest and schema-v2 MIR cutover first so this quest only migrates `#676`'s hardened web runtime and qualified `snek-ts` names

## Closes

- [Track snek binding API migration for the hardened web runtime](https://github.com/moq-dev/metrics/issues/36)

## Related

- [Zero-divergence browser and JS WASM SDK (metrics_sdk and @moq/metrics)](/quest/m4/wasm-sdk.md) - updates its web binding API wording during execution and owns downstream async retention/memory-growth tests

## Hosts

- linux - Rattle proving and MIR hash regeneration require x86-64 or ARM64 Linux
