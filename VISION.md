# Vision

`moq-dev/metrics` is a MoQ-native, streaming-first metrics and structured-events engine: millisecond-to-second live observability and multi-year historical analytics over the same MoQ timed tracks, with formally proven core correctness in native Rattle.

## North star

- **Live is the primary write path, not a 15-second poll.** Incoming metrics incrementally update active materialized views (`O(1)` invertible folds, `O(log n)` ordered indexes for `topk`/`min`/`max`) and publish onto cached MoQ timed tracks (`Timescale::MILLI`), where relays fan out one query track to thousands of viewers. Historical reads (half-open `[start, end)` or live tail `[start, ∞)`) replay compacted blocks faster than real time and transition seamlessly into the live tail on the same track.
- **One proven Rattle core, shrinking FFI toward zero.** Write codecs, columnar encoding, exponential histograms, cardinality bounds, incremental query evaluation, query/PromQL/alert engines, and block compaction once in proven `.rt` via [`snek`](https://github.com/kixel-ai/snek). Ship static native Linux server binaries (x86-64 first, ARM64 as Rattle's backend lands) plus zero-divergence Rust (`mir2rs`) and browser WASM (`snek js`) SDKs. Pull remaining FFI seams (`zstd`, TLS/AEAD, batched UDP, HTTP/S3 transport) into proven Rattle as the stdlib matures.
- **Prove everything we can; make the rest cheap to survive.** Formally prove panic freedom, termination, memory/OOM safety (`no_more` hot paths, `fallible_allocations` growth), codec round-trips, numeric accuracy, authorization isolation, conservation, deadlock freedom, and OS syscall confinement (`calls_named` + Landlock). Pair immutable write-once storage (`replaces` atomic switchover), strict per-tenant fault isolation, and explicit `DataQuality` flags so neither bugs nor hostile tenants can silently corrupt data or take down neighbors.
- **Agent-first, multi-tenant, and extensible.** Every metric and structured event lives under a MoQ path prefix (`scope`), inheriting MoQ path permissions. Relays, services, applications, and autonomous agents share one schema, one stateless canonical track/HTTP query surface, explicit `DataQuality` honesty, and deterministic offline replay (`alert-test` / fixture simulation).
- **Replace bespoke stats and legacy TSDB stacks, and prune ruthlessly.** Delete `moq-stats`, custom live aggregators, and polling TSDBs rather than bolting onto them. Pre-1.0, break formats and rewrite weak foundations boldly; keep legacy ecosystem bridges strictly at the edge and delete migration shims once callers move to native MoQ.

## Architecture pillars

- **Ingest via `kixel-net` `PUBLISH` (`Service::MoqPush`):**
  - Zero announce/route bloat for ephemeral emitters, relay-verified `Metadata` (and cert-derived identity on direct P2P links) for tamper-proof host/scope labels, direct P2P mode so infrastructure alerting survives relay outages, and native `PUBLISH_UPDATE` freshness/backpressure.
  - Typed series (`Counter`, `Gauge`, `ExponentialHistogram`) plus structured `Event`s / outcomes: `Delta` with emitter `current - last_acked` diffing for prefix-tree emitters, `Cumulative { start_ms: Option<u64> }` (no reset-heuristic spikes), and explicit `EndOfSeries` markers.
  - **Edge-only ecosystem bridges:** Prometheus Remote Write 2.0, timestamped Prometheus text import, OTLP/HTTP, and `/metrics` scraping translate into canonical native batches at the perimeter without distorting native wire or storage semantics.
- **3-tier streaming-first storage (no bespoke WAL):**
  - **Tier 1 (Hot RAM):** Fixed-memory rings, incremental materialized views, and per-prefix cardinality ceilings (exact overflow folding for Delta streams, fail-loud shedding with per-scope `DataQuality` for uncapped cumulative series).
  - **Tier 2 (Warm local LSM):** Immutable 10–30s micro-blocks (plus optional checksummed wire-frame append log for single-node zero-loss ACK mode) sorted by `(scope_prefix, overflow_class, metric_name, series_key, ts_ms)` with per-block dictionaries, bitmap postings, pure-Rattle CRC32C/SHA-256, `zstd` block compression, and prompt commutative-monoid `1m`/`1h` rollups with crash-safe `replaces` footers.
  - **Tier 3 (Cold object storage):** Per-scope-partitioned immutable `<scope>/<res>/<start>-<end>-<hash>.blk` objects on S3/B2/R2 for multi-year retention and instant tenant deletion.
- **Query & alerting surface:** Canonical structured query AST (excluding time range) and concise pipeline syntax encoded statelessly into cached MoQ timed track names and an authenticated HTTP/JSON API, plus an edge PromQL read layer and proven sans-IO HA alert evaluator.
- **Single binary, prefix-sharded scale:** Deploy one static binary (standalone or dual-push HA pair, where each replica writes to its own isolated Tier 3 bucket or replica prefix so distinct `ring_epoch` copies never double-count) with zero coordination-cluster sprawl; scale beyond one node by routing disjoint MoQ `scope` prefixes to independent HA pairs sharing stateless Tier 3 object storage.

## Anti-goals

- **Not a billing source of truth:** Metering and invoicing require transactional durable ledgers; observability stays decoupled.
- **No global unbounded inverted index:** Never maintain an unbounded RAM label or full-text inverted index that hostile cardinality can OOM. Structured events and high-volume structured logs belong on per-block columnar Tier 2/3 storage with per-block filtering.
- **No coordination-cluster sprawl:** Never require ZooKeeper/etcd/ring-gossip clusters to run or recover; single binary + immutable object storage + MoQ prefix routing.
- **No core logic outside Rattle:** Never hand-maintain parallel Rust or TypeScript codecs, aggregators, or query planners; generate every SDK from the proven `.rt` core.
