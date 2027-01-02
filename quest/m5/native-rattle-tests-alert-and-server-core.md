# [S] Port metrics_alert and metrics_server_core test suites to native Rattle

## Goal

Port `tests/metrics_alert.rs`, `tests/metrics_server_core.rs`, and `tests/metrics_server_core/admission.rs` onto the shared native-Rattle test harness, preserving all alerting, server-core, and admission-fairness model tests, OOM `alloc::sweep` / `refuse` checks, hostile mutation loops, and `parity.bin` wasm32 cross-checks, and delete those `.rs` files.

Non-goals: porting `tests/metrics_server.rs` (tracked in [Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md)) or changing alert/server-core semantics.

## Plan

- **Port `tests/metrics_alert.rs`, `tests/metrics_server_core.rs`, and `tests/metrics_server_core/admission.rs` to native Rattle:**
  - Migrate all `metrics_alert`, `metrics_server_core`, and `admission` tests (keeping `metrics_server_core`'s `metrics_wire` integration direct against proven Rattle crates) onto the native Rattle `alloc`/`fuzz`/`Parity` harness.
  - Delete `tests/metrics_alert.rs`, `tests/metrics_server_core.rs`, and `tests/metrics_server_core/admission.rs`.
  - Update `[tests.test-alert]` and `[tests.test-server-core]` path lists in `quest.toml`.
- **Verification:**
  - Pass `just test-crate metrics_alert metrics_alert --include-tests` and `just test-crate metrics_server_core metrics_server_core --include-tests` (including `tests/{metrics_alert,metrics_server_core}.mjs` wasm32 parity replay).
  - Pass `nix develop --command just ci`.

## Required

- [Build native Rattle test harness and port core, sketch, wire, query, and sdk suites](/quest/m5/native-rattle-test-harness.md) - provides the shared native-Rattle `alloc`/`fuzz`/`Parity` harness and `just test-crate` runner

## Related

- [Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md) - final zero-Rust retirement gate

## Hosts

- linux - runs native Rattle tests and wasm32 parity checks on Linux
- macos - verifies hosted `mir2llvm` execution on macOS ARM64
