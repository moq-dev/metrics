# [S] Split per-crate parallel test tasks, isolate .tmp paths, and file upstream snek issues

## Goal

Eliminate sequential copy-pasted crate tests, shared `.tmp/` path clobbering, and whole-repo test cache invalidation across `justfile`, `quest.toml`, and `tests/*.mjs` so `quest test` caches and runs affected crates in parallel, enforce that no crate or dependency can silently drop out of `quest.toml`, and file the remaining non-duplicate upstream `kixel-ai/snek` binding ergonomics issues.

Non-goals: changing any Rattle crate's wire format or API, modifying `kixel-ai/snek` directly, splitting `[tests.prove]` per crate (single-task `snek prove --check` already reuses unchanged steps in `~/.cache/snek/steps` and avoids multiplying `JOBS = 5` memory bursts tracked in `kixel-ai/snek#644`), or splitting Nix devShells (`/quest/m0/nix-devshell-caching-and-split.md`).

## Plan

- **Isolated per-crate output paths & parameterized `justfile`:**
  - Replace repeated 8-line per-crate `snek fetch` / `snek rs emit` / `rustc` / `snek js` / `mir2llvm-web` / `node` blocks in `justfile` with one shared helper recipe (`test-crate <crate> <test_base> [flags]`), plus a clean toggle for future native/server-only crates (`m2`–`m3`) that do not ship browser WASM bundles so they skip `snek js` and `mir2llvm-web`.
  - Isolate every crate's generated artifacts under `.tmp/crates/<crate>/{rs,js,wasm32,web/rattle}`: pass `--out .tmp/crates/<crate>/js` to `snek js`, pass `.tmp/crates/<crate>/wasm32` to `mir2llvm-web`, and create each crate's own `.tmp/crates/<crate>/web/rattle` symlinks (`$RATTLE2/rattle/{interpret,mirtext}` plus that crate's `deps`) so no crate depends on `metrics_smoke` running first or clobbers a sibling's `.tmp/js` or `.tmp/wasm32`.
  - Update `tests/{smoke,sketch,metrics_wire,ring,metrics_query}.mjs` to load from their crate's isolated `.tmp/crates/<crate>/{js,wasm32}/index.mjs` directory (or an env override) instead of hardcoded `../.tmp/{js,wasm32}/index.mjs`.
- **Per-crate `quest.toml` test tasks, coverage check, & `prove` path cleanup:**
  - Split monolithic `[tests.test]` in `quest.toml` into per-crate tasks (`[tests.test-smoke]`, `[tests.test-sketch]`, `[tests.test-wire]`, `[tests.test-ring]`, `[tests.test-query]`) with narrow `paths` covering only that crate, its transitive `deps` in `rattle/`, its test files, `snek.toml`, and `justfile` — so editing one crate or test skips unaffected crates, caches each crate independently, and lets `quest test` schedule affected crates in parallel through `quest gate`.
  - Add a fast-phase `quest.toml` check (tagged `check`, `paths = ["quest.toml", "rattle/*/snek.toml"]`) verifying that every crate with `rattle/*/snek.toml` has a corresponding `[tests.test-*]` task in `quest.toml` whose `paths` cover its own directory and all transitive `deps` from `rattle/*/snek.toml`, so newly added crates or dependencies can never be silently skipped.
  - Keep a single all-crate `[tests.prove]` task over `paths = ["snek.toml", "rattle/**"]` calling `snek prove --check` directly (dropping `justfile` from `[tests.prove].paths` so `justfile` edits never invalidate proofs, while guaranteeing new crates are always proved and avoiding parallel `JOBS = 5` memory spikes before `kixel-ai/snek#644` lands).
  - Keep `[tests.published]` (`snek upload --check`) in `phase = "main"` so contributors without MIR store credentials who edit `.rt` files still get full `prove` and `test` feedback instead of short-circuiting in the fast phase (diff-scoped `just ci` in `/quest/m0/ci-queue-diff-scoping-and-gating.md` already skips `published` on non-Rattle PRs).
- **Upstream `kixel-ai/snek` binding ergonomics issues (per `AGENTS.md`):**
  - Search `kixel-ai/snek` first (note `kixel-ai/snek#629` already tracks returning borrowed `&T` references and `kixel-ai/snek#644` tracks `snek prove` honoring `QUEST_WORKERS` / `--jobs`), then file concrete non-duplicate issues with `moq-dev/metrics` crate/PR citations, use-cases, and current workarounds for:
    1. Multi-crate shared Rust/WASM bindings so downstream crates (e.g. `metrics_ring`) do not re-export 14+ upstream `metrics_wire` methods in their own `snek.toml` and recompile transitive MIR per crate.
    2. Flat typed-array/buffer returns across `mir2rs` and `snek js` / `mir2llvm-web` (removing per-field getter and `Symbol.dispose()` boilerplate).
- **Verification:**
  - Confirm `just check` and parallel `quest test --tier gate --all` pass identically across Linux and macOS (Rust, WasmGC, and LLVM wasm32), verify each crate task runs standalone in a fresh `.tmp/` without running `metrics_smoke` first, and verify the `quest.toml` coverage check fails if a crate or transitive dep is omitted from `paths`.

## Related

- [Cache Nix devShells and split a lightweight check shell](/quest/m0/nix-devshell-caching-and-split.md) - also edits `quest.toml` to assign `dev_shell` and `[repo] cache`
- [Diff-scope just ci and merge queue, add timeout and telemetry, and drop outer quest gate](/quest/m0/ci-queue-diff-scoping-and-gating.md) - also touches `justfile`'s `ci` recipe
- [Zero-divergence Rust (mir2rs) and browser WASM (snek js) SDKs](/quest/m4/rust-and-wasm-sdks.md) - benefits directly from single-module WASM and flat-buffer ergonomics
