# [S] Gate x86-64 test-server in merge queue and close crates.mjs/quest.toml guard gaps

## Goal

Close the CI blind spot where the merge queue never compiles or tests the x86-64 Linux `moq-metrics` binary (`metrics_server`), and fix the verified mechanical guard, path-closure, and workspace-mutation bugs in `tests/crates.mjs`, `quest.toml`, and `justfile`.

Non-goals: porting `metrics_server` to ARM64 (pending Rattle ARM64 native backend), or refactoring `metrics_server` runtime behavior (tracked in [Fix metrics_server NTP clock-jump wedge, Landlock <6.12 fallback, lock/buffer bounds, and sleep tests](/quest/m3/server-hardening-and-landlock-compat.md)).

## Plan

Everything is built: the queue runs tasks tagged `x86_64` on `[self-hosted, public]` beside ARM64, `Queue / Check` needs both, and the guards are in `tests/crates.mjs`. Only the runner is missing. Delete this quest once it is ready.

## Waiting

- Maintainer: may metrics candidates use the x86-64 `public` runners, with Landlock allowed inside their guests? Landing this first would block every later candidate, as the group doesn't admit this repository and the server refuses to start without Landlock.
  - Land the guards now and the x86-64 job in its own PR (Recommended) - other quests get the guards today, and the job lands once one run of `test-server` has passed on that runner. The server stays ungated until then.
  - Change the runners first, then land all of this - one PR, but the guards wait for the runner. The organization's x86-64 `public` group has to admit `queue-build.yml` at `main`, and its guests have to allow `landlock_create_ruleset`, `landlock_add_rule` and `landlock_restrict_self`.

## Related

- [Delete metrics_store_linux, deduplicate zstd FFI, and collapse tests/sim](/quest/m2/retire-store-linux-and-collapse-sim.md) - also edits `tests/crates.mjs` and `quest.toml` (removes `HOLDS_LOCKS`, `test-store-linux`, and `test-sim`)

## Hosts

- linux - verifies `just check`, `tests/crates.mjs --self-test`, and x86-64 `test-server` gating
- x86_64 - verifies `test-server` execution
