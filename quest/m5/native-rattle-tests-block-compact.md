# [M] Port metrics_block and metrics_compact test suites to native Rattle

## Goal

Port `tests/metrics_block.rs` (2,639 LOC) and `tests/metrics_compact.rs` (2,382 LOC) onto the shared native-Rattle test harness using pure-Rattle Zstandard (zero FFI), preserving all 28 block tests and 30 compaction tests, OOM `alloc::sweep` checks, hostile mutation loops, and `parity.bin` wasm32 cross-checks, and delete both `.rs` files.

Non-goals: porting `tests/metrics_store.rs` (tracked separately in [Port metrics_store tests and crash/HA simulator to native Rattle](/quest/m5/native-rattle-tests-store.md)) or modifying block/compaction formats.

## Plan

- **Port `tests/metrics_block.rs` and `tests/metrics_compact.rs` to native Rattle:**
  - Migrate all 28 `metrics_block` tests (using pure-Rattle Zstandard from `m5/pure-rattle-zstd.md` with zero C/Rust FFI) and all 30 `metrics_compact` tests onto the native Rattle `alloc`/`fuzz`/`Parity` harness.
  - Delete `tests/metrics_block.rs` and `tests/metrics_compact.rs`.
  - Update `[tests.test-block]` and `[tests.test-compact]` path lists in `quest.toml`.
- **Verification:**
  - Pass `just test-crate metrics_block metrics_block --include-tests` and `just test-crate metrics_compact metrics_compact --include-tests` (including `tests/{metrics_block,metrics_compact}.mjs` wasm32 parity replay).
  - Pass `nix develop --command just ci`.

## Required

- [Build native Rattle test harness and port core, sketch, wire, query, and sdk suites](/quest/m5/native-rattle-test-harness.md) - provides the shared native-Rattle `alloc`/`fuzz`/`Parity` harness and `just test-crate` runner
- [Replace libzstd Rust and C FFI with pure-Rattle RFC 8878 Zstandard](/quest/m5/pure-rattle-zstd.md) - removes `rattle/metrics_block/ffi/zstd.rs` so `metrics_block` tests run pure native Rattle with zero FFI

## Related

- [Port metrics_store tests and crash/HA simulator to native Rattle](/quest/m5/native-rattle-tests-store.md) - sibling storage suite migration
- [Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md) - final zero-Rust retirement gate

## Hosts

- linux - runs native Rattle tests and wasm32 parity checks on Linux
- macos - verifies hosted `mir2llvm` execution on macOS ARM64
