# [M] Add async nightly.yml and release-gate workflow for proofs, --o3, wasm32 parity, deep fuzz, and soak

## Goal

Create `moq-dev/metrics`'s async `nightly` and `release-gate` CI pipeline in `.github/workflows/nightly.yml` and `quest.toml` so expensive verification runs asynchronously on `public-async` (Linux ARM64 + x86-64) and macOS ARM64 runners via Quest's `batch.yml` checkpointing, reports to `kixel.quest` via `quest ci post`, and blocks future releases without ever slowing `main` merges. Defer cutting a `stable` branch and `promote.yml` until pre-release, while keeping `batch.yml` suite IDs ready for promotion.

Non-goals: removing checks from the `main` merge queue ([Trim main merge queue and move --o3, fault injection, and non-SDK wasm32 parity to release-gate](/quest/m3/ci-trim-main-merge-queue.md)), cutting a `stable` branch or publishing crates/packages yet, or modifying `kixel-ai/dotfiles` runner allowlists from this repository.

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` vision update `kixel-ai/quest#3220`):
- ✅ **Add `nightly.yml` running `nightly` + `release-gate` tiers now via Quest `batch.yml` + `public-async`, deferring `stable` branch + `promote.yml` until pre-release:** `moq-dev/metrics` is pre-1.0 with no `nightly.yml`, no `release.yml`, and no `stable` branch; landing `nightly.yml` and the `release-gate`/`nightly` tasks first ensures zero coverage blind spot before trimming `main`, and lets `kixel-ai/dotfiles` admit the workflow to its async runners (rejected: cutting `stable` + `promote.yml` before v0.1).

Steps:
- **Declare `release-gate` and `nightly` tasks in `quest.toml` (and matching `justfile` recipes):**
  - Keep `[tests.prove]` runnable under `--tier release-gate` (it stays `tier = "gate"` until [Move full proofs off main once published packages are tied to their sources](/quest/m3/ci-move-proofs-off-main.md); clean full 17-crate `snek prove --check` on both `linux/aarch64` and `linux/x86_64`).
  - `[tests.test-wasm-parity]` (`tier = "release-gate"`, `platforms = ["linux/aarch64"]`): run the full `just test-crate <crate> <suite> --include-tests` (the Rust suite writes the `parity.bin` that the `.mjs` suite replays, so neither runs alone) for all 14 non-SDK server crates (`metrics_core`, `metrics_sketch`, `metrics_wire`, `metrics_ring`, `metrics_query`, `metrics_live`, `metrics_alert`, `metrics_block`, `metrics_compact`, `metrics_otlp`, `metrics_prom`, `metrics_store`, `metrics_serve`, `metrics_server_core`).
  - `[tests.test-sdk-cross]` (`tier = "release-gate"`, `platforms = ["linux/x86_64", "macos/aarch64"]`): full offline `@moq/metrics` SDK + wasm32 + `tsc` + bundler contract on x86-64 Linux and macOS ARM64.
  - `[tests.test-server-o3]` (`tier = "release-gate"`, `platforms = ["linux/x86_64"]`): build `moq-metrics` with `snek prove --o3 metrics_server`, verify its foreign axioms against the reviewed ceiling in `tests/crates.mjs`, run `tests/metrics_server.rs`, `tests/metrics_server.mjs`, `tests/metrics_server/objects.sh` (confined disk + `strace` EIO/ENOSPC fault injection + pins), and `node tests/metrics_server/large-promql.mjs` (2.6M-sample PromQL scale check, against an `--o3` build of the test fixture so that it measures optimized code).
  - `[tests.fuzz-deep]` (`tier = "nightly"`, `platforms = ["linux/aarch64"]`, `cache = false`): run every suite with a `METRICS_FUZZ_SCALE` chosen from measured time to fit the job (block footers/pages, wire/prom/otlp/promql/query/ring/live/alert/serve/store/server_core) and deep `metrics_compact` and `metrics_store/pair.rs` crash/HA simulations at `-C opt-level=1`.
  - `[tests.soak]` (`tier = "nightly"`, `platforms = ["linux/x86_64"]`, `cache = false`): run `just soak 300` (5-minute 100,000 samples/s ingest + HTTPS queries + compaction + `SIGKILL` recovery with zero lost acknowledged ticks).
  - Set `cpus` and `memory` on each new task per `kixel-ai/quest` `docs/gate.md`.
- **Add `.github/workflows/nightly.yml`:**
  - Trigger on daily `schedule` (e.g., `cron: "0 7 * * *"`) and `workflow_dispatch` (accepting `only` / `all` inputs matching `kixel-ai/quest/.github/workflows/batch.yml`).
  - Call `kixel-ai/quest/.github/workflows/batch.yml@<pinned-sha>` with stable suite IDs (`["linux-arm64", "linux-x86-64", "macos-arm64"]`) so unchanged `main` heads self-cancel without wasting compute and `promote.yml` can attach directly later.
  - Run `linux-arm64` (`[self-hosted, public-async-arm64]`) and `linux-x86-64` (`[self-hosted, public-async]` x86-64) with `nix develop --command quest test --tier release-gate --all` + `--tier nightly --all`, and `macos-arm64` (`macos-15` via `kixel-ai/quest/.github/actions/setup-nix`) running `quest test --tier release-gate --all` (the SDK only: no other release-gate task lists macOS).
  - Report each job to `https://kixel.quest` via `quest ci post` (using OIDC on trusted `main` runs, matching `docs/github-actions.md`).
  - Ensure `actionlint` and `zizmor --offline .github/workflows` (`[tests.workflows]`) pass cleanly with pinned SHAs and least-privilege permissions.
- **Follow-up after landing on `main`:**
  - [dotfiles#2319](https://github.com/kixel-ai/dotfiles/issues/2319) admits the workflow in `ci-runner-groups.toml` and adds the ARM64 async slot that `moq-dev` lacks. It can only follow this quest, since admitting a path that isn't on `main` breaks the reconciler. Then verify a green `workflow_dispatch` run on `main` (which unblocks [Trim main merge queue and move --o3, fault injection, and non-SDK wasm32 parity to release-gate](/quest/m3/ci-trim-main-merge-queue.md)).
- **Verification:**
  - Pass `nix develop .#check --command just check` (including `[tests.workflows]` and `tests/crates.mjs --self-test`).
  - Run `quest test --tier release-gate --json --os linux --os macos` and `quest test --tier nightly --json --os linux` to confirm task selection and platform routing, and locally exercise `test-wasm-parity`, `test-server-o3`, and `fuzz-deep` (with a small `METRICS_FUZZ_SCALE` if needed) via `quest test --only`.

## Required

- [Speed up main crate tests with -O1, shared dep builds, and a single-build SDK](/quest/m3/ci-fast-main-crate-tests.md) - adds the `METRICS_FUZZ_SCALE` and `-O1` builds that `fuzz-deep` runs

## Related

- [Canonicalize crate deps order and tighten quest.toml gate reservations](/quest/m3/ci-canonical-deps-and-gate-reservations.md) - eliminates duplicate proof steps in nightly `prove`
- [Trim main merge queue and move --o3, fault injection, and non-SDK wasm32 parity to release-gate](/quest/m3/ci-trim-main-merge-queue.md) - switches `main` to fast contracts once `nightly.yml` is live

## Hosts

- linux - verifies `quest test --only` on Linux ARM64/x86-64 tasks and workflow linters
- x86_64 - verifies `test-server-o3` and `soak`
