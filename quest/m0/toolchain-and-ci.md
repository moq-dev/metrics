# [S] Bootstrap snek/Rattle toolchain, Nix dev shell, and CI queue

## Goal

`moq-dev/metrics` has a working `flake.nix`, `justfile`, `quest.toml`, `.github/workflows/queue.yml`, and root `snek.toml` pinning `kixel-ai/rattle2` (`snek`) so `just ci` proves a minimal `.rt` smoke crate on x86-64/ARM64 Linux, generates and tests Rust (`mir2rs`) and WASM (`snek js` / `mir2llvm -> wasm32`) outputs, and runs format/lint checks cleanly on every platform.

Non-goals: implementing metrics codecs or storage (owned by sibling `m0` quests), or changing organization-wide GitHub repository rulesets in this repo (handled separately by the organization's repo-settings automation).

## Plan

- Pin `kixel-ai/rattle2` (`snek`) and `kixel-ai/quest` inputs in `flake.nix` matching `rattle2`'s toolchain conventions (`nix develop --command just ci`).
- Create the `rattle/` directory layout and a minimal smoke crate (`rattle/metrics_smoke/`) with `#![never_panics]` and a `<!-- proven -->` catalog table so the proof pipeline, `mir2rs` Rust output, and `mir2llvm -> wasm32` JS/WASM smoke test run end-to-end from commit one.
- Configure `quest.toml` with fast-phase format/lint checks (`rustfmt`, `nixfmt`, `taplo`, `shfmt`, `actionlint`, `zizmor`) and cached gate tests (`just check`, `just prove`, `just test`, `just ci`), and update `AGENTS.md` / `CONTRIBUTING.md` once the commands are live.
- Add `.github/workflows/queue.yml` following the shared `moq-dev` runner policy (no CI on PR branches; merge queue runs `just ci --fail-fast` on Linux runners).
- Verify `just ci` on Linux (x86-64 or ARM64) and generated-MIR/Rust tests on macOS.
