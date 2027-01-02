# [S] Rewrite benchmarks in native Rattle

## Goal

Replace `tests/bench/block.rs` (462 LOC), `tests/bench/live.rs` (212 LOC), and any Rust benchmark harnesses added by the `m3/perf-*` suite (`bench-promql`, `bench-range`, `bench-ingest`, `bench-store`, `bench-compact`) with native Rattle `-O3` benchmark harnesses compiled and run via `snek` (zero `snek rs emit` or `rustc`), preserving all workloads, Gorilla comparison, CRC32C/SHA-256 measurements, live 10k-series / 20- and 100-view latency tables, and Markdown output from `just bench-*`.

Non-goals: changing `metrics_block` or `metrics_live` algorithms or data structures, or rewriting the crate test suites (tracked in [Build native Rattle test harness and port core, sketch, wire, query, and sdk suites](/quest/m5/native-rattle-test-harness.md)).

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Rewrite both benchmarks as native Rattle `-O3` programs (`just bench-block`, `just bench-live`):** Eliminates the last two Rust benchmark binaries (674 LOC) and measures actual native Rattle / `mir2llvm` codegen rather than `mir2rs` + `rustc` output (rejected: leaving `bench/*.rs` on `mir2rs`; collapsing benchmarks into minimal `mir/cases.txt` micro-inputs that lose realistic multi-series workload measurements).

- **Port `bench/block.rs` and `bench/live.rs` to native Rattle:**
  - Port `tests/bench/block.rs` to `rattle/metrics_block/bench/block.rt` (or a dedicated unproved Rattle benchmark crate per `kixel-ai/snek#936`'s convention), using `core::hint::black_box`, `std::time::Instant`, pure-Rattle `zstd` (from `m5/pure-rattle-zstd.md`), and the exact same 8 series shapes, 3 workloads, Gorilla reference encoder, and CRC32C/SHA-256 timing loops.
  - Port `tests/bench/live.rs` to native Rattle using the exact same 10,000-series / 20-view spread and burst workloads, the 100-view spread case with 80 absent metrics, and `--focused` mode for just those three workloads (`ingest`, `apply`, `advances` median/worst, `frames` median/worst, bytes/tick).
  - Port any additional `tests/bench/*.rs` harnesses introduced by `m3/perf-*` (`bench-promql`, `bench-range`, `bench-ingest`, `bench-store`, `bench-compact`) to native Rattle `-O3` and delete every remaining `bench/*.rs` file so zero Rust benchmark harnesses remain ahead of `m5/native-rattle-tests-server-and-retire-rust.md`.
  - Delete `tests/bench/block.rs` and `tests/bench/live.rs`.
- **Update `justfile` recipes:**
  - Rewire `just bench-block` and `just bench-live` to compile and execute the native Rattle benchmarks at `-O3` through `snek`'s unproved `-O3` runner (`kixel-ai/snek#936`) on `linux/x86_64`, `linux/aarch64`, and `macos/aarch64` with zero `rustc` invocation.
- **Verification:**
  - Run both `just bench-block` and `just bench-live` on Linux (and macOS if available), verifying identical sample counts, block bytes/sample, and reasonable throughput under native Rattle `-O3` / hosted `mir2llvm`.
  - Pass `nix develop --command just ci`.

## Waiting

- kixel-ai/snek: native Rattle unproved `-O3` test/benchmark runner ([kixel-ai/snek#936](https://github.com/kixel-ai/snek/issues/936)) merged and pinned in `flake.lock`

## Required

- [Replace libzstd Rust and C FFI with pure-Rattle RFC 8878 Zstandard](/quest/m5/pure-rattle-zstd.md) - removes `rattle/metrics_block/ffi/zstd.rs` so `bench-block` runs pure native Rattle with zero FFI

## Related

- [mir2llvm: close 8%-39% runtime gap vs Rattle O3 (allocator, LTO, MIR metadata, AVX2 codegen)](https://github.com/kixel-ai/snek/issues/595) - improves hosted `mir2llvm` benchmark performance on ARM64 and macOS
- [Let hosted mir2llvm executables use CPU features (SHA-NI, ARMv8 SHA-2) and link [foreign] code](https://github.com/kixel-ai/snek/issues/869) - enables hardware SHA-NI / ARMv8 SHA-2 acceleration in hosted `bench-block` runs
- [Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md) - final zero-Rust retirement gate

## Hosts

- linux - verifies native Rattle `-O3` benchmark execution
- x86_64 - verifies Rattle native backend `-O3` benchmark runs
