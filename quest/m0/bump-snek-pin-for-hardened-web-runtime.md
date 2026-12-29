# [S] Bump snek pin for hardened web runtime and qualified TypeScript bindings

## Goal

Bump `flake.lock`'s `rattle2` (`kixel-ai/snek`) pin past merged [kixel-ai/snek#676](https://github.com/kixel-ai/snek/pull/676), migrate all `tests/*.mjs` wasm32 contract suites from removed unqualified `types.Slice`/`types.Vec` aliases to deterministic qualified `snek-ts` names, align [`quest/m4/wasm-sdk.md`](/quest/m4/wasm-sdk.md) with `Region.{write,readBytes,fill}` and `withView`/`copyOut`/`copyBytes`/`copyText`, and regenerate and publish matching MIR hashes for all crates on Linux.

Non-goals: adding native `snek-ffi` (`borrowBytes`) tests (no native JS consumers exist in this repository), checking generated wasm32 bindings into git (they remain generated under `.tmp/crates/<crate>/wasm32/`), duplicating `kixel-ai/snek#676`'s own `web.mjs` runtime tests (downstream `@moq/metrics` async retention and memory-growth tests stay in [`/quest/m4/wasm-sdk.md`](/quest/m4/wasm-sdk.md)), or adding grep-based CI guards.

## Plan

- **Pin bump & upstream API verification (`flake.lock`):**
  - Update `flake.lock`'s `rattle2` (`github:kixel-ai/snek`, currently pinned at `cba5d76afb4078080eaaef65d0093bc8792e5199` in `flake.lock:59-85`) to a `main` commit containing merged [kixel-ai/snek#676](https://github.com/kixel-ai/snek/pull/676) (`nix flake update rattle2` or pinning the exact merged revision).
  - Re-verify the final merged `kixel-ai/snek#676` web runtime and `snek-ts` naming rules before editing callers, in case conflict resolution or review changed any exported names prior to merge. Under `kixel-ai/snek#676`, `snek-ts/src/lib.rs` stops emitting short `types.Slice`/`types.Vec` aliases for single-use generic/tuple/slice types (`<`, `(`, `[`) and hardens `web.mjs` (`api.withView`, `region.{write,readBytes,fill}`, `api.copyText`, authenticated `snek.index` custom section, and removing untyped `call`/`make`/`copyIn` from `.d.ts`).
  - Today `js/metrics/` does not exist, zero `api.view`, `region.bytes`, or `borrowBytes` call sites exist in the repo, and no struct/enum base-name collisions exist across `rattle/*/snek.toml`. Audit the repo at execution time for any new web/wasm32 callers added before this quest runs.
- **Migrate `tests/*.mjs` wasm32 contract suites:**
  - Replace every removed unqualified `types.Slice` and `types.Vec` reference across `tests/*.mjs` (including expanded sites from PR `#38` or any newly added crate `.mjs` suites) with the deterministic qualified names emitted by `snek-ts`:
    - `tests/sketch.mjs:105` — `types.Slice.make(...)` (2×) → `types.Slice_metrics_sketch_exp_BucketRun.make(...)`
    - `tests/metrics_wire.mjs:70` — `types.Slice.make(...)` → `types.Slice_metrics_sketch_exp_BucketRun.make(...)`; `tests/metrics_wire.mjs:84` — `types.Vec.split(bytes)` → `types.Vec_u8.split(bytes)`
    - `tests/ring.mjs:56` — `types.Slice.make(...)` (2×) → `types.Slice_metrics_sketch_exp_BucketRun.make(...)`
    - `tests/metrics_query.mjs:25` — `types.Vec.split(vec)` → `types.Vec_u8.split(vec)` (expanded to 4 sites in PR `#38`: `encode`, `decodeEncode`, `canonical`, `authorizedEncode`)
    - `tests/metrics_alert.mjs:29,36` — `types.Slice.make(...)` (2×) → `types.Slice_metrics_alert_eval_EvaluatedSeries.make(...)`; `tests/metrics_alert.mjs:38` — `types.Vec.split(events.fields._0)` → `types.Vec_metrics_alert_eval_AlertEvent.split(...)`
  - `tests/smoke.mjs` and `tests/core.mjs` already avoid unqualified `Slice`/`Vec` aliases (`tests/core.mjs` uses qualified `Option_*` names, and `types.str`/`types.String` stay unqualified).
- **Update SDK quest wording (`quest/m4/wasm-sdk.md`):**
  - If [`quest/m4/wasm-sdk.md`](/quest/m4/wasm-sdk.md) still exists when this quest runs, update line 13 (which currently mentions `reserve(len)` and obsolete `view(handle)`) to describe `Region.{write,readBytes,fill}` and `withView`/`copyOut`/`copyBytes`/`copyText`.
- **MIR regeneration & verification:**
  - On x86-64 or ARM64 Linux, regenerate all committed `rattle/*/mir/` packages with `quest gate snek prove --write`, publish missing packages to `https://mir.moq.dev` with `quest gate snek upload` (documenting the maintainer upload step if the host lacks MIR store write credentials), and pass `nix develop --command just ci --all`.

## Waiting

- kixel-ai/snek: https://github.com/kixel-ai/snek/pull/676 merges to main (check with `gh pr view 676 --repo kixel-ai/snek --json state,mergedAt`)

## Closes

- [Track snek binding API migration for the hardened web runtime](https://github.com/moq-dev/metrics/issues/36)

## Related

- [Zero-divergence browser and JS WASM SDK (metrics_sdk and @moq/metrics)](/quest/m4/wasm-sdk.md) - updates its web binding API wording during execution and owns downstream async retention/memory-growth tests

## Hosts

- linux - Rattle proving and MIR hash regeneration require x86-64 or ARM64 Linux
