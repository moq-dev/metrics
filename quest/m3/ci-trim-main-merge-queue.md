# [M] Trim main merge queue and move --o3, fault injection, and non-SDK wasm32 parity to release-gate

## Goal

Keep every `main` merge-queue run strictly ≤ 10 minutes (even on full-closure diffs touching `metrics_core`) by moving non-SDK wasm32 differential parity, cross-arch `test-sdk`, `--o3` `moq-metrics` codegen, and `objects.sh`'s `strace` fault-injection suite off `main` `gate` onto the async `release-gate` / `nightly` pipeline, while keeping `prove`, `published` (0.3 s), fast Rust contracts + `mir/cases.txt` replay, ARM64 `test-sdk` wasm32, and non-`--o3` `moq-metrics` functional HTTPS tests on `main`.

Non-goals: moving `prove` off `main` ([Move full proofs off main once published packages are tied to their sources](/quest/m3/ci-move-proofs-off-main.md)), weakening any Tier-A proof spec or `Allows.antt` policy, retiring `rustc` ([Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md)), or changing `AGENTS.md` / `rattle/AGENTS.md` rules without maintainer pick.

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` vision update `kixel-ai/quest#3220`):
- ✅ **Move non-SDK wasm32 parity, cross-arch `test-sdk`, `--o3` server codegen, and `objects.sh` fault injection to `release-gate`/`nightly`:** Only `metrics_sdk` ships to browsers, yet 14 server-only crates run `snek js --size` on every `main` merge (`metrics_server_core` 22 s, `metrics_store` 16 s, `metrics_serve` 16 s), `test-sdk` runs on both ARM64 and x86-64, and `test-server` runs `snek prove --o3 metrics_server` twice (23 s for the server and 35–51 s for `objects.sh`, whose test fixture other suites need). Keeping `--native-only` Rust contracts + `mir/cases.txt` replay, single-arch ARM64 `test-sdk` wasm32, and non-`--o3` `snek prove --executable metrics_server` + `metrics_server.{rs,mjs}` on `main` cuts merge-queue compute 5×–10× while preserving full coverage in `release-gate` (rejected: keeping all 14 non-SDK wasm32 builds and duplicate `--o3` server builds on `main`).

Steps:
- **Switch the 14 non-SDK crates to `--native-only` on `main` `gate` and scope `test-sdk` to ARM64 on `main`:**
  - First give `metrics_alert`, `metrics_otlp`, `metrics_prom`, `metrics_query`, `metrics_serve`, `metrics_server_core` and `metrics_store` a Rust test that replays `mir/cases.txt`, and `metrics_promql` too, which already passes `--native-only` and only checks two hardcoded calls. Today only the block, compact, live, ring, sdk and wire Rust suites do, so `--native-only` would drop the replay for these seven. Have `tests/crates.mjs` require a Rust replay wherever a gate task passes `--native-only`, with a self-test case.
  - Pass `--native-only` in `quest.toml` `[tests.test-*]` for all translated crates except `test-sdk` (matching `test-promql`), with `test-wasm-parity` in `release-gate` running all 14 `.mjs` parity suites.
  - Remove the `x86_64` tag from `[tests.test-sdk]` so `main` runs `@moq/metrics` once on `linux/aarch64` while `[tests.test-sdk-cross]` covers `linux/x86_64` and `macos/aarch64` in `release-gate`.
- **Streamline `[tests.test-server]` on `main` `gate` and fix `objects.sh`'s `--o3` waste:**
  - In `just test-crate metrics_server`: add a mode (or default for `gate`) that builds with `snek prove --executable metrics_server` (still proving `metrics_server` and checking the foreign axioms against the reviewed ceiling in `tests/crates.mjs`, skipping ~23 s of `--o3` whole-program codegen) and runs `tests/metrics_server.rs` + `tests/metrics_server.mjs`, without the strace, expiry and pin runs of `tests/metrics_server/objects.sh` (covered by `[tests.test-server-o3]` in `release-gate`).
  - Split the fixture build out of `objects.sh` into its own script and keep it in `gate`: `metrics_server.mjs`, `isolation.mjs` and `promql.mjs` all start `.tmp/crates/metrics_server/fixture`, which only `objects.sh` builds today. So the second build stays on `main`, without `--o3`.
  - Build the fixture with `snek prove --executable` for `gate` and the strace tests, and with `--o3` for `large-promql.mjs`, whose scale check has to measure optimized code.
