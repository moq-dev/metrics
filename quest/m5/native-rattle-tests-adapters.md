# [M] Port metrics_otlp, metrics_prom, and metrics_promql test suites to native Rattle

## Goal

Port the three edge-adapter and PromQL test suites (`tests/metrics_otlp.rs` — 2,550 LOC, `tests/metrics_prom.rs` — 1,453 LOC, and `tests/metrics_promql.rs` — 1,781 LOC) onto the shared native-Rattle test harness, preserving all 98 tests, OOM `alloc::sweep` checks, hostile mutation loops, fixture files (`tests/metrics_otlp_exports.txt`, `tests/metrics_prom/*`, `tests/metrics_promql.yml`), `promtool` oracle comparison (`tests/metrics_promql.mjs`), and `parity.bin` wasm32 cross-checks, and delete those 3 `.rs` files.

Non-goals: modifying OTLP, Prometheus, or PromQL parser/evaluator semantics, or replacing `tests/metrics_promql.mjs`'s `promtool` differential oracle.

## Plan

- **Port `tests/metrics_otlp.rs`, `tests/metrics_prom.rs`, and `tests/metrics_promql.rs` to native Rattle:**
  - Migrate all 28 `metrics_otlp` tests, 29 `metrics_prom` tests, and 41 `metrics_promql` tests (keeping `metrics_promql`'s cross-crate `metrics_otlp`/`metrics_ring` checks direct against proven Rattle crates) onto the native Rattle `alloc`/`fuzz`/`Parity` harness.
  - Delete `tests/metrics_otlp.rs`, `tests/metrics_prom.rs`, and `tests/metrics_promql.rs`.
  - Update `[tests.test-otlp]`, `[tests.test-prom]`, and `[tests.test-promql]` path lists in `quest.toml`.
- **Verification:**
  - Pass `just test-crate metrics_otlp metrics_otlp --include-tests`, `just test-crate metrics_prom metrics_prom --include-tests`, and `just test-crate metrics_promql metrics_promql --native-only && node tests/metrics_promql.mjs`.
  - Pass `nix develop --command just ci`.

## Required

- [Build native Rattle test harness and port core, sketch, wire, query, and sdk suites](/quest/m5/native-rattle-test-harness.md) - provides the shared native-Rattle `alloc`/`fuzz`/`Parity` harness and `just test-crate` runner

## Related

- [Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md) - final zero-Rust retirement gate

## Hosts

- linux - runs native Rattle tests, wasm32 parity, and `promtool` differential checks on Linux
- macos - verifies hosted `mir2llvm` execution on macOS ARM64
