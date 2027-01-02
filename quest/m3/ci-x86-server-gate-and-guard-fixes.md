# [S] Gate x86-64 test-server in merge queue and close crates.mjs/quest.toml guard gaps

## Goal

Close the CI blind spot where the merge queue never compiles or tests the x86-64 Linux `moq-metrics` binary (`metrics_server`), and fix the verified mechanical guard, path-closure, and workspace-mutation bugs in `tests/crates.mjs`, `quest.toml`, and `justfile`.

Non-goals: porting `metrics_server` to ARM64 (pending Rattle ARM64 native backend), or refactoring `metrics_server` runtime behavior (tracked in [Fix metrics_server NTP clock-jump wedge, Landlock <6.12 fallback, lock/buffer bounds, and sleep tests](/quest/m3/server-hardening-and-landlock-compat.md)).

## Plan

Everything is built: the queue runs tasks tagged `x86_64` on `[self-hosted, public]` beside ARM64, `Queue / Check` needs both, and the guards are in `tests/crates.mjs`. The guards land first in [#125](https://github.com/moq-dev/metrics/pull/125), and this branch keeps the queue job until a runner takes it. The quest on `main` says what to take from here.

## Waiting

- kixel-ai/dotfiles: [#2255](https://github.com/kixel-ai/dotfiles/pull/2255) is merged, and the live x86-64 `public` runner group admits `moq-dev/metrics/.github/workflows/queue-build.yml@refs/heads/main`. Landing the job first would block every later candidate. The guests need no change: they allow Landlock.

## Hosts

- linux - verifies `just check`, `tests/crates.mjs --self-test`, and x86-64 `test-server` gating
- x86_64 - verifies `test-server` execution
