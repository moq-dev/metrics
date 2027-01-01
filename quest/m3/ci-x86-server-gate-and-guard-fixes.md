# [S] Gate x86-64 test-server in merge queue and close crates.mjs/quest.toml guard gaps

## Goal

Close the CI blind spot where the merge queue never compiles or tests the x86-64 Linux `moq-metrics` binary (`metrics_server`), and fix the verified mechanical guard, path-closure, and workspace-mutation bugs in `tests/crates.mjs`, `quest.toml`, and `justfile`.

Non-goals: porting `metrics_server` to ARM64 (pending Rattle ARM64 native backend), or refactoring `metrics_server` runtime behavior (tracked in [Fix metrics_server NTP clock-jump wedge, Landlock <6.12 fallback, lock/buffer bounds, and sleep tests](/quest/m3/server-hardening-and-landlock-compat.md)).

## Plan

- **Gate x86-64 `test-server` in the merge queue (`.github/workflows/queue-build.yml`, `.github/workflows/queue.yml`):**
  - Currently `.github/workflows/queue-build.yml:17` runs only on `[self-hosted, public-linux-arm64]`, while `[tests.test-server]` in `quest.toml:416-420` sets `platforms = ["linux/x86_64"]`, so `seam.c`, `image.sh`, `snek prove --o3 metrics_server`, and `tests/metrics_server.{rs,mjs}` never run on merge candidates.
  - Check `repo-settings` / `HOSTS.md` runner rules and add an x86-64 Linux queue job (e.g., running `nix develop .#check --command just ci --fail-fast` or specifically gating `test-server` on an authorized x86-64 runner) and ensure `.github/workflows/queue.yml` reports combined status cleanly. (If adding a runner label requires a dotfiles `repo-settings` change first, file/coordinate that cleanly.)
- **Fix `quest.toml` path closure and `justfile` workspace hygiene:**
  - Add missing `rattle/metrics_wire/**` to `[tests.test-promql]` (`quest.toml:194-213`), which compiles `others=(metrics_otlp metrics_ring)` in `justfile:85`.
  - Stop `just test-crate metrics_sdk` (`justfile:98-112`) from running `snek js --size` twice and silently overwriting git-tracked `js/metrics/generated/`; instead emit to `.tmp/crates/metrics_sdk/wasm32` and diff-check freshness against `js/metrics/generated/` (keeping an explicit regen recipe for intentional updates).
  - Align `test-server` flags (`quest.toml:441` passes `--native-only`, which `justfile:66-76` ignores) and reconcile `flake.nix` / `dev_shell` consistency across `quest.toml` tasks.
- **Close mechanical guard loopholes in `tests/crates.mjs`:**
  - Parse `justfile`'s `others=(...)` in `gateProblems` (`tests/crates.mjs:89-103`) so extra test-time crate dependencies are mechanically checked in `quest.toml`.
  - Tighten `osProblems` (`tests/crates.mjs:214-222`): validate allowance kinds (reject unreviewed infallible `allocations` / wildcard creep), require explicit coverage for `main.rt`, and verify OS-facing binaries invoke Landlock (matching `rattle/AGENTS.md:5`).
  - Expand `rattle/*/src/*.rt` globs (`tests/crates.mjs:25`, `quest.toml:54`) to recursive `rattle/*/src/**/*.rt` so nested modules cannot bypass guards.
  - Cross-check `snek.toml` `[foreign]` entries against `WITH_NATIVE_FFI` in `ffiProblems` (`tests/crates.mjs:192-207`) and `interpreted = [...]` against `mir/cases.txt` in `casesProblems` (`tests/crates.mjs:136-150`).
  - Stop requiring dummy 1-line `tests/<suite>.mjs` stubs for `--native-only` crates (`tests/crates.mjs:96`).
- **Verification:**
  - Expand `tests/crates.mjs --self-test` with negative-control cases for every new guard.
  - Pass `nix develop .#check --command just check` and `nix develop --command just ci` (and verify on x86-64 Linux that `test-server` runs cleanly without dirtying `js/metrics/generated/`).

## Related

- [Delete metrics_store_linux, deduplicate zstd FFI, and collapse tests/sim](/quest/m2/retire-store-linux-and-collapse-sim.md) - also edits `tests/crates.mjs` and `quest.toml` (removes `HOLDS_LOCKS`, `test-store-linux`, and `test-sim`)

## Hosts

- linux - verifies `just check`, `tests/crates.mjs --self-test`, and x86-64 `test-server` gating
- x86_64 - verifies `test-server` execution
