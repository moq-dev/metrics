# [S] Close static guard bypasses in tests/crates.mjs and fix offline SDK fetch

## Goal

Close static-analysis and path-closure gaps in `tests/crates.mjs` and fix `just generate-sdk` for external crate sources (`snek_zstd`):

- Make `tests/crates.mjs`'s `BTreeMap`/`BTreeSet` OOM-safety guard crate-wide across `rattle/<crate>/src/**/*.rt` with balanced-parenthesis function-signature parsing, generic container unwrapping, and raw-string (`r"..."`, `r#"..."#`) noise stripping.
- Enforce `"justfile"`, `tests/<suite>/**` (including `tests/common/` detection in subdirectory test modules), and `"js/metrics/**"` (for `test-sdk`) in `quest.toml` path closure, and widen stray-FFI file detection under `rattle/` to `/\.(rs|c|h|cc|cpp|s|S)$/`.
- Update `justfile:108` (`generate-sdk`) to call `snek fetch --sources metrics_sdk` so external sources (`snek_zstd`) are pre-fetched cleanly offline.

Non-goals: canonicalizing `deps` order or tightening `quest.toml` CPU/memory reservations ([Canonicalize crate deps order and tighten quest.toml gate reservations](/quest/m3/ci-canonical-deps-and-gate-reservations.md)), or retiring Rust guards ([Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md)).

## Plan

- **1. Harden `tests/crates.mjs` `BTreeMap`/`BTreeSet` OOM guard (`tests/crates.mjs:214-277`):**
  - Teach `stripRtNoise` to strip Rust/Rattle raw strings (`r"..."`, `r#"..."#`, `br"..."`, `br#"..."#`) before regular strings so a raw string ending in `\"` cannot swallow subsequent code.
  - Collect `BTreeMap`/`BTreeSet` struct field names crate-wide across every `rattle/<crate>/src/**/*.rt` before checking calls and `for` loops, so a `pub(crate)` map field declared in `a.rt` cannot bypass the check when `.remove()` or `.iter()` is called in `b.rt`.
  - Parse balanced parentheses in `fn` signatures (instead of `[^)]*`, which stops early on any preceding tuple parameter like `p: (u64, u64)`) and unwrap generic containers (`Option<BTreeMap<...>>`, `Vec<BTreeMap<...>>`) when collecting `fields` and `locals`.
  - Add negative-control cases to `tests/crates.mjs --self-test` covering: cross-file struct field `.remove()`/`.iter()`, tuple-preceded `BTreeMap` fn param, generic `Option<BTreeMap<...>>` field, and raw string ending in `\"` preceding a forbidden `.remove()`.
- **2. Harden `gateProblems` and `ffiProblems` (`tests/crates.mjs:55, 142-158, 287`):**
  - Walk `tests/<suite>/**/*.rs` (and `.mjs`) in `repositoryFiles()` so subdirectory test modules (`tests/metrics_store/*.rs`, `tests/metrics_server_core/*.rs`) participate in `tests/common/` detection and `quest.toml` path-closure checks.
  - Require `"justfile"` in every `[tests.test-*].paths` task that runs `just test-crate ...`, and require `"js/metrics/**"` in `[tests.test-sdk].paths`.
  - Widen `ffiProblems` (`line 287`) from `/\.(rs|c)$/` to `/\.(rs|c|h|cc|cpp|s|S)$/` outside reviewed FFI directories.
  - Add negative-control cases to `tests/crates.mjs --self-test` for each new check and update any missing entries in `quest.toml`.
- **3. Fix `just generate-sdk` (`justfile:108`):**
  - Change `snek fetch metrics_sdk` to `snek fetch --sources metrics_sdk` (matching `quest.toml:220` and `CONTRIBUTING.md:27` after `#209` added `[external.snek_zstd]`).
- **4. Verification:**
  - Run `node tests/crates.mjs --self-test` and `nix develop .#check --command just check` (plus `nix develop --command just ci` if `quest.toml` or `justfile` edits trigger gate tasks).

## Related

- [Canonicalize crate deps order and tighten quest.toml gate reservations](/quest/m3/ci-canonical-deps-and-gate-reservations.md) - also extends `tests/crates.mjs` with the DFS `below` guard

## Hosts

- linux - verifies `tests/crates.mjs` self-tests and offline `snek fetch --sources`
