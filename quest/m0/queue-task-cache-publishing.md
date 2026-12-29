# [XS] Enable remote task-cache publishing on merge-queue builds

## Goal

Allow the protected merge-queue candidate build on `moq-dev/metrics` to publish verified `quest test` passes to `https://kixel.quest` (`[repo] task_cache = "public"`) so developer hosts and agents across Linux ARM64 reuse merge-queue passes instead of re-running identical checks.

Non-goals: adding `id-token: write` to untrusted PR workflows or before the candidate branch ruleset is active.

## Plan

- Once the `quest-queue/{main,nightly,stable}/candidate` ruleset is active and the queue runner is confirmed ephemeral per Quest's CI security policy, grant `id-token: write` on the `build` job in `.github/workflows/queue.yml` and `.github/workflows/queue-build.yml` so `quest test` uploads valid passes to Kixel Quest's public task cache.
- Verify with `actionlint`, `zizmor --offline .github/workflows`, and a merge-queue run confirming remote pass uploads succeed.

## Waiting

- Maintainer (action): Add a GitHub repository ruleset on `moq-dev/metrics` restricting creation and updates of `quest-queue/main/candidate`, `quest-queue/nightly/candidate`, and `quest-queue/stable/candidate` to the merge queue and admins, and confirm the `public-linux-arm64` runner is ephemeral (verify via `gh api repos/moq-dev/metrics/rulesets`)

## Required

- [Diff-scope just ci and merge queue, add timeout and telemetry, and drop outer quest gate](/quest/m0/ci-queue-diff-scoping-and-gating.md) - establishes the updated `queue.yml` and `queue-build.yml` permissions and `post` job structure
