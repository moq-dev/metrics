# [S] Bump snek pin for hardened web runtime, kebab-case manifests, rpkg v2, and sources.sha256

## Goal

Bump `flake.lock`'s `rattle2` (`kixel-ai/snek`) pin past merged [kixel-ai/snek#676](https://github.com/kixel-ai/snek/pull/676), [kixel-ai/snek#702](https://github.com/kixel-ai/snek/pull/702), [kixel-ai/snek#705](https://github.com/kixel-ai/snek/pull/705), and [kixel-ai/snek#717](https://github.com/kixel-ai/snek/pull/717) (also pulling in [kixel-ai/snek#668](https://github.com/kixel-ai/snek/pull/668)/[#715](https://github.com/kixel-ai/snek/pull/715) for [kixel-ai/snek#644](https://github.com/kixel-ai/snek/issues/644)), migrate root `snek.toml` (`mir_url` → `mir-url`), `tests/*.mjs` wasm32 suites to deterministic qualified `snek-ts` names, and [`quest/m4/wasm-sdk.md`](/quest/m4/wasm-sdk.md) web-binding wording, and regenerate and publish schema v2 MIR and refreshed `sources.sha256` hashes for every crate on Linux.

Non-goals: adding native `snek-ffi` (`borrowBytes`) tests (no native JS consumers exist in this repository), checking generated wasm32 bindings into git (they remain generated under `.tmp/crates/<crate>/wasm32/`), duplicating upstream `kixel-ai/snek#676` `web.mjs` runtime tests (downstream `@moq/metrics` async retention and memory-growth tests stay in [`/quest/m4/wasm-sdk.md`](/quest/m4/wasm-sdk.md)), duplicating upstream `kixel-ai/snek#702` manifest-parser negative fixtures or `kixel-ai/snek#705` v1-rejection fixtures, or adding grep-based CI guards.

## Plan

Decided 2026-12-29 (orchestrator, `/quest-import`):
- ✅ **Batch `#64` (`snek#717`), `#65` (`snek#705`), and `#66` (`snek#702`) into this single `snek` pin-bump quest waiting on `kixel-ai/snek#676`:** Renaming `mir_url` → `mir-url` must land atomically with the `flake.lock` bump, and bundling all three merged `snek` migrations into this quest performs full-repo MIR regeneration and upload once without disrupting open PRs `#47`, `#48`, and `#53` (rejected: immediate ready `[S]` pin-bump quest causing double MIR churn and PR conflicts; standalone `mir-url` fix that breaks the current pin; separate pin-bump quests).

- **Pin bump & upstream API verification (`flake.lock`):**
  - Update `flake.lock`'s `rattle2` (`github:kixel-ai/snek`, currently pinned at `cba5d76afb4078080eaaef65d0093bc8792e5199` in `flake.lock:59-85`) to a `main` commit containing merged [kixel-ai/snek#676](https://github.com/kixel-ai/snek/pull/676), [#702](https://github.com/kixel-ai/snek/pull/702), [#705](https://github.com/kixel-ai/snek/pull/705), and [#717](https://github.com/kixel-ai/snek/pull/717) (plus [#668](https://github.com/kixel-ai/snek/pull/668)/[#715](https://github.com/kixel-ai/snek/pull/715)) via `nix flake update rattle2` or pinning the exact merged revision.
  - Re-verify the final merged `kixel-ai/snek#676` web runtime and `snek-ts` naming rules before editing callers, in case conflict resolution or review changed any exported names prior to merge. Under `kixel-ai/snek#676`, `snek-ts/src/lib.rs` stops emitting short `types.Slice`/`types.Vec` aliases for single-use generic/tuple/slice types (`<`, `(`, `[`) and hardens `web.mjs` (`api.withView`, `region.{write,readBytes,fill}`, `api.copyText`, authenticated `snek.index` custom section, and removing untyped `call`/`make`/`copyIn` from `.d.ts`).
  - Today `js/metrics/` does not exist, zero `api.view`, `region.bytes`, or `borrowBytes` call sites exist in the repo, and no struct/enum base-name collisions exist across `rattle/*/snek.toml`. Audit the repo at execution time for any new web/wasm32 callers added before this quest runs.
- **Manifest kebab-case migration (`#66` / `kixel-ai/snek#702`, atomic with `flake.lock` bump):**
  - Rename `mir_url` → `mir-url` in root `snek.toml:3` (verified the only underscore TOML key across all 9 manifests on `main`: root `snek.toml` plus the 8 `rattle/*/snek.toml` manifests).
  - Audit any crate `rattle/*/snek.toml` added before execution for `crates_dir`, `mir_url`, `avx2_roots`, or other underscore/unknown keys rejected by `snek-manifest`'s `#[serde(deny_unknown_fields, rename_all = "kebab-case")]`.
  - Do not duplicate upstream `kixel-ai/snek#702` manifest-parser negative fixtures.
