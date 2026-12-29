# [XS] Enable remote task-cache publishing on merge-queue builds

## Goal

Allow the protected merge-queue candidate build on `moq-dev/metrics` to publish verified `quest test` passes to `https://kixel.quest` (`[repo] task_cache = "public"`) so developer hosts and agents across Linux ARM64 reuse merge-queue passes instead of re-running identical checks.

Non-goals: adding `id-token: write` to untrusted PR workflows, or granting `id-token: write` to candidate code on a persistent runner.

## Plan

- **If the `public-linux-arm64` runner is ephemeral** and the `quest-queue/{main,nightly,stable}/candidate` ruleset is active:
  - Grant `id-token: write` on the `build` job call in `.github/workflows/queue.yml` and on `.github/workflows/queue-build.yml` so `quest test` uploads valid passes to Kixel Quest's public task cache.
  - Verify with `actionlint`, `zizmor --offline .github/workflows`, and a merge-queue run confirming remote pass uploads succeed.
- **If the `public-linux-arm64` runner is persistent across jobs:**
  - Do **not** grant `id-token: write` to candidate code (per Quest's CI security policy); either migrate the runner pool to ephemeral first or abandon this quest (`quest rm`) and rely on host-level `quest cache serve` instead.

## Waiting

- Maintainer (action): Add a GitHub repository ruleset on `moq-dev/metrics` restricting creation and updates of `quest-queue/main/candidate`, `quest-queue/nightly/candidate`, and `quest-queue/stable/candidate` to the merge queue and admins (verify via `gh api repos/moq-dev/metrics/rulesets`)
- Maintainer: Is the `public-linux-arm64` self-hosted runner ephemeral or persistent across jobs?
  - Ephemeral runner (Recommended if ephemeral) - grant `id-token: write` on the candidate build job once the ruleset is active
  - Persistent runner - drop this quest (or switch the runner to ephemeral first) and never expose OIDC to candidate code on a persistent host

## Required

- [Diff-scope just ci and merge queue, add timeout and telemetry, and drop outer quest gate](/quest/m0/ci-queue-diff-scoping-and-gating.md) - establishes the updated `queue.yml` and `queue-build.yml` permissions and `post` job structure
