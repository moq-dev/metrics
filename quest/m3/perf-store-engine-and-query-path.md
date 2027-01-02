# [M] Fix metrics_store hot-path bugs, direct ring reads, batch query eval, and recovery seeding

## Goal

Eliminate the core CPU, memory, and I/O multiplication bugs inside `rattle/metrics_store`, `rattle/metrics_server_core`, and `rattle/metrics_serve` — unblocked immediately ahead of server threading/sharding:
- Cut store-engine ingest CPU overhead (excluding disk sync) by **≥ 5×** by fixing the `note_full()` pathology (497k wasted `find_series` + binary searches per 5 s), double `admit()`, triple `has_any_history()`, and 30,000 `BlockHash` `BTreeMap` lookups per tick.
- Eliminate per-query `Sealing::draft()` (`BlockBuilder` serialization of up to 50k unflushed samples under lock on every query) by reading matching ring series directly.
- Cut batch range query evaluation + JSON serialization latency by **≥ 10×** by deleting the `Gather` SHA-256 → `Chunk` re-encode → `Backlog` skip-list → `View` keyframe replay pipeline and char-by-char JSON encoder.
- Cut startup recovery time from **1.6 s** to **≤ 200 ms** (≥ 8× speedup) on the normal un-evicted path by trusting `Coverage` in `newest.checkpoint()` when `forgotten_ms == 0` instead of decompressing 36 `.flush` files (~5,760 zstd decompressions + 180k redundant baseline seeds) and scanning the WAL in 1 pass instead of 3.
- Share decoded block `Index`es via zero-copy `Arc<Index>` inside `BlockCache` (eliminating `Index::copy()` deep-cloning under the global cache mutex on every query; retiring local-disk whole-block byte caching follows in [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) on top of `MB04` ranged reads).

