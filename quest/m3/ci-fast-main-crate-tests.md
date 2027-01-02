# [M] Speed up main crate tests with -O1, shared dep builds, and a single-build SDK

## Goal

Cut per-crate `main` test CPU and wall-clock time by 3×–12× (bringing the slowest Rust crate suites from 19–82 s down to ≤ 15 s each) without weakening any behavioral invariant or OOM-atomicity guarantee: compile execution-bound `mir2rs` suites at `-C opt-level=1`, share compiled `others` dependency `.rlib`s across crate runs, stop building `metrics_sdk` wasm32 twice per run, and make every dense fuzz/simulation loop scalable without lowering any default yet.

Non-goals: lowering default gate iterations or moving non-SDK wasm32 parity or `test-sdk` x86-64 off `main` ([Trim main merge queue and move --o3, fault injection, and non-SDK wasm32 parity to release-gate](/quest/m3/ci-trim-main-merge-queue.md)), or porting `.rs` suites to native Rattle ([Build native Rattle test harness and port core, sketch, wire, query, and sdk suites](/quest/m5/native-rattle-test-harness.md)).

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` vision update `kixel-ai/quest#3220`):
- ✅ **Compile execution-bound `mir2rs` test suites at `-C opt-level=1`, and make dense loops scalable:** Unoptimized `-O0` `mir2rs` code runs 20×–70× slower than `-O1` (measured on x86-64/ARM64 CI: `metrics_otlp` 75.05 s → **1.09 s** test / 6.46 s total; `metrics_compact` 32.13 s → **1.38 s** test / 12.00 s total; `metrics_query` 19.12 s ARM64 / 7.50 s x86-64 → **0.18 s** test / 2.47 s total), whereas compile-bound `metrics_server_core` compiles in 28.6 s at `-O0` vs 40.4 s at `-O1` for only 2.3 s of tests. Using `-C opt-level=1` selectively on execution-bound crates, sharing compiled `others` `.rlib`s, eliminating `test-sdk`'s duplicate `snek js --size` build cuts CPU waste immediately without dropping coverage. The iteration cuts themselves wait for a green nightly in the trim quest (rejected: keeping `-O0` on 40–75 s test suites; deleting fuzz/sim tests outright).

Steps:
- **Selective `-C opt-level=1` in `just test-crate`:**
  - Compile the generated crate library, its `others` dependencies, and the Rust test binary with `-C opt-level=1 -C debug-assertions=on -C overflow-checks=on` for measured wins (`metrics_otlp`, `metrics_promql`, `metrics_compact`, `metrics_store`, `metrics_query`, `metrics_block`, `metrics_prom`, `metrics_wire`), while keeping `metrics_live` and `metrics_ring` at `-O0` because their ARM64 wall totals regressed (and keeping compile-bound crates whose `-O0` test runtime is already < 3 s at `-O0`). The full table is in `## Validation`. Cross-platform verification on x86-64 remains a required follow-up before settling these defaults, and those measurements are unavailable on this ARM64-only host.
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

### Validation

Measured with five alternating `-O0`/`-O1` pairs per crate through `quest gate`, clearing the crate and shared rlib outputs before each run. Times are compile plus native test wall seconds and process CPU seconds, shown as median [range]. Hardware class was ARM Neoverse-V3, 128 cores, Linux aarch64. x86-64 measurements are unavailable on this host.

| crate | `-O0` wall / CPU | `-O1` wall / CPU | decision |
| --- | --- | --- | --- |
| `metrics_otlp` | 33.789 [33.488–34.076] / 65.199 [65.096–65.267] | 9.155 [8.911–9.446] / 11.247 [11.164–11.276] | O1 |
| `metrics_promql` | 46.965 [44.723–47.532] / 141.777 [140.985–142.144] | 21.248 [20.065–21.717] / 23.671 [23.099–24.027] | O1 |
| `metrics_compact` | 42.662 [42.451–43.519] / 165.245 [164.652–165.638] | 15.967 [15.530–16.426] / 26.545 [26.260–27.072] | O1 |
| `metrics_store` | 60.368 [58.891–62.213] / 180.237 [178.933–181.263] | 57.246 [55.142–61.098] / 63.001 [61.738–64.280] | O1 |
| `metrics_query` | 21.142 [20.903–21.567] / 20.915 [20.896–20.984] | 3.344 [3.235–3.562] / 3.453 [3.384–3.501] | O1 |
| `metrics_block` | 15.562 [14.848–15.798] / 37.591 [37.344–37.714] | 9.054 [8.671–9.891] / 12.076 [11.814–12.483] | O1 |
| `metrics_prom` | 12.387 [12.219–12.555] / 21.451 [21.422–21.528] | 6.434 [6.279–6.582] / 7.680 [7.501–7.738] | O1 |
| `metrics_live` | 13.160 [12.140–14.221] / 29.295 [28.710–29.563] | 15.822 [14.035–20.884] / 18.585 [17.379–19.252] | O0 |
| `metrics_wire` | 6.338 [6.202–6.791] / 14.858 [14.794–15.052] | 4.824 [4.534–4.934] / 5.529 [5.430–5.593] | O1 |
| `metrics_ring` | 9.812 [9.226–10.149] / 12.352 [12.192–12.403] | 14.774 [14.391–15.051] / 14.967 [14.892–15.270] | O0 |


## Related

- [Canonicalize crate deps order and tighten quest.toml gate reservations](/quest/m3/ci-canonical-deps-and-gate-reservations.md) - complementary `quest.toml` and proof speedup
- [Add async nightly.yml and release-gate workflow for proofs, --o3, wasm32 parity, deep fuzz, and soak](/quest/m3/ci-nightly-and-release-gate.md) - runs the deep `METRICS_FUZZ_SCALE` sweeps asynchronously
- [Trim main merge queue and move --o3, fault injection, and non-SDK wasm32 parity to release-gate](/quest/m3/ci-trim-main-merge-queue.md) - moves non-SDK wasm32 and x86-64 SDK off `main`, and lowers the default loop counts
- [Build native Rattle test harness and port core, sketch, wire, query, and sdk suites](/quest/m5/native-rattle-test-harness.md) - preserve the gate-vs-nightly iteration split when porting `.rs` suites to native Rattle

## Hosts

- linux - measures `-O1` vs `-O0` compile + test totals across all translated crates
