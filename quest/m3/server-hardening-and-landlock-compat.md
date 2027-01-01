# [M] Fix metrics_server NTP clock-jump wedge, Landlock <6.12 fallback, lock/buffer bounds, and sleep tests

## Goal

Fix the verified operational, security, concurrency, and test-reliability defects in `rattle/metrics_server` and `rattle/metrics_server_core` before adding Tier 3 S3 storage, `moq-auth` tokens, or ingest routes: recover ingest and queries cleanly from bounded NTP wall-clock steps without ever letting an unconfirmed clock expire stored blocks, negotiate Landlock ABI v4–v6 cleanly (requiring ABI v4 / Linux 6.7+ by default so TCP confinement stays enforced, with explicit opt-in for older kernels), remove synchronous query stalls and unleveled coarse locking on `epoll` workers, cap aggregate response-buffer memory, and eliminate remaining wall-clock `sleep()` assertions in `tests/metrics_server.mjs`.

Non-goals: implementing S3/Tier 3 object storage or `moq-auth` JWTs (tracked in [Object storage and moq-auth tokens for moq-metrics](/quest/m3/server-tier3-and-auth.md)), or mounting HTTP/MoQ ingest routes (tracked in [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) and [Mount Service::Moq query tracks on moq-metrics and relay fan-out soak](/quest/m3/moq-query-tracks.md)).

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Bounded NTP re-anchor for ingest/queries only, keeping compaction expiration blocked:** After an unconfirmed `CLOCK_REALTIME` step (`Verdict::Unconfirmed`), flush pending ring data under the old believed clock and allow bounded re-anchoring for ingest and queries after `N` consecutive steady readings — but refuse large forward re-anchors and keep destructive block expiration (`compaction.rt:expire`) and compaction retention pruning blocked until an operator or independent clock confirmation/restart clears the unconfirmed jump, so a bad but stable forward NTP jump (e.g. +2 years) can never wipe stored history (rejected: keeping permanent `Gate::Unconfirmed` 503 wedge on every >10s NTP step; letting auto-reanchor unlock `expire`).
- ✅ **Require Landlock ABI v4 (Linux 6.7+) by default, with explicit opt-in for older kernels:** Landlock TCP blocking (`handled_access_net`) requires ABI v4 (Linux 6.7+, covering Ubuntu 24.04 LTS 6.8), and signal/abstract-socket scoping (`scoped`) requires ABI v6 (Linux 6.12+). Negotiate ABI v4–v6 by default (masking both `handled_*` and `allow` rule rights cleanly and logging when ABI v6 `scoped` is unavailable on 6.7–6.11), and allow kernels below ABI v4 (such as Debian 12 / AL2023 on 6.1) only behind an explicit operator opt-in flag that logs the missing TCP/scope confinement and refuses Tier-3 single-port confinement claims (rejected: silently masking `handled_access_net` to 0 on Linux 6.1; keeping a hard Linux 6.12+ requirement).

- **Fix permanent NTP wall-clock jump wedge without risking retention deletion (`rattle/metrics_server_core/src/{clock,engine}.rt`, `rattle/metrics_server/src/{upkeep,compaction}.rt`):**
  - Currently, any single `CLOCK_REALTIME` step exceeding `max_drift_ms` (10s default) transitions `Engine::gate` to `Gate::Unconfirmed` and never calls `Clock::believe` again (`clock.rt:44-54`, `engine.rt:115-146`), permanently returning HTTP 503 and refusing all ingest until process restart.
  - Implement a fail-safe re-anchor protocol: on `Verdict::Unconfirmed`, flush all pending ring data under the old believed clock, refuse large forward re-anchors above a bounded threshold, and after `N` consecutive steady readings where `CLOCK_REALTIME` and `CLOCK_BOOTTIME` agree on the new offset within `max_drift_ms`, re-anchor `clock.last` for ingest and queries — while setting a sticky unconfirmed-jump latch that keeps `compaction.rt:expire` (and retention-driven `plan`) blocked until an operator or independent source confirms the clock / restarts the server.
  - Update `rattle/metrics_server/README.md` to document the exact ingest/query re-anchor vs retention-freeze clock-jump contract, and fix the asymmetric spec in `rattle/metrics_server_core/specs/Lib.antt:25-28` (`Agrees`) to prove **both** upper and lower drift bounds (`expected ≤ now.wall_ms + clock.max_drift_ms` as well as `now.wall_ms ≤ expected + clock.max_drift_ms`).