- **Migrate `tests/*.mjs` wasm32 contract suites (`#36` / `kixel-ai/snek#676`):**
  - Replace every removed unqualified `types.Slice` and `types.Vec` reference across `tests/*.mjs` (and any newly added crate `.mjs` suites) with the deterministic qualified names emitted by `snek-ts`:
    - `tests/sketch.mjs:137` — `types.Slice.make(...)` (2×) → `types.Slice_metrics_sketch_exp_BucketRun.make(...)`
    - `tests/metrics_wire.mjs:76` — `types.Slice.make(...)` → `types.Slice_metrics_sketch_exp_BucketRun.make(...)`; `tests/metrics_wire.mjs:92` — `types.Vec.split(bytes)` → `types.Vec_u8.split(bytes)`
    - `tests/ring.mjs:64` — `types.Slice.make(...)` (2×) → `types.Slice_metrics_sketch_exp_BucketRun.make(...)`
    - `tests/metrics_query.mjs:36,41,45,50,128` — `types.Vec.split(...)` (5×: `encode`, `decodeEncode`, `canonical`, `authorizedEncode`, and parity `bytes`) → `types.Vec_u8.split(...)`
    - `tests/metrics_alert.mjs:67,74,131` — `types.Slice.make(...)` (3×) → `types.Slice_metrics_alert_eval_EvaluatedSeries.make(...)`; `tests/metrics_alert.mjs:76,149` — `types.Vec.split(...)` (2×) → `types.Vec_metrics_alert_eval_AlertEvent.split(...)`
  - `tests/core.mjs`, `tests/metrics_block.mjs`, and `tests/metrics_compact.mjs` already avoid unqualified `Slice`/`Vec` aliases (`tests/metrics_block.mjs` and `tests/metrics_compact.mjs` already use qualified `types.Vec_*`/`types.Slice_*`, and `tests/core.mjs` uses qualified `Option_*` names while `types.str`/`types.String` stay unqualified).
- **Refreshed `mir/sources.sha256` attestation (`#64` / `kixel-ai/snek#717`):**
  - Verify `quest gate snek prove --write` updates every crate's `rattle/*/mir/sources.sha256` to `[rattle].commit` + the host-independent stdlib-definition digest and drops `SNEK_INTERPRET_DIGEST` and `rattle/interpret/src/*` from crates without `interpreted`/`calls`/`shown` entries (`metrics_core`, `metrics_sketch`, and any future non-interpreted crate), while keeping `mir/cases.txt` unchanged.
  - Because `kixel-ai/snek#705` (schema v2) is bundled in the same bump, `.rpkg.zst` and `mir/rpkg.sha256` hashes *will* intentionally change; only `mir/cases.txt` remains byte-identical.
- **`rpkg` schema v2 regeneration & mandatory MIR upload (`#65` / `kixel-ai/snek#705`):**
  - On x86-64 or ARM64 Linux, regenerate every crate's `.rpkg.zst` and `mir/rpkg.sha256` via `quest gate snek prove --write` (not non-existent `just mir --upload`), publish all schema v2 packages to `https://mir.moq.dev` via `quest gate snek upload` (required before `[tests.published]` / `snek upload --check` or macOS `snek fetch` can pass; document the maintainer upload step if the executing host lacks MIR store write credentials), and pass `nix develop --command just ci --all`.
  - Audited existing crates are unaffected by `#705`'s `needs_64bit`/callback guards (`metrics_ring`'s `size_of` calls in `rattle/metrics_ring/src/{histogram,prefix,ring,slab,table}.rt` and `metrics_compact`'s private `Fn` helpers in `rattle/metrics_compact/src/{points,rollup}.rt`); do not duplicate upstream `kixel-ai/snek#705` v1-rejection fixtures.
- **Update quest docs at execution time (`quest/m4/wasm-sdk.md`, `quest/README.md`):**
  - If [`quest/m4/wasm-sdk.md`](/quest/m4/wasm-sdk.md) still exists when this quest runs, update line 13 (which currently mentions `reserve(len)` and obsolete `view(handle)`) to describe `Region.{write,readBytes,fill}` and `withView`/`copyOut`/`copyBytes`/`copyText`.
  - Update [`quest/README.md`](/quest/README.md) (currently line 83) to mark `kixel-ai/snek#644` resolved once the pin bump past `kixel-ai/snek#668`/`#715` lands (retaining `kixel-ai/quest#2886` if still open).

## Waiting

- kixel-ai/snek: https://github.com/kixel-ai/snek/pull/676 merges to main (check with `gh pr view 676 --repo kixel-ai/snek --json state,mergedAt`)

## Closes

- [Track snek binding API migration for the hardened web runtime](https://github.com/moq-dev/metrics/issues/36)
- [Refresh committed mir/sources.sha256 on next snek pin bump (kixel-ai/snek#717)](https://github.com/moq-dev/metrics/issues/64)
- [Regenerate committed MIR for rpkg schema v2 on next snek pin bump (kixel-ai/snek#705)](https://github.com/moq-dev/metrics/issues/65)
- [Update snek.toml keys to kebab-case (crates-dir, mir-url, avx2-roots) for snek #702](https://github.com/moq-dev/metrics/issues/66)

## Related

- [Zero-divergence browser and JS WASM SDK (metrics_sdk and @moq/metrics)](/quest/m4/wasm-sdk.md) - updates its web binding API wording during execution and owns downstream async retention/memory-growth tests

## Hosts

- linux - Rattle proving and MIR hash regeneration require x86-64 or ARM64 Linux
