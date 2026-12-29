# [S] Diff-scope just ci and merge queue, add timeout and telemetry, and drop outer quest gate

## Goal

Eliminate redundant CI work on docs-only and single-crate PRs, prevent a hung merge-queue build from wedging the `public-linux-arm64` runner for 6 hours, report merge-queue telemetry to Kixel Quest, and stop wrapping `just ci` in an outer `quest gate` that bypasses `quest test`'s per-task CPU/RAM admission control.

Non-goals: granting `id-token: write` on the candidate build job before the `quest-queue/*/candidate` ruleset exists (`/quest/m0/queue-task-cache-publishing.md`), or splitting per-crate tasks in `quest.toml` (`/quest/m0/parameterized-justfile-and-snek-issues.md`).

## Plan

- **Diff-scoped `just ci` and merge-queue `check-picks`:**
  - Update `.github/workflows/queue-build.yml` to pass `check-picks: "true"` to `kixel-ai/quest/.github/actions/queue-run` and grant `pull-requests: read` in both `.github/workflows/queue.yml` and `.github/workflows/queue-build.yml`, so `QUEST_LAND_BASE` is exported and `quest check` validates each squashed pick.
  - Drop hardcoded `--all` from `justfile`'s `ci` recipe (`quest test --tier gate "$@"`) so both local `just ci` and the merge queue run only tasks affected by the diff (skipping `published`, `prove`, and `test` on docs/quest-only PRs, which were 38% of recent PRs), while keeping `--all` available as an explicit argument (`just ci --all`).
- **Queue timeout and separate CI telemetry job:**
  - Set `timeout-minutes: 60` on the `build` job in `.github/workflows/queue-build.yml` (replacing GitHub Actions' 360-minute default).
  - Add a separate `post` job (`needs: build`, `if: always()`, `runs-on: ubuntu-latest`, `permissions: { actions: read, id-token: write }`) matching Quest's documented `queue-build.yml` pattern to post build duration and status via `quest ci post` without exposing OIDC tokens to candidate code.
- **Remove nested outer `quest gate` wrapper around `just ci`:**
  - Update `CONTRIBUTING.md` (and propose the matching 1-line `AGENTS.md` edit for maintainer approval on pick) from `nix develop --command quest gate just ci` to `nix develop --command just ci`, matching `.github/workflows/queue-build.yml`. `quest test` already gates each task individually, whereas an outer `quest gate` holds a 4-CPU / 4-GiB slot during fast/network checks and causes nested per-task gates inside `quest test` to run immediately without admission checks. Keep `quest gate` on standalone `snek prove --write ...` commands.
- **Verification:**
  - Run `quest check` and `quest test --tier gate --tag check` (`format` + `workflows`: `actionlint` and `zizmor --offline .github/workflows`).
  - Confirm `just ci` on a docs-only diff runs only affected checks and `just ci --all` still runs the full gate tier.

## Related

- [Split per-crate parallel test/prove tasks, isolate .tmp paths, and file upstream snek issues](/quest/m0/parameterized-justfile-and-snek-issues.md) - multiplies the benefit of diff-scoping by narrowing `quest.toml` task `paths` per crate
- [Enable remote task-cache publishing on merge-queue builds](/quest/m0/queue-task-cache-publishing.md) - follow-up once the `quest-queue/*/candidate` ruleset is configured
- [Cache Nix devShells and split a lightweight check shell](/quest/m0/nix-devshell-caching-and-split.md) - avoids full shell builds on docs-only CI runs
