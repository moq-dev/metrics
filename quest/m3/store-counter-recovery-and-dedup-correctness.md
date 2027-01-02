# [S] Fix metrics_store cumulative backfill double-counting, dedup promotion, and read-fault simulation

## Goal

Fix the two cumulative-counter double-counting bugs, the `DedupCheckpoint` promotion bug, and the simulator read/list fault-injection gap uncovered while auditing `#120`, `#132`, and `#140`:
- Stop backfills across a forgotten in-span reset from propagating `first.start_ms` onto `last` and double-counting later imports (`rattle/metrics_store/src/{historical,coverage}.rt`).
- Stop LIFO `Press` sealing + `staged.note_latest(span.first)` from seeding synthetic `0` over a live counter value after restart (`rattle/metrics_store/src/{history,press}.rt`).
- Fix `DedupCheckpoint` promotion prematurely evicting an unrelated emitter (`rattle/metrics_store/src/dedup.rt`) and fail loud on same-envelope descending stale batches (`rattle/metrics_store/src/engine.rt`).
- Arm read and list fault injection in `tests/metrics_store/{world,pair}.rs`.

Non-goals: unifying `metrics_store/native_ffi` into the Rattle driver (owned by [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m3/store-linux-logged-fs.md)), `MB04` ranged reads ([Ranged footer and page reads for metrics_store](/quest/m3/store-ranged-block-reads.md)), or `keep_unflushed` capacity pressure ([moq-dev/metrics#141](https://github.com/moq-dev/metrics/issues/141)).

## Plan

- **1. Fix backfill double-counting across forgotten in-span resets (`rattle/metrics_store/src/{historical,coverage}.rt`):**
  - Track whether a reset occurred inside `Coverage::Span` (or preserve an explicit `last_start_known` boundary instead of letting `SnapshotSeries::rebuild_increases` at `historical.rt:207-227` propagate `first.start_ms` across an unrecorded internal reset onto `last`), so a later import sending `start_ms` after a backfill never treats the already-counted `last` lifetime as fresh and double-counts it.
  - Update `Coverage::cover` (`coverage.rt:56-62`) so when `last.ts_ms == known.last.ts_ms`, any newly inferred `start_ms` on `last` is preserved rather than discarded.
- **2. Fix LIFO `Press` sealing + `span.first` `Latest` seeding `0` over live counters (`rattle/metrics_store/src/{history,press}.rt`):**
  - Stop attaching `span.first` (which can be a synthetic `0` at `NOW`) as `Latest` on backfill blocks in `stage_series` (`history.rt:181-186`): when `span.last.ts_ms >= last.ts_ms`, attach `span.last` or `None` so backfill blocks never carry a lower synthetic `0` at the live sample's timestamp.
  - Seal `Press` blocks in deterministic FIFO order (`press.rt:35-46`) instead of LIFO, so staged/live flush ordering is monotonic and recovery seeding never processes a backfill block ahead of a newer live block at the same timestamp.
- **3. Fix `DedupCheckpoint` promotion eviction & same-envelope descending stale batches (`rattle/metrics_store/src/{dedup,engine}.rt`):**
  - In `DedupCheckpoint` promotion (`dedup.rt:204-215`), remove `key` from `self.evicted` (or account for `key`'s freed slot cleanly with OOM rollback) before checking whether `self.evicted` needs to evict `oldest()`, so promoting an emitter when both tables are at `max_emitters` never shrinks `evicted` to `max_emitters - 1` by dropping an unrelated emitter's retry history.
  - In `Engine::admit` (`engine.rt:204-230`), detect descending stale batch IDs within the same multi-batch envelope (> `BATCH_WINDOW` apart for a fresh run) and fail loud with `StoreError::Stale` **before** logging the record. Keep the existing skip inside `Engine::take` so crash replay of pre-upgrade logs that already contain such an envelope never halts startup.
- **4. Add read/list fault injection to the store crash/HA simulator (`tests/metrics_store/{world,pair}.rs`):**
  - Inject transient `LogStore::list` / `LogStore::read` errors during `Collector::open` and arm `reads_left` on `ObjectStore::get` during `pair.rs` queries, verifying clean fail-loud recovery and retry without data corruption or partial state.
- **5. Verification:**
  - Add targeted regression tests reproducing: (a) historical reset + earlier backfill + later `start_ms` import counting exact delta; (b) `Coverage::cover` updating `start_ms` at equal `last.ts_ms`; (c) live counter + pre-flush historical backfill + coverage eviction + restart seeding the true live total; (d) `DedupCheckpoint` promotion at full `max_emitters` preserving all unrelated evicted emitters; (e) same-envelope descending stale batch refused by `Engine::admit` with `StoreError::Stale` while replaying a pre-existing log containing that envelope still recovers cleanly; and (f) read/list faults in `pair.rs`.
  - Regenerate and publish MIR across `metrics_store` and dependents; pass `nix develop --command just ci`.

## Related

- [Ranged footer and page reads for metrics_store](/quest/m3/store-ranged-block-reads.md) - touches `metrics_store` flush/compaction and `world.rs`
- [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m3/store-linux-logged-fs.md) - carries these fixes into the single unified driver
- [Fix metrics_store hot-path bugs, direct ring reads, batch query eval, and recovery seeding](/quest/m3/perf-store-engine-and-query-path.md) - optimizes `Coverage` lookup and recovery seeding

## Hosts

- linux - Rattle proving, MIR regeneration, and store simulation suites require Linux
