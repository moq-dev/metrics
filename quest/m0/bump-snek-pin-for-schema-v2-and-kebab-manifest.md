# [S] Bump snek pin for rpkg schema v2, host-independent MIR hashes, and kebab-case manifests

## Goal

Bump `flake.lock`'s `rattle2` (`kixel-ai/snek`) pin past merged [kixel-ai/snek#717](https://github.com/kixel-ai/snek/pull/717), [kixel-ai/snek#705](https://github.com/kixel-ai/snek/pull/705), and [kixel-ai/snek#702](https://github.com/kixel-ai/snek/pull/702) (also pulling in [kixel-ai/snek#668](https://github.com/kixel-ai/snek/pull/668)/[#715](https://github.com/kixel-ai/snek/pull/715) for [kixel-ai/snek#644](https://github.com/kixel-ai/snek/issues/644)) right now — decoupled from still-open [kixel-ai/snek#676](https://github.com/kixel-ai/snek/pull/676) — so every crate gets `.rpkg.zst` schema v2, host-independent `mir/sources.sha256` digests (cutting cross-host MIR churn), and kebab-case `snek.toml` manifest validation before `m1`–`m3` adds five more crates.

Non-goals: migrating `tests/*.mjs` or `wasm-sdk` to `kixel-ai/snek#676`'s hardened web runtime (`/quest/m0/bump-snek-pin-for-hardened-web-runtime.md`), duplicating upstream `kixel-ai/snek#702` manifest-parser negative fixtures or `kixel-ai/snek#705` v1-rejection fixtures, adding C FFI bindings ([moq-dev/metrics#67](https://github.com/moq-dev/metrics/issues/67) was verified N/A and closed because this repository has zero `[c]` sections or C callers), or changing any `.rt` crate APIs.

## Plan

Decided 2026-12-30 (maintainer, `/quest-plan`, superseding 2026-12-29 orchestrator batching in PR `#68`):
- ✅ **Decouple the schema-v2 / kebab-manifest / host-independent-MIR `snek` pin bump from still-open `kixel-ai/snek#676`:** `flake.lock` is 457 commits behind `kixel-ai/snek` `main`, missing `#717`'s `mir/sources.sha256` churn fix while accumulating breaking updates (`#64`–`#66`); bumping now avoids a larger MIR regeneration blast radius once `m1`–`m3` crates land, while keeping `#36` waiting cleanly on `kixel-ai/snek#676` and leaving `#67` closed as N/A (rejected: waiting indefinitely on `snek#676`; deferring `#64`–`#66` past the `m1`/`m2` vertical slice).

- **Pin bump & manifest kebab-case migration (`#66` / `kixel-ai/snek#702`, atomic with `flake.lock` bump):**
  - Update `flake.lock`'s `rattle2` (`github:kixel-ai/snek`, currently at `cba5d76afb4078080eaaef65d0093bc8792e5199`) to a `kixel-ai/snek` `main` commit past `#717`, `#705`, `#702`, and `#668`/`#715`. (If `kixel-ai/snek#676` has not merged, this stays independent; if `#676` merged before execution, either pin to the commit immediately before `#676` or coordinate with `/quest/m0/bump-snek-pin-for-hardened-web-runtime.md`.)
  - Rename `mir_url` → `mir-url` in root `snek.toml:3` (verified the only underscore TOML key across all 9 manifests on `main`: root `snek.toml` plus the 8 `rattle/*/snek.toml` manifests) and audit any crate `rattle/*/snek.toml` added before execution for `crates_dir`, `mir_url`, `avx2_roots`, or unknown keys rejected by `snek-manifest`'s `#[serde(deny_unknown_fields, rename_all = "kebab-case")]`.
  - Audit `justfile`, `quest.toml`, and `tests/*.mjs` for any minor CLI or wasm32 glue changes introduced since `cba5d76a`.
- **Refreshed `mir/sources.sha256` attestation (`#64` / `kixel-ai/snek#717`) & `rpkg` schema v2 regeneration (`#65` / `kixel-ai/snek#705`):**
  - On x86-64 or ARM64 Linux, run `nix develop --command quest gate snek prove --write` (not non-existent `just mir --upload`) to regenerate every crate's `.rpkg.zst` and `mir/rpkg.sha256` for schema v2 (`#705`) and refresh `rattle/*/mir/sources.sha256` to `[rattle].commit` + the host-independent stdlib-definition digest (`#717`, dropping `SNEK_INTERPRET_DIGEST` and `rattle/interpret/src/*` from non-interpreted crates such as `metrics_core` and `metrics_sketch`, while keeping `mir/cases.txt` byte-identical).
  - Audited existing crates are unaffected by `#705`'s `needs_64bit`/callback guards (`metrics_ring`'s `size_of` calls in `rattle/metrics_ring/src/{histogram,prefix,ring,slab,table}.rt` and `metrics_compact`'s private `Fn` helpers in `rattle/metrics_compact/src/{points,rollup}.rt`).
  - Publish all schema v2 MIR packages to `https://mir.moq.dev` via `quest gate snek upload` (required before `[tests.published]` / `snek upload --check` or macOS `snek fetch` can pass; document the maintainer upload step if the executing host lacks MIR store write credentials), and pass `nix develop --command just ci --all` across all crates (Rust and wasm32).
- **Update quest cross-repo notes (`quest/README.md`):**
  - Update [`quest/README.md`](/quest/README.md) to mark `kixel-ai/snek#644` resolved once the pin bump past `kixel-ai/snek#668`/`#715` lands (retaining `kixel-ai/quest#2886` if still open).

## Closes

- [Refresh committed mir/sources.sha256 on next snek pin bump (kixel-ai/snek#717)](https://github.com/moq-dev/metrics/issues/64)
- [Regenerate committed MIR for rpkg schema v2 on next snek pin bump (kixel-ai/snek#705)](https://github.com/moq-dev/metrics/issues/65)
- [Update snek.toml keys to kebab-case (crates-dir, mir-url, avx2-roots) for snek #702](https://github.com/moq-dev/metrics/issues/66)

## Related

- [Bump snek pin for hardened web runtime and qualified TypeScript bindings](/quest/m0/bump-snek-pin-for-hardened-web-runtime.md) - downstream follow-up waiting on `kixel-ai/snek#676`

## Hosts

- linux - Rattle proving and `.rpkg.zst` schema v2 MIR regeneration require x86-64 or ARM64 Linux
