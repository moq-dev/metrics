# [M] Build native Rattle test harness and port core, sketch, wire, query, and sdk suites

## Goal

Build the shared native-Rattle contract/OOM/fuzz/parity test harness (replacing `tests/common/alloc.rs` and `tests/common/fuzz.rs` for migrated crates), teach `just test-crate`, `quest.toml`, and `tests/crates.mjs` to compile and run native Rattle test suites directly against proven/fetched library MIR without `rustc` (while still feeding `parity.bin` to `snek js` wasm32 suites), and port the first 5 foundational suites (`tests/core.rs`, `tests/sketch.rs`, `tests/metrics_wire.rs`, `tests/metrics_query.rs`, `tests/metrics_sdk.rs` — 3,585 LOC total), deleting those 5 `.rs` files.

Non-goals: deleting `tests/common/{alloc,fuzz}.rs` yet (kept temporarily while the remaining `m5/native-rattle-tests-*` suites migrate in parallel) or dropping `rustc` from `flake.nix` before the last `.rs` suite retires ([Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md)).

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Split the 17 remaining `.rs` test suites (21 files under `tests/`) into one shared harness quest plus six parallel domain quests (`[S]`/`[M]`):** Rewriting ~30,600 LOC of Rust tests in a single PR would be `[XL]`; establishing the shared Rattle OOM/fuzz/parity harness and validating it on the 5 foundational crates first unlocks parallel migration of streaming, block/compact, adapters, alert/server_core, store, and server suites without blocking or duplicating test infrastructure (rejected: one monolithic `[XL]` rewrite; dropping `alloc::sweep` OOM checks or `parity.bin` wasm32 cross-checks).

- **Build the shared native-Rattle test harness (`tests/common/` in `.rt`):**
  - Implement native Rattle `alloc` (`Adversary` per-thread allocation counter, live-byte delta `leaks_nothing`, peak and largest-request `bounded`, `Refusal::Once` / `Refusal::Onward` `refuse`, full allocation-site `sweep`, and `Step` abort diagnostic context) over `kixel-ai/snek#937`'s hosted `#[global_allocator]` / adversarial allocator hook.
  - Implement native Rattle `fuzz` (`Rng` xorshift64* bit-identical to `tests/common/fuzz.rs`, `METRICS_FUZZ_ITERS` / `METRICS_FUZZ_SEED` env controls, LEB128 `varint` / `boundary_varint`, `mutate` / `mutate_text`, the `HeapLimit` ceilings, and `Parity` writing the exact `.tmp/crates/<crate>/parity.bin` binary format consumed by `tests/common/parity.mjs`).
- **Update `just test-crate`, `quest.toml`, and `tests/crates.mjs`:**
  - Teach `just test-crate` to detect whether `tests/<suite>` is a native Rattle suite (`.rt`) or a not-yet-migrated Rust suite (`.rs`), running native Rattle suites through `snek`'s unproved test runner (`kixel-ai/snek#936`) against proven/fetched library MIR on `linux/x86_64`, `linux/aarch64`, and `macos/aarch64` with zero `rustc` invocation, then running `snek js` + `node tests/<suite>.mjs` against the emitted `parity.bin` as before.
  - Update `tests/crates.mjs` (`gateProblems` and `--self-test`) to accept native Rattle test suites alongside legacy `.rs` suites during migration, checking `quest.toml` path closure for the new `.rt` harness and suite files.
- **Port the 5 foundational suites & delete their `.rs` files:**
  - Port `tests/core.rs` (530 LOC), `tests/sketch.rs` (986 LOC), `tests/metrics_wire.rs` (1,411 LOC), `tests/metrics_query.rs` (525 LOC), and `tests/metrics_sdk.rs` (131 LOC) to native Rattle preserving 100% of test cases, OOM `alloc::sweep` checks, hostile mutation loops, and `Parity` questions.
  - Delete `tests/core.rs`, `tests/sketch.rs`, `tests/metrics_wire.rs`, `tests/metrics_query.rs`, and `tests/metrics_sdk.rs`, and update `quest.toml` paths for `test-core`, `test-sketch`, `test-wire`, `test-query`, and `test-sdk`.
- **Verification:**
  - Deliberately break one OOM-refusal path and one wasm32 parity answer locally to verify the native Rattle `alloc::sweep` and `parity.bin` checks fail loud.
  - Run `METRICS_FUZZ_ITERS=5000` on `metrics_wire` and pass `nix develop --command just ci --all` across `linux/x86_64`, `linux/aarch64`, and `macos/aarch64`.

## Waiting

- kixel-ai/snek: native Rattle test runner for unproved `.rt` suites against proven/fetched library MIR ([kixel-ai/snek#936](https://github.com/kixel-ai/snek/issues/936)) merged and pinned in `flake.lock`
- kixel-ai/snek: custom `#[global_allocator]` or adversarial OOM-refusal/leak-tracking allocator hook in hosted `mir2llvm` executables ([kixel-ai/snek#937](https://github.com/kixel-ai/snek/issues/937)) merged and pinned in `flake.lock`

## Related

- [Port ring, metrics_live, and metrics_serve test suites to native Rattle](/quest/m5/native-rattle-tests-streaming.md) - parallel follow-on suite migration
- [Port metrics_block and metrics_compact test suites to native Rattle](/quest/m5/native-rattle-tests-block-compact.md) - parallel follow-on suite migration
- [Port metrics_otlp, metrics_prom, and metrics_promql test suites to native Rattle](/quest/m5/native-rattle-tests-adapters.md) - parallel follow-on suite migration
- [Port metrics_alert and metrics_server_core test suites to native Rattle](/quest/m5/native-rattle-tests-alert-and-server-core.md) - parallel follow-on suite migration
- [Port metrics_store tests and crash/HA simulator to native Rattle](/quest/m5/native-rattle-tests-store.md) - parallel follow-on suite migration

## Hosts

- linux - verifies native Rattle test harness and all 5 ported suites on Linux
- macos - verifies hosted `mir2llvm` native test execution and OOM sweeps on macOS ARM64
