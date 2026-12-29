# [S] Cache Nix devShells and split a lightweight check shell

## Goal

Publish `moq-dev/metrics`'s Nix devShells (including the custom `snek` + `mir2llvm-web` derivation) to `https://nix.kixel.quest` so fresh hosts, CI runners, and `rattle2` flake bumps substitute them instead of hitting `HTTP 404` and compiling `snek` + `mir2llvm` in release mode from source, and isolate fast lint/format tasks onto a lightweight shell that does not realize or key on `snek`/LLVM/`nodejs_24`.

Non-goals: modifying `kixel-ai/snek` directly (upstream wasm32 support is tracked in `kixel-ai/snek#568`) or changing `just test` crate recipes (`/quest/m0/parameterized-justfile-and-snek-issues.md`).

## Plan

- **Split lightweight check shells in `flake.nix`:**
  - Keep `devShells.default` as the full Rattle/Rust/LLVM/WASM development shell (`snek`, `mir2llvm-web`, `rattle2.devShells.${system}.llvm`, `binaryen`, `nodejs_24`, `rust-minimal`).
  - Leverage `quest.lib.mkFlake`'s built-in `devShells.lint` (already containing `nixfmt`, `shfmt`, `taplo`, `actionlint`, `zizmor`, and `git`) for `[tests.workflows]`, and define `devShells.check` extending `devShells.lint` with only `rustfmt` and `pkgs.just` — excluding `snek` (`1.56 GiB` closure), `clang-23`/`llvm-tools`, `binaryen`, and `nodejs_24`.
  - Set `dev_shell = "check"` on `[tests.format]` (and `dev_shell = "lint"` or `"check"` on `[tests.workflows]`) in `quest.toml` so `rattle2`/LLVM pin bumps never invalidate their task caches.
  - Update the queue entry point in `.github/workflows/queue-build.yml` (and local check docs) to enter `nix develop .#check --command just ci --fail-fast` so docs-only PRs never build or download the 3,115-path `devShells.default` shell (`quest test` still enters `devShells.default` automatically for any selected Rattle/test task).
- **Publish Nix devShells via `.github/workflows/nix-cache.yml`:**
  - Declare `cache = ["devShells.default", "devShells.check"]` (plus `devShells.lint` if referenced) under `[repo]` in `quest.toml`.
  - Add `.github/workflows/nix-cache.yml` (triggered on `push` to `main` touching `flake.nix`, `flake.lock`, `quest.toml`, `.github/workflows/nix-cache.yml`, plus a weekly `schedule` before the 30-day CI cache expiry and `workflow_dispatch`, with `cancel-in-progress: false`) calling Quest's pinned `kixel-ai/quest/.github/workflows/nix-cache-publish.yml@<sha>` with `permissions: { contents: read, id-token: write }`, `runners: '["ubuntu-24.04", "ubuntu-24.04-arm", "macos-15"]'` (covering all three `quest.toml` platforms), and `verify: true`.
  - Note in `flake.nix` to delete `snek.overrideAttrs` once `flake.lock` pins a `rattle2` revision containing `kixel-ai/snek#568`.
- **Verification:**
  - Run `quest check`, `quest test --tier gate --tag check` (`format` + `workflows`: `actionlint` and `zizmor --offline .github/workflows`), and `nix path-info --derivation .#devShells.<system>.check`.
  - Confirm `nix develop .#check --command just check` succeeds without realizing `devShells.default`.

## Related

- [Split per-crate parallel test tasks, isolate .tmp paths, and file upstream snek issues](/quest/m0/parameterized-justfile-and-snek-issues.md) - also modifies `quest.toml` task definitions
- [Diff-scope just ci and merge queue, add timeout and telemetry, and drop outer quest gate](/quest/m0/ci-queue-diff-scoping-and-gating.md) - pairs diff-scoped `just ci` with `.#check` so docs-only runs skip both heavy tasks and the full devShell
