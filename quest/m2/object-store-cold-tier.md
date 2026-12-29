# [M] Cold object-store tier, micro-block recovery, and 3-tier range stitching (metrics_store)

## Goal

Ship `rattle/metrics_store`: the proven sans-IO storage coordinator and small audited I/O adapter that pairs frequent sealed Tier 2 micro-blocks (replacing a custom WAL format, with an optional raw length-prefixed `metrics_wire` v3 frame append log only if <10s single-node crash recovery is enabled) with Tier 2 local NVMe blocks and Tier 3 immutable object-store blocks (`<tenant_scope>/<res>/<start_ms>-<end_ms>-<block_hash>.blk` on S3/B2/R2), and implements a unified range query executor that selects optimal rollup resolution, merges monoid rollup blocks, and stitches Tier 3 → Tier 2 → Tier 1 (`metrics_live`) with zero gaps or double-counted boundary points.

Non-goals: MoQ track serving (`/quest/m3/moq-query-tracks.md`), HTTP API routing (`/quest/m3/native-server-and-http.md`), or a bespoke WAL binary format separate from `metrics_block` / `metrics_wire`.

## Plan

- **Micro-block durability & crash recovery (`rattle/metrics_store/src/durable.rt`):**
  - Flush sealed immutable Tier 2 micro-blocks directly from `metrics_ring` on a short cadence (default 10–30s) via atomic rename + directory `fsync` — making blocks themselves the primary durability unit (appropriate for observability-only telemetry backed by dual-push active/active HA, with zero separate WAL parser/truncation state machine).
  - Where an operator enables sub-10s single-node crash recovery, optionally append raw length-prefixed, checksummed `metrics_wire` v3 frames (reusing `metrics_wire::Batch::decode` with zero bespoke WAL format) and unlink each segment once its micro-block is atomically persisted; fail loud on corrupted frames past a valid tail truncation boundary.
- **Tier 3 cold object-store layout (`rattle/metrics_store/src/cold.rt`):**
  - Partition blocks strictly by top-level tenant/scope bucket (`<tenant_scope>/<res>/<start_ms_19d>-<end_ms_19d>-<block_hash>.blk`, zero-padded 19-digit millisecond prefixes matching `moq-archive` so sorted object listings answer time-range discovery without a separate metadata DB, and deleting a tenant/scope removes only its own prefix with zero shared-block scrubbing).
  - Maintain a bounded local LRU disk cache for hot Tier 3 range reads and honor conditional create (`If-None-Match: *`) where supported.
- **Unified 3-tier range reader & live handoff (`rattle/metrics_store/src/query.rt`):**
  - Given a canonical `metrics_query` v2 `Plan` over `Time(start..end)`:
    1. **Exact resolution selection:** choose the coarsest retained resolution `R` that **evenly divides both `step` and `rate_window`** (with `rate_window >= R` whenever a windowed rate/increase is requested). If no coarser rollup evenly divides both (e.g. `rate(10s) | every 1m`, or `every 90s`), fall back to `raw`, or return an explicit `ResolutionUnavailable` error if `raw` retention has already expired for part of the requested range (never silently substituting a 1m average for a 10s rate). For the recent uncompacted tail where `1m`/`1h` rollup blocks have not yet closed, transparently scan raw blocks.
    2. Stream block ranges from Tier 3 (object store) → Tier 2 (local LSM) → Tier 1 (`metrics_ring`), combining overlapping rollup blocks via the commutative rollup monoid (no `generation` precedence state), deduplicating overlapping raw metric boundaries by `(series, ts_ms)` and structured events strictly by `(scope, emitter_id, seq)`, and advancing a monotonic watermark `handoff_ms`.
    3. For open-ended queries (`end = None`), attach a `metrics_live` incremental view starting strictly past `handoff_ms` so the caller receives a single unbroken, strictly monotonic stream of frames from history into 1s live updates.
- **Proofs & verification:**
  - Prove `#![never_panics]` on the sans-IO micro-block recovery coordinator, optional frame-log tail scanner, cold key/listing index, resolution selector (`R | step && R | window`), and boundary watermark state machine (no duplicate or skipped boundary timestamps across Tier 3 → Tier 2 → Tier 1 handoff, and no dropped same-ms events).
  - Integration-test kill-9 crash recovery (both micro-block-only and optional raw-frame-log modes), S3/B2 mock object-store round-trips, per-scope prefix deletion, `rate(10s) | every 1m` resolution fallback/error behavior, monoid late-rollup reads, and seamless history-to-live range stitching against an in-memory reference oracle.

## Required

- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - live tail handoff target
- [LSM compaction, retention pruning, and automatic 1m/1h rollups (metrics_compact)](/quest/m2/compaction-and-rollups.md) - produces compacted Tier 2/Tier 3 blocks and rollups

## Related

- [Serve canonical live+historical queries over Service::Moq timed tracks](/quest/m3/moq-query-tracks.md) - maps the stitched frame stream onto timed MoQ groups

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