- **Trim dense default loops, keeping every invariant:**
  - `tests/metrics_block.rs`: lower default gate iterations for `block footers` / `block pages` (currently `30_000` each = 60,000 mutations per merge) and `blocks_give_back_what_went_in` / `postings_select` / `event_pages` (currently 400 + 200 + 200 random blocks) to fast gate defaults (e.g., `2_000` mutations and `40`/`20`/`20` blocks) while leaving full sweeps to nightly.
  - `tests/metrics_compact.rs`: lower `every_tier_agrees_with_a_scan_{0..3}` (160 full multi-tier simulations) so `main` runs a fast deterministic subset (e.g., 16–24 seeds across the 4 parallel tests) and `nightly` runs the full 160+ seeds.
  - `tests/metrics_query.rs`: audit `prepared_globs_match_the_scalar_automaton_for_labels_and_descendants` (30,000 combinations) and `tests/metrics_otlp.rs` / `tests/metrics_promql.rs` / `tests/metrics_store/{pair,range}.rs` after `-O1`; cut any genuinely redundant/low-signal iterations and lower remaining multi-second sweeps without removing any failure class, boundary, or OOM refusal check.
  - Raise the nightly `METRICS_FUZZ_SCALE` to match, so nightly never runs fewer cases than `main` did before.
- **Update mechanical guards (`tests/crates.mjs`), queue timeouts, and docs:**
  - Update `tests/crates.mjs` (and `--self-test`):
    - Enforce that every non-SDK crate has BOTH a `gate` native task AND coverage in `release-gate` wasm32 parity (unless explicitly `native-only` like `metrics_promql` with `promtool`), that `test-sdk` runs wasm32 on `linux/aarch64` in `gate` and cross-arch in `release-gate`, and that `[tests.test-server-o3]` stays in `release-gate`.
    - Keep `mir/cases.txt` `miri` marker checks mandatory for every interpreted function.
  - Lower `timeout-minutes` in `.github/workflows/queue-build.yml` from `60` to `20` (backstopping the 10-minute merge ceiling while allowing brief runner startup headroom).
  - Update `CONTRIBUTING.md` and the Checks section of `rattle/metrics_server/README.md` (which says the queue runs every server test) to document the `main` `gate` vs async `nightly`/`release-gate` split accurately.
- **Update open quests that rely on `just ci` for wasm32 parity:** any quest still open that asks to preserve parity (such as `perf-ring-and-wire`, `perf-store-engine-and-query-path`, `perf-streaming-compaction` and `perf-block-mb05-footer-and-selective-decode`) also has to run `quest test --tier release-gate --only test-wasm-parity`.
- **Verification:**
  - Pass `nix develop .#check --command just check` (including updated `tests/crates.mjs --self-test` and `[tests.workflows]`).
  - Run `nix develop --command just ci --all --no-cache` on Linux ARM64 and `nix develop --command just ci --all --no-cache --tag x86_64` on Linux x86-64, verifying both complete well under 10 minutes and recording measured wall-clock totals in `## Validation`.

## Waiting

- kixel-ai/dotfiles: admit `nightly.yml` to the async runners ([dotfiles#2319](https://github.com/kixel-ai/dotfiles/issues/2319)) and confirm one green `workflow_dispatch` run on `main` for x86-64 and ARM64 before turning off non-SDK wasm32 parity, and `objects.sh` on `main`

## Required

- [Add async nightly.yml and release-gate workflow for proofs, --o3, wasm32 parity, deep fuzz, and soak](/quest/m3/ci-nightly-and-release-gate.md) - ensures every check moving off `main` already runs in `nightly.yml` / `release-gate`

## Related

- [Move full proofs off main once published packages are tied to their sources](/quest/m3/ci-move-proofs-off-main.md) - the same move for `prove`, which waits on `snek`
- [Canonicalize crate deps order and tighten quest.toml gate reservations](/quest/m3/ci-canonical-deps-and-gate-reservations.md) - keeps `prove` and `snek prove --executable metrics_server` free of duplicate proofs
- [Speed up main crate tests with -O1, shared dep builds, and a single-build SDK](/quest/m3/ci-fast-main-crate-tests.md) - brings per-crate Rust tests under 15 s and makes the loops scalable
- [Port metrics_server tests to native Rattle and retire Rust toolchain and guards](/quest/m5/native-rattle-tests-server-and-retire-rust.md) - preserve the `gate` vs `release-gate` split when retiring `.rs` tests

## Hosts

- linux - verifies `just ci --all --no-cache` wall-clock on ARM64 and x86-64
- x86_64 - verifies `test-server` non-`--o3` path and `objects.sh`
