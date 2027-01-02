# [M] Port metrics_store tests and crash/HA simulator to native Rattle

## Goal

Port `tests/metrics_store.rs`, `tests/metrics_store/pair.rs` (the collapsed crash/HA dual-push simulator from `#120`), `tests/metrics_store/world.rs`, and `tests/metrics_store/range.rs` to native Rattle driving the single unified Rattle store driver and Linux persistence layer directly (zero `rustc` or `native_ffi`), preserving all fault-injection, `SIGKILL`, `flock` contention, ranged-read, OOM-refusal, and `parity.bin` wasm32 checks, and delete those 4 `.rs` files.

Non-goals: unifying `metrics_store`'s driver or retiring `rattle/metrics_store/native_ffi/` (already owned by [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m3/store-linux-logged-fs.md)), or retiring `tests/metrics_server.rs` and `rustc` ([Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md)).

## Plan

- **Port `World`, `range`, and `metrics_store` + crash/HA simulator to native Rattle:**
  - Port `tests/metrics_store/world.rs` (in-memory fault-injecting `World`, `Loss::{Nothing, Part, Answer}`, crash/outage/read-fault injection, and independent `metrics_block` verifier), `tests/metrics_store/range.rs`, `tests/metrics_store/pair.rs` (multi-seed deterministic crash/HA dual-push simulator), and `tests/metrics_store.rs` to native Rattle modules exercising the unified Rattle store driver from `m3/store-linux-logged-fs.md` and pure-Rattle Zstandard from `m5/pure-rattle-zstd.md`.
  - Port the subprocess `SIGKILL` and concurrent-writer `flock` tests using Rattle's modeled external-child `std::process::Command` (with hosted `mir2llvm` support from `kixel-ai/snek#597` and storage/locking syscalls from `kixel-ai/snek#938`) so the entire store suite runs natively on `linux/x86_64`, `linux/aarch64`, and `macos/aarch64` (with Linux-specific symlink/Landlock assertions gated cleanly by OS).
  - Preserve `METRICS_SIM_SEEDS` deep-sweep support at `-O3` via `kixel-ai/snek#936` so deep crash/HA sweeps stay fast without `rustc`.
  - Delete `tests/metrics_store.rs`, `tests/metrics_store/pair.rs`, `tests/metrics_store/world.rs`, and `tests/metrics_store/range.rs`, and update `[tests.test-store]` in `quest.toml`.
- **Verification:**
  - Run `just test-crate metrics_store metrics_store --include-tests` (including `tests/metrics_store.mjs` wasm32 parity replay) and a deep `METRICS_SIM_SEEDS=256` sweep.
  - Pass `nix develop --command just ci`.

## Waiting

- kixel-ai/rattle: modeled external-child `std::process::Command` (`kixel-ai/rattle` PR #36) merged and pinned in `flake.lock` for `SIGKILL` and multi-process `flock` tests
- kixel-ai/snek: hosted `mir2llvm/src/hosted.c` support for `std::process::Command` ([kixel-ai/snek#597](https://github.com/kixel-ai/snek/issues/597)) and storage/locking/entropy syscalls ([kixel-ai/snek#938](https://github.com/kixel-ai/snek/issues/938)) merged and pinned in `flake.lock`

## Required

- [Build native Rattle test harness and port core, sketch, wire, query, and sdk suites](/quest/m5/native-rattle-test-harness.md) - provides the shared native-Rattle `alloc`/`fuzz`/`Parity` harness and `just test-crate` runner
- [Replace libzstd Rust and C FFI with pure-Rattle RFC 8878 Zstandard](/quest/m5/pure-rattle-zstd.md) - eliminates `ffi/zstd.rs` from store tests and `world`
- [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m3/store-linux-logged-fs.md) - deletes `rattle/metrics_store/native_ffi/` so store tests target the single unified Rattle store driver directly

## Related

- [Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md) - final zero-Rust retirement gate

## Hosts

- linux - runs native Rattle store, `SIGKILL`, `flock`, and wasm32 parity tests on Linux
- macos - verifies hosted `mir2llvm` execution on macOS ARM64