Non-goals: multi-threaded server flush/WAL decoupling and tenant sharding (tracked in [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md)).

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` full hot-path physics suite; `Orchestrator:`, `/quest-plan` advice on zero-copy `Arc<Index>` sharing and direct columnar range evaluation):
- ✅ **Share decoded `Index`es via `Arc<Index>` inside `BlockCache` now, and retire local-disk whole-block byte caching once `MB04` ranged reads land:** Today `BlockCache` deep-clones `Index::copy()` under the global cache mutex on every cached block of every query (`metrics_server/src/store.rt:280-285`). Returning `Arc<Index>` requires zero block-format changes and lands immediately on `MB03`, while retiring whole-block local-disk byte caching in favor of Linux page cache + `pread` + authenticated standalone footers runs cleanly in `m3/perf-server-pipeline-and-sharding.md` using [MB04 tail and page authentication](/rattle/metrics_store/README.md#reading-an-immutable-object) (rejected: weakening `MB03` tail integrity or blocking this entire quest behind `MB04`).
- ✅ **Replace batch-query `Chunk` re-encode + `Backlog` + `View` keyframe replay with direct columnar range evaluation:** Reusing the streaming `View` state machine for one-shot historical range queries pays SHA-256 `Name::id()` per chunk, re-encodes points back into `metrics_block::Chunk`, builds a skip-list `Backlog`, and emits full keyframes (`draft(true)`) on every step. Evaluating directly over columnar series in one pass while preserving exact bit-identical results against `metrics_live` removes 4 redundant serialization layers (rejected: caching query results on top of the slow evaluator).

- **1. Fix ingest-path bugs and `Coverage` lookup overhead (`rattle/metrics_store/src/{engine,coverage,identity}.rt`, `rattle/metrics_server/src/store.rt`):**
  - Fix `note_full()` (`metrics_store/src/engine.rt:355-367`): track the maximum unflushed point count of any single series (or check per-series length directly during `take()`) instead of comparing aggregate `taken.samples` (500,000 across 10k series) against per-series `max_points_per_series - MAX_BATCH_ITEMS` (3,072), eliminating ~497,000 wasted `find_series()` + `first_after()` calls per 5 s flush.
  - Eliminate double `admit()` (`metrics_server/src/store.rt:607, 614`) and triple `import.has_any_history()` (`metrics_store/src/engine.rt:214-235, 265`): check admission once (re-checking only if a flush actually ran) and reuse the per-batch history flag.
  - Index `Coverage` spans (`coverage.rt:58-73`, `table.rt:27`) by a side slot table aligned with `SeriesKey::index()` (alongside `Identities`), turning 4× `BTreeMap<BlockHash, usize>` lookups per cumulative series (30,000 256-bit `BlockHash` tree lookups per 10k-sample tick!) into O(1) array indexing.
  - Batch `readers.absorb()` (`engine.rt:258, 275`) once per envelope/tick instead of 11 times per 10-batch tick when `max_deltas` accommodates the tick.
- **2. Direct zero-copy ring reads for queries (`rattle/metrics_store/src/{engine,reader,flush}.rt`):**
  - Delete the per-query `HotRing::seal()` + `Sealing::draft()` `BlockBuilder` path (`metrics_store/src/engine.rt:554-584`, `flush.rt:33-65`): capture only the cut cursor + matching live ring series slices directly into the query snapshot (zero `BlockBuilder`, zero temporary `Index`, zero raw page encoding on every query).
- **3. Direct columnar range evaluation & fast JSON (`rattle/metrics_store/src/gather.rt`, `rattle/metrics_server_core/src/{answer,evaluate,text}.rt`, `rattle/metrics_serve/src/view.rt`):**
  - Deliver complete matching series to PromQL in bounded batches from one consistent snapshot. Keep the 256 MiB gather limit on live data. The [native quantile panel](/quest/m3/perf-promql-evaluator.md) has 10,000 × 260 one-bucket points. At 64 bytes per item plus at least 64 for bucket runs, it costs 332,800,000 bytes (317.4 MiB) before names and labels. Fold grouped results in the original series order at every step, without adding batch subtotals. Keep kind coalescing, warnings, grant checks and query-wide work charges across batches. Refuse the entire answer on any limit or allocation failure.
  - Measure pushed-down glob predicates in `rattle/metrics_query/src/ast.rt`. Decode the pattern once per scan and clear only the active state range for short patterns if paired runs show a gain. Preserve Unicode and descendant matching.
  - Replace SHA-256 `BlockHash::of()` in `Gather::take_chunk()` → `Name::id()` (`gather.rt:28-43`) with fast 64-bit SipHash-1-3 hashing + direct slice equality (zero SHA-256 and zero `Vec<u8>` serialization per chunk!).
  - Evaluate one-shot range queries (`metrics_server_core/src/{answer,evaluate}.rt`) directly over gathered columnar series in one streaming time-ordered pass without re-encoding `metrics_block::Chunk` (`gather.rt:305-327`), building a `Backlog` skip-list (`answer.rt:155`), or emitting `draft(true)` keyframes on every step — verified bit-exact against `metrics_live`'s oracle!
  - Fix `metrics_server_core/src/text.rt:12-109`: replace the 20-division `push_number` loop with fast 2-digit-table formatting (writing into a stack `[u8; 20]` and calling `try_push_str` once), replace char-by-char `push_text` (`encode_utf8` per ASCII byte) with bulk-span scanning (`try_push_str` for contiguous unescaped slices), and pre-size the response `String` buffer.
  - Fix `metrics_serve/src/view.rt:153` (`feed_events`): test `metrics_live::events::matches` against borrowed block/ring slices BEFORE deep-cloning an `Event`'s strings and fields (`feed.rt:78-94`).
- **4. Fast recovery seeding & single-pass WAL replay (`rattle/metrics_store/src/{engine,durable}.rt`, `rattle/metrics_server/src/store.rt`):**
  - Trust `Coverage` restored from `newest.checkpoint()` whenever `forgotten_ms == 0` (nothing was evicted from `Coverage` — the normal operating path), skipping `.flush` file block verification, decompression, and 180,000 redundant `seed_cumulative_baseline` calls (`store.rt:490-493, 537-573`). When `forgotten_ms > 0` (`Coverage::forget_oldest` evicted older streams, `coverage.rt:82`), keep seeding from every `.flush` file still inside the window so evicted older streams never lose their last stored baseline and silently drop increases; add a multi-flush `Coverage` eviction recovery regression test covering streams present only in older `.flush` files.
  - Collapse the 3× full-WAL CRC32C passes in `read_log()` + `recover()` (`store.rt:498-505, 583, 590-593`) into a single scan-and-index pass (1× CRC32C total).
- **5. Zero-copy `Arc<Index>` sharing in `BlockCache` (`rattle/metrics_store/src/{cold,reader}.rt`):**
  - Refactor `BlockCache` to store and return shared `Arc<Index>` handles so `add_cached` never deep-clones `Index::copy()` under the global cache mutex on every query (compatible with `MB03` today and directly reused by `MB04` footer-only local caching in `m3/perf-server-pipeline-and-sharding.md`).
- **6. Verification & physics hillclimb:**
  - Freeze repeatable microbenchmarks for store `take()`, direct range `answer()` + JSON encode, and crash recovery (36 flushes + 5 s WAL, both `forgotten_ms == 0` and multi-flush eviction), gating every change with ≥ 5 alternating A/B trials via `quest gate` and reverting non-wins. Any Rust benchmark harness added here is tracked for native-Rattle porting in [Rewrite benchmarks in native Rattle](/quest/m5/native-rattle-benchmarks.md).
  - Preserve all `metrics_store`, `metrics_server_core`, and `metrics_serve` crash/HA simulations, cumulative restart-spike regressions, OOM refusal sweeps, and wasm32 parity; regenerate and publish MIR and pass `nix develop --command just ci`.

## Related

- [Pack Tier-1 ring memory and eliminate hot-path ingest and wire overhead](/quest/m3/perf-ring-and-wire.md) - makes direct ring snapshots even smaller and faster
- [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) - builds multi-core off-lock server execution directly on top of these engine fixes

## Hosts

- linux - Rattle proving, MIR regeneration, and benchmark verification require Linux
