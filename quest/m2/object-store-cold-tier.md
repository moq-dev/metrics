# [M] Cold object-store tier, micro-block recovery, and 3-tier range stitching (metrics_store)

## Goal

Ship `rattle/metrics_store`: the proven sans-IO storage coordinator and small audited I/O adapter that pairs frequent sealed Tier 2 micro-blocks (replacing a custom WAL format, with an optional raw length-prefixed `metrics_wire` v3 frame append log only if <10s single-node crash recovery is enabled) with Tier 2 local NVMe blocks and Tier 3 immutable object-store blocks (`<tenant_scope>/<res>/<start_ms>-<end_ms>-<block_hash>.blk` on S3/B2/R2), and implements a unified range query executor that selects optimal rollup resolution, merges monoid rollup blocks, and stitches Tier 3 → Tier 2 → Tier 1 (`metrics_live`) with zero gaps or double-counted boundary points.

Non-goals: MoQ track serving (`/quest/m3/moq-query-tracks.md`), HTTP API routing (`/quest/m3/native-server-and-http.md`), or a bespoke WAL binary format separate from `metrics_block` / `metrics_wire`.

## Plan

- **Micro-block durability, ACK semantics, & crash-safe startup (`rattle/metrics_store/src/durable.rt`):**
  - Flush sealed immutable Tier 2 micro-blocks directly from `metrics_ring` on a short cadence (default 10–30s) via atomic rename + directory `fsync`, persisting the applied `(emitter_id, run_id, batch_id)` dedup watermark checkpoint alongside each flush so restarted collectors never re-apply already-flushed retries.
  - **Explicit ACK / zero-loss durability modes:**
    - *Durable ACK mode (required for single-node zero-loss Delta `PUBLISH` promises):* append raw length-prefixed, checksummed `metrics_wire` v3 frames (reusing `metrics_wire::Batch::decode`, zero bespoke WAL binary format) and `fsync` before returning batch ACK, unlinking each segment once its micro-block and dedup checkpoint are atomically persisted; fail loud on corrupted frames past a valid tail truncation boundary.
    - *Micro-block-only HA mode:* omit the per-batch frame log when dual-push active/active HA is deployed and operators accept a bounded single-node `SIGKILL` loss of up to one unsealed 10–30s flush window (covered by the surviving HA peer).
  - **Zero-fake-spike startup seeding (strictly BEFORE frame-log replay):** on startup, first restore the persisted `(emitter_id, run_id, batch_id)` dedup watermark checkpoint, seed `HotRing`'s active cumulative `(last_val, start_ms)` state from the newest Tier 2 micro-blocks, and set `HotRing::forgotten_ms` to the recovery watermark timestamp — and **only then** replay any unlinked frame-log segments on top so pre-existing cumulative counters with known `start_ms` never record their entire lifetime value as a fake increase on deploy or crash recovery, and newer frame-log samples are never overwritten by older micro-block baselines.
  - **Direct-to-Tier-2 historical ingest (`ingest_historical`):** route authenticated out-of-window batches (`ts_ms < now_ms - ring.window_ms`, e.g. `/api/v1/import/prometheus` backfill or long-spooled `moq-metrics-agent` replays) straight into deduplicated Tier 2 immutable blocks and late delta-rollup emission rather than dropping them as `late_dropped` in `metrics_ring`. For cumulative series, compute historical increases strictly against neighboring stored snapshots (skipping intervals already covered by a later stored snapshot) and advance `HotRing`'s `(last_val, start_ms)` baseline whenever the historical samples are newer than the ring's current baseline so the next in-window sample does not double-count the replayed interval.
- **Tier 3 cold object-store layout (`rattle/metrics_store/src/cold.rt`):**
  - Partition blocks strictly by top-level tenant/scope bucket (`<tenant_scope>/<res>/<start_ms_19d>-<end_ms_19d>-<block_hash>.blk`, zero-padded 19-digit millisecond prefixes matching `moq-archive` so sorted object listings answer time-range discovery without a separate metadata DB, and deleting a tenant/scope removes only its own prefix with zero shared-block scrubbing).
  - Maintain a bounded local LRU disk cache for hot Tier 3 range reads and honor conditional create (`If-None-Match: *`) where supported.
- **Unified 3-tier range reader & live handoff (`rattle/metrics_store/src/query.rt`):**
  - Given a canonical `metrics_query` v2 `Plan` over `Time(start..end)`:
    1. **Exact resolution selection:** choose the coarsest retained resolution `R` that **evenly divides both `step` and `rate_window`** (with `rate_window >= R` whenever a windowed rate/increase is requested). If no coarser rollup evenly divides both (e.g. `rate(10s) | every 1m`, or `every 90s`), fall back to `raw`, or return an explicit `ResolutionUnavailable` error if `raw` retention has already expired for part of the requested range (never silently substituting a 1m average for a 10s rate). For the recent uncompacted tail where `1m`/`1h` rollup blocks have not yet closed, transparently scan raw blocks.
    2. **Atomic superseded-block filtering:** collect all `replaces` block hashes from visible compacted rollup block footers in the queried range and skip any input block whose hash is superseded before applying the commutative rollup monoid (preventing double-counting when compaction crashes between uploading the merged block and deleting its inputs). Stream block ranges from Tier 3 (object store) → Tier 2 (local LSM) → Tier 1 (`metrics_ring`), deduplicating overlapping raw metric boundaries by `(series, ts_ms)` and structured events strictly by `(scope, emitter_id, seq)`, and advancing a monotonic watermark `handoff_ms`.
    3. For open-ended queries (`end = None`), attach a `metrics_live` incremental view starting strictly past `handoff_ms` so the caller receives a single unbroken, strictly monotonic stream of frames from history into 1s live updates.
- **Proofs & verification:**
  - Prove `#![never_panics]` on the sans-IO micro-block recovery coordinator, optional frame-log tail scanner, superseded-block `replaces` filter, cold key/listing index, resolution selector (`R | step && R | window`), and boundary watermark state machine (no duplicate or skipped boundary timestamps across Tier 3 → Tier 2 → Tier 1 handoff, and no dropped same-ms events).
  - Integration-test kill-9 crash recovery (both durable frame-log ACK mode — verifying zero lost/double-counted Delta batches and zero fake cumulative spikes on restart — and micro-block-only HA mode), crash-interrupted Tier 3 rollup compaction (`A`, `B`, and `C` replacing `{A, B}` all visible simultaneously), `ingest_historical` out-of-window backfill including a 1-hour cumulative agent spool replay transitioning back into live `metrics_ring` samples with zero double-counting, S3/B2 mock object-store round-trips, per-scope prefix deletion, `rate(10s) | every 1m` resolution fallback/error behavior, and seamless history-to-live range stitching against an in-memory reference oracle.

## Required

- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - live tail handoff target
- [LSM compaction, retention pruning, and automatic 1m/1h rollups (metrics_compact)](/quest/m2/compaction-and-rollups.md) - produces compacted Tier 2/Tier 3 blocks and rollups

## Related

- [Serve canonical live+historical queries over Service::Moq timed tracks](/quest/m3/moq-query-tracks.md) - maps the stitched frame stream onto timed MoQ groups

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
