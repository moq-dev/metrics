# [S] Cache Nix devShells and split a lightweight check shell

## Goal

Stop fresh hosts, CI runners, and `rattle2` flake bumps from compiling `snek` + `mir2llvm-web` in release mode from source (`HTTP 404` on `nix.kixel.quest`), and stop `rattle2`/LLVM toolchain bumps from invalidating fast lint/format task caches by splitting a lightweight `devShells.check` shell.

Non-goals: modifying `kixel-ai/snek` directly (upstream wasm32 support is tracked in `kixel-ai/snek#568`) or changing `just test` crate recipes (`/quest/m0/parameterized-justfile-and-snek-issues.md`).

## Plan

- **Split `devShells.check` in `flake.nix`:**
  - Keep `devShells.default` as the full Rattle/Rust/LLVM/WASM development shell (`snek`, `mir2llvm-web`, `rattle2.devShells.${system}.llvm`, `binaryen`, `nodejs_24`, `rust-minimal`).
  - Add a minimal `devShells.check` containing only the fast lint/format tools needed by `[tests.format]` and `[tests.workflows]` (`rustfmt`, `nixfmt`, `taplo`, `shfmt`, `actionlint`, `zizmor`) — excluding `snek` (`1.56 GiB` closure), `clang-23`/`llvm-tools`, `binaryen`, and `nodejs_24`.
  - Set `dev_shell = "check"` on `[tests.format]` and `[tests.workflows]` in `quest.toml` so docs-only PRs and `rattle2`/LLVM pin bumps do not build or invalidate those tasks against the 3,115-path full shell derivation.
- **Declare Nix cache outputs in `quest.toml`:**
  - Add `cache = ["devShells.default", "devShells.check"]` under `[repo]` in `quest.toml` so `quest cache push` publishes the overridden `snek` (`mir2llvm-web`) derivation and both devShells to `https://nix.kixel.quest` across supported platforms (`linux/aarch64`, `linux/x86_64`, `macos/aarch64`).
  - Document removing `snek.overrideAttrs` in `flake.nix` once `flake.lock` pins a `rattle2` revision containing `kixel-ai/snek#568`.
- **Verification:**
  - Run `quest check`, `nix flake check` / `nix path-info --derivation .#devShells.<system>.check`, and verify `quest test --tier gate --only format --only workflows` succeeds inside `devShells.check` without entering `devShells.default`.

## Related

- [Split per-crate parallel test/prove tasks, isolate .tmp paths, and file upstream snek issues](/quest/m0/parameterized-justfile-and-snek-issues.md) - also modifies `quest.toml` task definitions
- [Diff-scope just ci and merge queue, add timeout and telemetry, and drop outer quest gate](/quest/m0/ci-queue-diff-scoping-and-gating.md) - complements fast docs-only CI paths
