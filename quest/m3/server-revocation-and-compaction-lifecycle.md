# [M] Enforce 1s revocation on in-flight uploads and fix compaction race, health faults, and Linux directory portability

## Goal

Close lifecycle, revocation, health-reporting, and filesystem-portability bugs in `metrics_server` and `metrics_store`:

- Enforce the documented 1-second credential revocation SLA on in-flight `/v1/ingest` body uploads so a revoked or rotated push credential cannot hold `writes.bodies` quota for up to 10 seconds.
- Distinguish benign `verify()` → `delete()` pin/clock races in `Compaction::expire` from genuine store faults so normal concurrent query + compaction load never pollutes `/health` or drops the tenant's cached `Compactor`.
- Track active `/health` faults per origin (`append`, `flush`, `retire`, `compaction`) with a monotonic fault counter so recovered origins clear without hiding another origin's active fault.
- Support `DT_UNKNOWN` filesystems (`fstatat` fallback) and architecture-independent stat handling in `metrics_server/src/sys.rt`, clean up dead `Compactor` APIs and unpruned `Compactor.deferred` entries, and tighten excess `metrics_server/specs/Allows.antt` permissions.

Non-goals: rewriting `expire()` off-lock or retiring local whole-block caching ([Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md)), or adding streaming compaction ([Stream compaction without re-sorting and parallelize page compression](/quest/m3/perf-streaming-compaction.md)).

## Plan

Decided 2027-01-02 (`Orchestrator:`, `claude-opus-5-6` advice):
- ✅ **Return a typed "needs verification" outcome from `Compactor::expired` (no retry loop) and track active `/health` faults per origin plus a monotonic fault counter:** Freezing the clock and pins cannot prevent a new pin from turning an expiring block into an unverified witness; returning e.g. `Expiry::Unverified` deletes nothing, keeps the `Compactor` (whose verified flags persist for the next round), and finishes the round `Ok`, keeping `StoreError::Invalid` strictly for real corruption/bugs. Splitting `held.error` by origin prevents a clean compaction round from masking a flush fault, while a monotonic fault counter preserves visibility of transient errors alongside `status: "halted"` (rejected: leaving real I/O faults permanently sticky on `/health` until restart; adding an inner retry loop in `Compaction::expire`).

- **1. 1-second revocation on in-flight `/v1/ingest` uploads (`rattle/metrics_server/src/serve.rt:330-367, 411-424, 578-590`):**
  - Head-first `/v1/ingest` admission sets `self.upload_revision` and `self.ingest_reserved` without setting `self.permit`, so `auth.json` reloads never wake or abort stalled uploads (`Worker::work` and `Connection::go_on` only inspect `connection.permit`).
  - In `Worker::work`, also schedule any connection with `connection.ingest_reserved != 0 && Some(connection.upload_revision) != current`.
  - In `Connection::go_on`, immediately abort such connections: release `Reservation::Upload(self.ingest_reserved)`, clear `ingest_reserved`, call `refuse_head`, set `keeps = false`, and reply `503 credentials_changed` (matching `Permit` revocation).
  - Add an HTTPS integration regression test in `tests/metrics_server/`: open stalled 1 MiB uploads filling a tenant's `writes.bodies` lane, revoke the token in `auth.json`, and verify the quota releases within the 1s revocation window so the replacement token succeeds immediately.
- **2. Typed compaction verification race & `Compactor` cleanup (`rattle/metrics_store/src/compact.rt:70,102,319`, `rattle/metrics_server/src/compaction.rt:33-38,134-182`):**
  - Add a typed unverified-candidate outcome (e.g. `Expiry::Unverified`) to `Compactor::expired` when a newly eligible candidate or witness has not yet been verified, rather than returning `StoreError::Invalid`.
  - In `compaction::delete` / `expire`, on `Unverified`, delete nothing, preserve `compactor` (so already-verified flags carry into the next round), and return `Ok(())` without setting a health fault.
  - Prune deleted block hashes from `Compactor.deferred` in `Compactor::forget` (`compact.rt:319`), and delete zero-caller `Compactor::of_cached_directory` and `Compactor::add_cached` (plus their `snek.toml` / `Allows.antt` entries).
  - Add a deterministic regression test simulating a reader unpin / clock tick between `verify()` and `delete()`, verifying `/health` stays clean and the next round deletes the expired block without rebuilding `Compactor`.
- **3. Per-origin `/health` fault state & monotonic fault counter (`rattle/metrics_server/src/store.rt`, `rattle/metrics_server_core/src/health.rt`):**
  - Replace single write-only `held.error` with per-origin active fault slots (`append`, `flush`, `retire`, `compaction`), clearing an origin's slot only when that origin completes a clean cycle (for compaction, a full round across all tenants with zero tenant faults) while keeping `Engine::is_halted` reported as `status: "halted"`.
  - Add a monotonic `faults` counter to the health snapshot so transient faults remain observable after recovery.
- **4. Linux directory & stat portability (`rattle/metrics_server/src/{sys,disk,store}.rt`):**
  - In `Directory::list`, fall back to `fstatat(..., AT_SYMLINK_NOFOLLOW)` whenever `getdents64` returns `d_type == DT_UNKNOWN` (0), so `Objects::tenants()`, `Objects::open()`, and `Store::recover()` work on XFS (`ftype=0`), FUSE, and overlay filesystems.
  - Replace hardcoded x86-64 `struct stat` byte offsets (`sys.rt:185-189`) with arch-independent `statx` (or explicit `cfg`-guarded layout verified by test).
- **5. Trim excess `metrics_server` `Allows.antt` entries (`rattle/metrics_server/specs/Allows.antt:106,117,165,168`, `tests/crates.mjs:20`):**
  - Replace module-level `("zstd", fallible_allocations)` with function-level entries for `compress`, `decompress`, and `decompress_bounded`, and remove `"zstd"` from `OS_FACING.metrics_server.modules` in `tests/crates.mjs`.
  - Remove unused `"epoll_wait"` from `serve::ingest` and `jobs::run` `calls_named`, and remove zero-allocation `jobs::position` from `fallible_allocations`.
- **6. Verification:**
  - Regenerate affected MIR (`snek prove --write --affected metrics_store`, `metrics_server_core`, `metrics_server`), upload missing packages (`snek upload`), and pass `nix develop --command just ci`.

## Related

- [Eliminate per-page and per-request zstd and SHA-256 buffer churn](/quest/m3/perf-zstd-and-http-ingest-scratch.md) - also touches the `/v1/ingest` upload path
- [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) - rewrites `expire()` off-lock
- [Stream compaction without re-sorting and parallelize page compression](/quest/m3/perf-streaming-compaction.md) - also touches `metrics_store/src/compact.rt`

## Hosts

- linux - Rattle proving, MIR regeneration, and native server tests run on Linux
- x86_64 - native `moq-metrics` executable targets x86-64 Linux
