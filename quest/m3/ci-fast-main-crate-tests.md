# [M] Speed up main crate tests with -O1, shared dep builds, and a single-build SDK

## Goal

Cut per-crate `main` test CPU and wall-clock time by 3×–12× (bringing the slowest Rust crate suites from 19–82 s down to ≤ 15 s each) without weakening any behavioral invariant or OOM-atomicity guarantee: compile execution-bound `mir2rs` suites at `-C opt-level=1`, share compiled `others` dependency `.rlib`s across crate runs, stop building `metrics_sdk` wasm32 twice per run, and make every dense fuzz/simulation loop scalable without lowering any default yet.

Non-goals: lowering default gate iterations or moving non-SDK wasm32 parity or `test-sdk` x86-64 off `main` ([Trim main merge queue and move --o3, fault injection, and non-SDK wasm32 parity to release-gate](/quest/m3/ci-trim-main-merge-queue.md)), or porting `.rs` suites to native Rattle ([Build native Rattle test harness and port core, sketch, wire, query, and sdk suites](/quest/m5/native-rattle-test-harness.md)).

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` vision update `kixel-ai/quest#3220`):
- ✅ **Compile execution-bound `mir2rs` test suites at `-C opt-level=1`, and make dense loops scalable:** Unoptimized `-O0` `mir2rs` code runs 20×–70× slower than `-O1` (measured on x86-64/ARM64 CI: `metrics_otlp` 75.05 s → **1.09 s** test / 6.46 s total; `metrics_compact` 32.13 s → **1.38 s** test / 12.00 s total; `metrics_query` 19.12 s ARM64 / 7.50 s x86-64 → **0.18 s** test / 2.47 s total), whereas compile-bound `metrics_server_core` compiles in 28.6 s at `-O0` vs 40.4 s at `-O1` for only 2.3 s of tests. Using `-C opt-level=1` selectively on execution-bound crates, sharing compiled `others` `.rlib`s, eliminating `test-sdk`'s duplicate `snek js --size` build cuts CPU waste immediately without dropping coverage. The iteration cuts themselves wait for a green nightly in the trim quest (rejected: keeping `-O0` on 40–75 s test suites; deleting fuzz/sim tests outright).

Steps:
- **Selective `-C opt-level=1` in `just test-crate`:**
  - Compile the generated crate library, its `others` dependencies, and the Rust test binary with `-C opt-level=1 -C debug-assertions=on -C overflow-checks=on` for execution-bound crates (`metrics_otlp`, `metrics_promql`, `metrics_compact`, `metrics_store`, `metrics_query`, `metrics_block`, `metrics_prom`, `metrics_live`, `metrics_wire`, `metrics_ring`), while keeping compile-bound crates whose `-O0` test runtime is already < 3 s (`metrics_server_core`, `metrics_serve`, `metrics_sdk`, `metrics_core`, `metrics_sketch`, `metrics_alert`) at `-O0` (verify each crate's compile + test total on ARM64 and x86-64 and keep only measured wins).
  - `rustc` turns overflow checks and debug assertions off above level 0, so keep both on. Measured on x86-64, they cost little: `metrics_otlp` tests take 1.15 s instead of 1.00 s, `metrics_query` 0.28 s instead of 0.18 s, and `metrics_compact` 1.6 s either way.
- **Share compiled `others` `.rlib`s across `just test-crate` runs:**
  - Today `just test-crate` emits and compiles `metrics_wire` 3× (`test-wire`, `test-server-core`, `test-store`) and `metrics_block`, `metrics_live`, `metrics_otlp`, `metrics_ring` 2× each inside private `.tmp/crates/<crate>/deps/` folders.
  - Cache emitted `.rlib`s under `.tmp/rlibs/<crate>-<key>/`, where the key hashes `rpkg.sha256`, `flake.lock` (which pins `snek` and `rustc`) and the full `rustc` flags, using atomic temp-dir + rename (or lock-free per-PID staging + rename) so parallel `quest test` crate jobs reuse shared dependency `.rlib`s safely without races or stale artifacts.
- **Eliminate duplicate `snek js --size` build inside `just test-crate metrics_sdk`:**
  - `justfile` currently runs `snek js --size --include-tests metrics_sdk` AND `snek js --size metrics_sdk` back-to-back on every `test-sdk` run.
  - Separate or deduplicate the build cleanly (e.g., verify `js/metrics/generated` against the shipped build once and avoid redundant `snek js` work; keep `js/metrics/generated` freshness check, `tsc`, `test/metrics.mjs`, and `mir/cases.txt` replay intact).
- **Make dense loops scalable (defaults unchanged):**
  - Add `METRICS_FUZZ_SCALE` to `tests/common/fuzz.rs`, which multiplies each loop's own default. The absolute `METRICS_FUZZ_ITERS` stays for one suite at a time: a global 30,000 would take `pair.rs` from 24 to 30,000 simulations, over 1,000 times the work.
  - Route the hardcoded loops through `fuzz::iterations`: `every_tier_agrees_with_a_scan_{0..3}` (`0..160`), the block round-trip loops, and the 30,000 glob combinations in `tests/metrics_query.rs`.
- **Verification:**
  - Measure before/after wall-clock and CPU per crate via `nix develop --command just test` and record the per-crate table in `## Validation`.
  - Confirm a deep `METRICS_FUZZ_SCALE` run passes, that default case counts are unchanged, and `nix develop .#check --command just check` + `nix develop --command just ci` pass.

## Related

- [Canonicalize crate deps order and tighten quest.toml gate reservations](/quest/m3/ci-canonical-deps-and-gate-reservations.md) - complementary `quest.toml` and proof speedup
- [Add async nightly.yml and release-gate workflow for proofs, --o3, wasm32 parity, deep fuzz, and soak](/quest/m3/ci-nightly-and-release-gate.md) - runs the deep `METRICS_FUZZ_SCALE` sweeps asynchronously
- [Trim main merge queue and move --o3, fault injection, and non-SDK wasm32 parity to release-gate](/quest/m3/ci-trim-main-merge-queue.md) - moves non-SDK wasm32 and x86-64 SDK off `main`, and lowers the default loop counts
- [Build native Rattle test harness and port core, sketch, wire, query, and sdk suites](/quest/m5/native-rattle-test-harness.md) - preserve the gate-vs-nightly iteration split when porting `.rs` suites to native Rattle

## Hosts

- linux - measures `-O1` vs `-O0` compile + test totals across all translated crates