- **Negotiate Landlock ABI v4–v6 cleanly (`rattle/metrics_server/src/confine.rt`, `rattle/metrics_server/README.md`):**
  - Query kernel Landlock ABI version via `landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION)` instead of hard-coding ABI v6 (`confine.rt:27-37`).
  - Require at least ABI v4 (Linux 6.7+) by default so `handled_access_net` TCP confinement is never silently dropped; mask **both** `handled_*` ruleset sets and per-path `allow` rule rights cleanly for the negotiated ABI (logging if ABI v6 `scoped` is unavailable on 6.7–6.11).
  - Support Linux 5.13–6.6 (ABI v1–v3, e.g., Debian 12 / AL2023) only when the operator passes an explicit opt-in flag (e.g. `--allow-unconfined-net`) that logs the exact missing TCP/scope protections; still fail closed if Landlock is unavailable. Update `rattle/metrics_server/README.md` to state the exact ABI v4/v6 confinement guarantees honestly.
- **Fix concurrency, lock leveling, memory amplification, and cleanup (`rattle/metrics_server/`, `rattle/metrics_server_core/`):**
  - Stop executing blocking range queries synchronously on the `epoll` worker threads (`serve.rt:213-228`) and stop taking exclusive `RwLock<Held>` across flushes and every single block/page read (`store.rt:176-286`).
  - Level `Store::held` (`store.rt:80`) above level 0 so lock ordering across `Store::held`, `Store::cache`, and `Shared::auth` is MIR-proven deadlock-free (`proofs/Invariants.antt`).
  - Replace the per-connection `MAX_ANSWER = 64 MiB` × 4,096 worst-case (256 GiB) buffering (`answer.rt:15`, `serve.rt:129-135,172`) with a strict aggregate in-flight response-buffer budget (plus bounded OpenSSL `BIO_s_mem` backpressure in `seam.c:218`).
  - Eliminate redundant double `parse_authorized` per HTTP request (`http.rt:145-148`, `question.rt:80`), remove the unused `"metrics_serve"` dependency from `rattle/metrics_server/snek.toml:11` (until `m3/moq-query-tracks.md` wires it), and replace infallible `allocations` on `serve::impl-Shared::{auth,replace_auth}` (`rattle/metrics_server/specs/Allows.antt:94-95`) with fallible allocations.
- **Eliminate remaining `sleep()` flakes in `tests/metrics_server.mjs`:**
  - Replace the 3 remaining hardcoded wall-clock `sleep()` assertions (`tests/metrics_server.mjs:255,272-274,281,292,326`) with tick-driven `until(...)` checks matching `#115`.
- **Verification:**
  - Add deterministic unit/integration tests for NTP forward/backward wall-clock step recovery (confirming flush-before-reanchor, bounded ingest/query recovery, and explicitly proving a +2-year stable wrong clock deletes **zero** stored blocks in `compaction.rt:expire`), Landlock ABI v4–v6 negotiation and explicit opt-in gating for < v4, aggregate response-buffer capping under slow readers, and non-blocking concurrent queries.
  - Regenerate and publish MIR for `metrics_server_core` and `metrics_server`; pass `nix develop --command just ci` on x86-64 Linux.

## Hosts

- linux - native Rattle server binary, MIR regeneration, and Landlock tests require Linux
- x86_64 - native executable backend targets x86-64 Linux
