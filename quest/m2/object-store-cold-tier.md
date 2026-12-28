# [M] Cold object-store tier, WAL recovery, and 3-tier range stitching (metrics_store)

## Goal

Ship `rattle/metrics_store`: the proven sans-IO storage coordinator and small audited I/O adapter that pairs a local WAL (crash-safe hot-ring recovery) with Tier 2 local NVMe blocks and Tier 3 immutable object-store blocks (`<scope>/<res>/<start_ms>-<end_ms>-<id>.blk` on S3/B2/R2), and implements a unified range query executor that selects optimal rollup resolution and stitches Tier 3 → Tier 2 → Tier 1 (`metrics_live`) with zero gaps or double-counted boundary points.

Non-goals: MoQ track serving (`/quest/m3/moq-query-tracks.md`) or HTTP API routing (`/quest/m3/native-server-and-http.md`).

## Plan

- **WAL & crash recovery (`rattle/metrics_store/src/wal.rt`):**
  - Append decoded `metrics_wire` batches to segmented, checksummed local WAL files ahead of acknowledging durable writes; truncate WAL segments only after their time range is safely flushed to a Tier 2 immutable block.
  - Replay WAL segments on startup into `metrics_ring` in deterministic order, failing loud on corrupted frames past a valid tail truncation boundary.
- **Tier 3 cold object-store layout (`rattle/metrics_store/src/cold.rt`):**
  - Partition blocks strictly by top-level tenant/scope bucket (`<tenant_scope>/<res>/<start_ms_19d>-<end_ms_19d>-<gen>-<block_hash>.blk`, zero-padded 19-digit millisecond prefixes matching `moq-archive` so sorted object listings answer time-range discovery without a separate metadata DB, and deleting a tenant/scope removes only its own prefix with zero shared-block scrubbing).
  - Maintain a bounded local LRU disk cache for hot Tier 3 range reads and honor conditional create (`If-None-Match: *`) where supported.
- **Unified 3-tier range reader & live handoff (`rattle/metrics_store/src/query.rt`):**
  - Given a canonical `metrics_query::Plan` over `Time(start..end)`:
    1. **Exact resolution selection:** choose the coarsest retained resolution `R` that **evenly divides both `step` and `rate_window`** (with `rate_window >= R` whenever a windowed rate/increase is requested). If no coarser rollup evenly divides both (e.g. `rate(10s) | every 1m`, or `every 90s`), fall back to `raw`, or return an explicit `ResolutionUnavailable` error if `raw` retention has already expired for part of the requested range (never silently substituting a 1m average for a 10s rate). For the recent uncompacted tail where `1m`/`1h` rollup blocks have not yet closed, transparently scan raw blocks.
    2. Stream block ranges from Tier 3 (object store) → Tier 2 (local LSM) → Tier 1 (`metrics_ring`), respecting rollup `generation` ordering, deduplicating overlapping metric boundaries by `(series, ts_ms)` and structured events strictly by `(scope, emitter_id, seq)`, and advancing a monotonic watermark `handoff_ms`.
    3. For open-ended queries (`end = None`), attach a `metrics_live` incremental view starting strictly past `handoff_ms` so the caller receives a single unbroken, strictly monotonic stream of frames from history into 1s live updates.
- **Proofs & verification:**
  - Prove `#![never_panics]` on the sans-IO WAL parser, cold key/listing index, resolution selector (`R | step && R | window`), and boundary watermark state machine (no duplicate or skipped boundary timestamps across Tier 3 → Tier 2 → Tier 1 handoff, and no dropped same-ms events).
  - Integration-test kill-9 crash recovery, S3/B2 mock object-store round-trips, per-scope prefix deletion, `rate(10s) | every 1m` resolution fallback/error behavior, and seamless history-to-live range stitching against an in-memory reference oracle.

## Required

- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - live tail handoff target
- [LSM compaction, retention pruning, and automatic 1m/1h rollups (metrics_compact)](/quest/m2/compaction-and-rollups.md) - produces compacted Tier 2/Tier 3 blocks and rollups

## Related

- [Serve canonical live+historical queries over Service::Moq timed tracks](/quest/m3/moq-query-tracks.md) - maps the stitched frame stream onto timed MoQ groups

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
