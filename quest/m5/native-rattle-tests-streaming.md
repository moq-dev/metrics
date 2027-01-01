# [M] Port ring, metrics_live, and metrics_serve test suites to native Rattle

## Goal

Port the Tier-1 streaming and serving test suites (`tests/ring.rs` — 3,121 LOC, `tests/metrics_live.rs` — 2,753 LOC, and `tests/metrics_serve.rs` — 1,986 LOC) onto the shared native-Rattle test harness, preserving every contract assertion, OOM `alloc::sweep` / `refuse` check, hostile mutation fuzzer, fixture check (`tests/metrics_wire.hex`, `tests/fixtures/metrics_serve_timed_group.hex`), and `parity.bin` wasm32 cross-check, and delete those 3 `.rs` files.

Non-goals: modifying `rattle/metrics_ring`, `rattle/metrics_live`, or `rattle/metrics_serve` production behavior, or deleting `tests/common/{alloc,fuzz}.rs`.

## Plan

- **Port `tests/ring.rs`, `tests/metrics_live.rs`, and `tests/metrics_serve.rs` to native Rattle:**
  - Migrate all 74 `ring` tests, 47 `metrics_live` tests, and 23 `metrics_serve` tests onto the native Rattle `alloc`/`fuzz`/`Parity` harness from `m5/native-rattle-test-harness.md`, keeping all cross-crate differential checks (`metrics_otlp` in `ring`, `metrics_live` in `metrics_serve`) intact directly against proven Rattle crates (no `snek rs emit` dependency shims).
  - Delete `tests/ring.rs`, `tests/metrics_live.rs`, and `tests/metrics_serve.rs`.
  - Update `[tests.test-ring]`, `[tests.test-live]`, and `[tests.test-serve]` path lists in `quest.toml`.
- **Verification:**
  - Pass `just test-crate metrics_ring ring --include-tests`, `just test-crate metrics_live metrics_live --include-tests`, and `just test-crate metrics_serve metrics_serve --include-tests` (including `tests/{ring,metrics_live,metrics_serve}.mjs` wasm32 parity replay).
  - Pass `nix develop --command just ci`.

## Required

- [Build native Rattle test harness and port core, sketch, wire, query, and sdk suites](/quest/m5/native-rattle-test-harness.md) - provides the shared native-Rattle `alloc`/`fuzz`/`Parity` harness and `just test-crate` runner

## Related

- [Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md) - final zero-Rust retirement gate

## Hosts

- linux - runs native Rattle tests and wasm32 parity checks on Linux
- macos - verifies hosted `mir2llvm` execution on macOS ARM64
