# [S] Canonicalize crate deps order and tighten quest.toml gate reservations

## Goal

Eliminate 2×–4× duplicate `snek prove` steps caused by inconsistent and incomplete `deps` lists across `rattle/*/snek.toml`, eliminate `[tests.published]`'s 8.36-hour `quest gate` wait time by moving its 0.3 s HTTP check into `phase = "fast"` as a light task, and declare measured `cpus`/`memory` reservations across `quest.toml` so 1–2 s crate suites stop reserving 4 CPUs / 4 GiB while heavy proofs stop thrashing shared hosts.

Non-goals: moving `prove` ([Move full proofs off main once published packages are tied to their sources](/quest/m3/ci-move-proofs-off-main.md)) or wasm32 parity ([Trim main merge queue and move --o3, fault injection, and non-SDK wasm32 parity to release-gate](/quest/m3/ci-trim-main-merge-queue.md)) off `main`, or changing `snek`'s own deduplication logic upstream (`snek/src/plan.rs` `Plan::library()`).

## Plan

Audit evidence (2027-01-02):
- In `Queue / Linux ARM64` run `53320359795`, `snek prove --check` ran 192 steps (366.1 s), proving `metrics_store.theorem` 4× (77.6 s), `metrics_live.theorem` 3× (28.9 s), `metrics_serve.theorem` 3× (10.8 s), `metrics_ring.theorem` 2× (35.1 s), and `metrics_block.theorem` 2× (26.6 s). `snek/src/plan.rs` compares `of.below == below` in exact DFS order. Simulating that DFS over the manifests gives 4 distinct orders for `metrics_store`, 3 for `metrics_serve`, and 2 each for `metrics_live` and `metrics_promql`. The ring and block repeats are not from order: a crate with both `lib.rt` and `main.rt` proves once as a library and once as a program, which is upstream in `snek`. Both repeats are filed as [snek#1076](https://github.com/kixel-ai/snek/issues/1076); once it lands, delete the `deps` guard.
- Reordering alone is not enough. With sorted but incomplete lists, `metrics_store` and `metrics_serve` still have 3 orders each, since the DFS inserts an omitted dependency late. With transitively closed, sorted lists, every crate has one.
- In ClickHouse `host_gate_runs` (2026-12-28 to 2027-01-02), `[tests.published]` (`snek upload --check`, 0.3 s avg across 602 runs) waited **8.36 hours** in `quest gate` because it lacked `phase = "fast"` and light resource bounds; small suites (`test-core`, `test-sketch`, `test-alert`, `test-query`, `test-sdk`) waited another ~6+ hours reserving default 4 CPUs / 4 GiB.

Steps:
- **Canonicalize `deps` order across all 17 `rattle/*/snek.toml` manifests:**
  - Define one canonical topological order putting `[external.*]` dependencies (`snek_zstd`, added in `#209`) first, followed by the workspace crate DAG (e.g., `snek_zstd`, `metrics_core`, `metrics_sketch`, `metrics_block`, `metrics_compact`, `metrics_wire`, `metrics_ring`, `metrics_query`, `metrics_otlp`, `metrics_prom`, `metrics_promql`, `metrics_alert`, `metrics_live`, `metrics_store`, `metrics_serve`, `metrics_sdk`, `metrics_server_core`, `metrics_server`), and make every crate's `deps` its full transitive closure in that order (including `snek_zstd` on `metrics_block` and every transitive dependent: `metrics_compact`, `metrics_store`, `metrics_serve`, `metrics_sdk`, `metrics_server_core`, `metrics_server`; `metrics_serve` omits `metrics_compact`, `metrics_sdk` omits ring, block, compact and store, and `metrics_server` omits `metrics_serve`), so every downstream crate produces identical `below` vectors for shared dependencies.
  - Run `nix develop --command quest gate snek prove --write --affected` if any manifest change updates `mir/sources.sha256`, commit updated `rattle/*/mir/`, upload missing packages with `snek upload`, and verify `snek prove --check` has no duplicate `Role::Library` crate theorems.
- **Enforce canonical `deps` order mechanically in `tests/crates.mjs`:**
  - Compute each crate's DFS `below` vector as `snek` does (including `[external.*]` entries such as `snek_zstd`), and fail if any library would be planned with two different ones. Comparing the computed vectors also catches an omitted transitive dependency, which a check of list order alone passes.
  - Add negative-control cases to `tests/crates.mjs --self-test` proving that an out-of-order `deps` list and an omitted transitive dependency each fail `just check`.
- **Fix `[tests.published]` phase and declare measured `cpus`/`memory` in `quest.toml`:**
  - Move `[tests.published]` to `phase = "fast"` with `cpus = 1` and `memory = "256M"` so a missing MIR upload fails in 0.3 s before launching crate builds/proofs and never queues behind heavy CPU jobs. Contributors without MIR store access then stop there under `just ci`, so document `just test` and `just prove` in `CONTRIBUTING.md` as their path until a maintainer uploads.
  - Measure peak CPU and non-reclaimable RSS (+10% headroom per `kixel-ai/quest` `docs/gate.md`) for every task in `quest.toml` (`prove`, `test-server`, `test-store`, `test-server-core`, `test-serve`, `test-compact`, `test-promql`, `test-otlp`, `test-live`, `test-block`, `test-ring`, `test-wire`, `test-prom`, `test-sdk`, `test-query`, `test-alert`, `test-sketch`, `test-core`) and set explicit `cpus` and `memory` (giving light single-crate checks `cpus = 1`, `memory = "512M"`–`"1G"` and `prove` its measured multi-process peak).
- **Verification:**
  - Pass `nix develop .#check --command just check` (including `tests/crates.mjs --self-test`) and `nix develop --command just ci`.
  - Confirm `snek prove --check` executes each `Role::Library` crate `theorem` at most once (recording before/after step counts and wall time in `## Validation`).

## Related

- [Speed up main crate tests with -O1, shared dep builds, and a single-build SDK](/quest/m3/ci-fast-main-crate-tests.md) - parallel `main`-gate speedup
- [Trim main merge queue and move --o3, fault injection, and non-SDK wasm32 parity to release-gate](/quest/m3/ci-trim-main-merge-queue.md) - moves the other heavy checks off `main` after `nightly.yml` is live
- [Move full proofs off main once published packages are tied to their sources](/quest/m3/ci-move-proofs-off-main.md) - until then, this quest is what keeps `prove` short on `main`

## Hosts

- linux - verifies `snek prove --check` step count and Linux peak RSS measurements
