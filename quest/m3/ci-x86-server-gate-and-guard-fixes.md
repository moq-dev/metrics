# [S] Gate x86-64 test-server in the merge queue

## Goal

The merge queue builds and tests the x86-64 Linux `moq-metrics` binary (`metrics_server`) before a change lands. Today it runs only ARM64, so it skips `test-server`, and PRs that reach `metrics_server` run it on x86-64 by hand.

Non-goals: porting `metrics_server` to ARM64 (pending Rattle's ARM64 native backend), or changing its runtime behavior.

## Plan

The job is written and reviewed on the branch [`ci/x86-64-queue-job`](https://github.com/moq-dev/metrics/tree/ci/x86-64-queue-job), split from [#125](https://github.com/moq-dev/metrics/pull/125). It has never run, since the queue calls the workflow at `main`.

- Take from the branch `.github/workflows/queue-build.yml`, `.github/workflows/queue.yml` and `.github/actionlint.yaml`:
  - `Linux ARM64` is today's job. `Linux x86-64` runs `just ci --fail-fast --tag x86_64` on `[self-hosted, public]`.
  - `Queue / Check` stays the only required check and runs only once both pass. It must not fail itself, since the queue retries an infrastructure failure only if each failed job had one.
- Tag `test-server` with `x86_64` in `quest.toml`. In `tests/crates.mjs` replace `NOT_QUEUED` with the branch's rule: a gate task runs on ARM64, or on x86-64 with the tag.
- Update what says that the queue skips the server: `CONTRIBUTING.md` and `rattle/metrics_server/README.md`.
- Before landing, see `test-server` pass on that runner. After it, see the next candidate run both jobs.

## Waiting

- kixel-ai/dotfiles: [#2255](https://github.com/kixel-ai/dotfiles/pull/2255) is merged, and the live x86-64 `public` runner group admits `moq-dev/metrics/.github/workflows/queue-build.yml@refs/heads/main`. Landing the job first would block every later candidate. The guests need no change: they allow Landlock.

## Hosts

- x86_64 - verifies `test-server` execution
