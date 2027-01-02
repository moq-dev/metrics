# [S] Harden tests/crates.mjs guards and make test-sdk offline and isolated

## Goal

Close the remaining mechanical guard gaps in `tests/crates.mjs` uncovered while auditing `#125` and remove live npm registry network calls and in-place worktree mutations from `just test-crate metrics_sdk`:
- Fix `functionsOf()` manual trait-impl vs `#[derive(Drop)]` naming (`tests/crates.mjs:324`).
- Audit `[foreign].axioms` existence/counts and reject dangerous syscalls (`execve`, `ptrace`, `fork`, `mount`, etc.) in `osProblems()`.
- Make `test-sdk` (`justfile:70-85`) fully offline and isolated inside `.tmp/` with zero `npm ci` registry fetches or in-place `js/metrics/{node_modules,dist}` mutations.

Non-goals: adding `HeapLimit` fuzzing to `metrics_server_core` and store flush/coverage/log decoders (tracked separately in [moq-dev/metrics#137](https://github.com/moq-dev/metrics/issues/137)), or retiring `rustc` from dev shells ([Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md)).

## Plan

Decided 2027-01-02 (`Orchestrator:`, `/quest-plan` advice from `claude-opus-5-6` on CI guard hardening scope):
- ✅ **Keep CI guard hardening and offline `test-sdk` in its own `[S]` quest and keep `#137` separate:** Guard and Nix/justfile changes are disjoint from JS SDK code and from `#137`'s decoder fuzzing (which could trigger MIR changes if over-reservation is found). Also leave `flake.nix` out of crate-level `quest.toml` `paths` as `#125` intended — Quest's cache digest already hashes the dev shell and `AGENTS.md` uses `just ci --all` after shared infra edits (rejected: combining with SDK edits or `#137`; re-adding `flake.nix` to every crate task).

- **1. Fix `tests/crates.mjs` guard bugs & loopholes (`tests/crates.mjs`):**
  - Fix `functionsOf()` (`tests/crates.mjs:324`): name manual `impl Trait for Type` as `impl-Trait-for-Type` (matching Rattle's `Allows.antt` convention, e.g. `store::impl-Drop-for-Store`) and detect `#[derive(Drop)]` structs/enums as `Type::impl-Drop`, updating `OS_FACING.metrics_server.roots` accordingly.
  - Extend `ffiProblems()` (`tests/crates.mjs:277-289`) to verify that any `[foreign].axioms` file declared in `snek.toml` exists inside the crate, stays within a shrink-only per-crate axiom ceiling, and that no stray `.rs`/`.c` files live outside declared `ffi/`/`native_ffi/` directories.
  - Extend `osProblems()` (`tests/crates.mjs:336-398`) with a fail-closed forbidden-syscall denylist (`execve`, `execveat`, `fork`, `vfork`, `clone`, `ptrace`, `mount`, `umount2`, `setuid`, `setgid`, `chroot`, `pivot_root`) so dangerous syscalls cannot be added to `calls_named [...]` silently.
  - Add negative-control test cases for every new/fixed rule to `tests/crates.mjs --self-test`.
- **2. Make `test-sdk` offline and isolated (`justfile`, `flake.nix`, `quest.toml`):**
  - Remove `npm ci --ignore-scripts --prefix js/metrics` (`justfile:79`) from `just test-crate metrics_sdk` so CI never hits the public npm registry over the network or mutates tracked worktree paths (`js/metrics/{node_modules,dist}`) in-place across concurrent runs.
  - Build an offline Nix `fetchNpmDeps` / `buildNpmPackage` `node_modules` derivation from `js/metrics/package-lock.json` (providing pinned `typescript`, `webpack`, `webpack-cli`, `@moq/net`, and `@types/node` with zero network access) and symlink/run `tsc`, `webpack`, and bundle checks strictly inside `.tmp/crates/metrics_sdk/`, keeping `js/metrics/` completely read-only during tests.
- **3. Verification:**
  - Verify `tests/crates.mjs --self-test` rejects broken `impl-Drop-for-T`, missing/expanded `[foreign].axioms`, stray `.rs`/`.c` files, and forbidden `calls_named` syscalls.
  - Run `just test-crate metrics_sdk metrics_sdk` with network disabled (or verifying zero npm registry traffic and clean `git status` with zero writes under `js/metrics/`).
  - Pass `nix develop .#check --command just check` and `nix develop --command just ci`.

## Related

- [Fix @moq/metrics restart resync and tighten pre-1.0 JS/WASM SDK API contract](/quest/m3/sdk-resync-and-api-contract.md) - exercises `test-sdk`
- [Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md) - extends `tests/crates.mjs` with the final zero-`.rs` guard

## Hosts

- linux - verifies `tests/crates.mjs`, offline `test-sdk`, and `just ci`
