# [S] Port metrics_server tests to native Rattle and retire Rust toolchain and guards

## Goal

Port the final `.rs` test file (`tests/metrics_server.rs` — 287 LOC) to native Rattle using modeled `std::process::Command`, delete `tests/metrics_server.rs` and the retired `tests/common/{alloc,fuzz}.rs` harness files, remove `rustc` and `rustfmt` from `devShells.default`, `devShells.check`, `just test-crate`, and `[tests.format]` (keeping only a narrow opt-in `devShells.rs-publish` shell for `snek rs verify-package` when publishing generated crates such as `moq-metrics-client`), and add a mechanical fail-closed guard in `tests/crates.mjs` forbidding permanent hand-written `.rs` files in `moq-dev/metrics`.

Non-goals: removing `rattle/metrics_server/native_ffi/seam.c`'s OpenSSL TLS shim (C, not Rust) or breaking generated-only `snek rs materialize` / `snek rs verify-package` publishing for downstream Rust consumers.

## Plan

Decided 2027-01-02 (`Orchestrator:`, `/quest-plan` advice from `claude-opus-5-6` on preserving narrow `mir2rs` differential coverage):
- ✅ **Retain a narrow Linux `mir2rs` gate in `devShells.rs-publish` scoped to crates published as Rust, and keep non-LLVM checks mandatory:** Dropping `rustc` from `devShells.default`, `devShells.check`, and daily crate gates makes `parity.bin` compare `mir2llvm` native vs `mir2llvm` wasm32 (shared LLVM backend). Preserving `devShells.rs-publish` and any narrow `snek rs verify-package` gate added by `m4/rust-client-sdk.md` (covering only the dependency closure of crates published as Rust, derived mechanically in `tests/crates.mjs`), while keeping interpreter `cases.txt` answers, golden hex fixtures, and `promtool` mandatory, ensures we still test what we ship as Rust and retain independent non-LLVM oracles without keeping `rustc` in daily development (rejected: testing all 16 crates with `mir2rs` in daily gates; dropping `mir2rs` verification entirely).

- **Port `tests/metrics_server.rs` to native Rattle:**
  - Migrate all 4 process-lifecycle, `flock`, truncated-record, bit-flip corruption, and stray-file recovery tests in `tests/metrics_server.rs` to native Rattle using modeled `std::process::Command` (`openssl` cert generation, `moq-metrics` spawn/stdout readiness/`SIGTERM`/`SIGKILL`) and `std::fs`.
  - Any new `m3`/`m4` crates (`metrics_push`, `metrics_client`, `metrics_relay`, `metrics_agent`) should write `.rt` test suites directly if `m5/native-rattle-test-harness.md` lands first, or be ported before this retirement gate merges.
  - Delete `tests/metrics_server.rs`, `tests/common/alloc.rs`, and `tests/common/fuzz.rs`.
- **Retire `rustc`/`rustfmt` from default/check dev shells, `justfile`, and `quest.toml`:**
  - Remove legacy `rustc` / `snek rs emit` fallback branches from `justfile`'s `test-crate` recipe so every crate test runs purely via native Rattle + `snek js` wasm32, while keeping interpreter `mir/cases.txt` checks, golden fixtures, and `promtool` mandatory.
  - Drop `rust = { extensions = [ "rustfmt" ]; tools = false; }` and `pkgs.rust-bin.stable.latest.rustfmt` from `devShells.default` and `devShells.check` in `flake.nix`, and drop `*.rs` from `[tests.format]` in `quest.toml` (keeping `snek fmt` coverage where appropriate).
  - Keep the narrow opt-in `devShells.rs-publish` shell in `flake.nix` providing `rustc`/`cargo` solely for `snek rs materialize` + `snek rs verify-package` (and preserve the narrow Linux `mir2rs` gate for the dependency closure of crates published as Rust added by [Rattle-first emitter and query client SDK (published to Rust via snek rs materialize)](/quest/m4/rust-client-sdk.md)), without pulling Rust into day-to-day dev shells or crate gates.
  - Update `[tests.test-server]` paths in `quest.toml` and `CONTRIBUTING.md` (if needed, without touching `VISION.md` or `AGENTS.md`).
- **Enforce zero permanent Rust mechanically in `tests/crates.mjs`:**
  - Update `tests/crates.mjs` (`gateProblems` and `repositoryProblems`) to require native Rattle test suites for every crate and fail closed if any `.rs` file exists in the tracked repository (while `snek rs materialize` / `snek rs verify-package` continue to operate in `.tmp/` or release staging outside git).
  - Add negative-control cases to `tests/crates.mjs --self-test` proving a tracked `.rs` file fails `just check`.
- **Verification:**
  - Confirm `git ls-files '*.rs'` returns zero files in the repository.
  - Pass `nix develop .#check --command just check` (without `rustfmt`) and `nix develop --command just ci --all` on `linux/x86_64`, `linux/aarch64`, and `macos/aarch64`.

## Waiting

- kixel-ai/rattle: modeled external-child `std::process::Command` (`kixel-ai/rattle` PR #36) merged and pinned in `flake.lock`
- kixel-ai/snek: hosted `mir2llvm/src/hosted.c` support for `std::process::Command` ([kixel-ai/snek#597](https://github.com/kixel-ai/snek/issues/597)) and server/storage syscalls ([kixel-ai/snek#938](https://github.com/kixel-ai/snek/issues/938)) merged and pinned in `flake.lock`

## Required

- [Replace libzstd Rust and C FFI with pure-Rattle RFC 8878 Zstandard](/quest/m5/pure-rattle-zstd.md) - ensures `rattle/metrics_block/ffi/zstd.rs` is deleted
- [Rewrite metrics_block and metrics_live benchmarks in native Rattle](/quest/m5/native-rattle-benchmarks.md) - ensures `bench/*.rs` files are deleted
- [Build native Rattle test harness and port core, sketch, wire, query, and sdk suites](/quest/m5/native-rattle-test-harness.md) - retires the 5 foundational `.rs` suites
- [Port ring, metrics_live, and metrics_serve test suites to native Rattle](/quest/m5/native-rattle-tests-streaming.md) - retires streaming `.rs` suites
- [Port metrics_block and metrics_compact test suites to native Rattle](/quest/m5/native-rattle-tests-block-compact.md) - retires block/compact `.rs` suites
- [Port metrics_otlp, metrics_prom, and metrics_promql test suites to native Rattle](/quest/m5/native-rattle-tests-adapters.md) - retires adapter/PromQL `.rs` suites
- [Port metrics_alert and metrics_server_core test suites to native Rattle](/quest/m5/native-rattle-tests-alert-and-server-core.md) - retires alert/server_core `.rs` suites
- [Port metrics_store tests and crash/HA simulator to native Rattle](/quest/m5/native-rattle-tests-store.md) - retires store/simulator `.rs` suites
- [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m3/store-linux-logged-fs.md) - retires `rattle/metrics_store/native_ffi/*.rs`

## Hosts

- linux - verifies `metrics_server` native tests, zero-`.rs` guard, and `just ci --all`
- x86_64 - verifies `test-server` execution
- macos - verifies `just ci` passes without `rustc`/`rustfmt` on macOS ARM64
