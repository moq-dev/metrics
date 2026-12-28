# Vision

`moq-dev/metrics` is the one MoQ-native, streaming-first metrics and structured-events engine: sub-second live observability and multi-month historical analytics over the same MoQ timed tracks, written in proven native Rattle.

## North star

- **Live is the primary write path, not a 15-second poll.** Incoming metrics incrementally update active materialized views (O(1) for invertible folds, O(log n) ordered indexes for `topk`/`min`/`max`) and publish onto cached MoQ timed tracks (`Timescale::MILLI`), where relays fan out one query track to thousands of viewers. Historical reads (`Time(A..B)`) replay compacted blocks and seamlessly transition into the live tail on the exact same track.
- **Generic, multi-tenant, and extensible.** Every metric and structured event lives under a MoQ path prefix (`scope`), inheriting standard MoQ path permissions. Relays emit traffic, presence, timeliness, and session outcome metrics through the exact same schema and protocol that application developers use for custom telemetry (agents, drones, IoT, media pipelines, servers).
- **Replace `moq-stats`, custom live aggregators, and traditional TSDBs.** Delete bespoke media-only stats protocols and polling dashboards by making generic incremental queries fast enough for 1-second live views and compact enough for months of retention.
- **One proven Rattle core everywhere.** Write codecs, compression, exponential histograms, cardinality bounds, incremental query evaluation, and block compaction once in proven `.rt` via `snek` (`kixel-ai/rattle2`). Ship a static native x86-64 Linux server binary plus zero-divergence Rust (`mir2rs`) and browser WASM (`snek js`) SDKs.

## Architecture pillars

- **Ingest via `kixel-net` `PUBLISH` (`Service::MoqPush`):** Zero announce/route bloat for ephemeral emitters, relay-verified `Metadata` (and cert-derived identity on direct P2P links) for tamper-proof host/scope labels, direct P2P mode so infrastructure alerting never depends on a media relay mesh, and native `PUBLISH_UPDATE` freshness/backpressure. Cumulative counters carry an explicit `Option<start_ms>` (eliminating multi-node grace/reset hacks while preventing false spikes on legacy unknown-start scrapes), with opt-in Delta temporality and explicit `EndOfSeries` markers. Ecosystem bridges cover Prometheus Remote Write 2.0, Prometheus text import, OTLP/HTTP, and local/remote `/metrics` scraping.
- **3-Tier Streaming-First Storage:**
  - *Tier 1 (Hot RAM):* Fixed-memory rings + incremental materialized views + proven per-prefix cardinality ceilings (`specs/Allows.antt` OOM-abort freedom; exact overflow folding for Delta streams and fail-loud shedding for uncapped cumulative series).
  - *Tier 2 (Warm local LSM):* Sorted columnar/TSDB blocks `(scope, metric, series, ts)` with per-block dictionaries + bitmap postings (no global RAM inverted index) + `zstd` compression + prompt `1m`/`1h` rollups.
  - *Tier 3 (Cold object storage):* Per-scope-partitioned immutable `<scope>/<res>/<start>-<end>-<gen>-<hash>.blk` objects on S3/B2/R2.
- **Signals:** Typed metrics (`Counter`, `Gauge`, `ExponentialHistogram`) plus structured `Event`s / outcomes.
- **Query surface:** Canonical structured query AST (excluding time range) + concise pipeline/SQL syntax encoded statelessly into cached MoQ timed track names and an authenticated HTTP/JSON API for CLI and agents, with an optional PromQL read evaluation layer and typed alert evaluator for smooth migrations from Prometheus/VictoriaMetrics.

## Anti-goals

- **Not a billing source of truth:** Metering and invoicing require transactional durable ledgers; metrics are strictly observability.
- **No full-text log search engine in v1:** Structured events/outcomes are first-class, leaving a clean path for structured journald ingestion later, without building an inverted full-text log index in v1.
- **No Kubernetes/microservice sprawl:** One single-binary collector/query node (with stateless object-store cold tier and clean HA pairing), not a 7-service ring cluster.
- **No global unbounded inverted index:** Never allow untrusted high-cardinality labels or paths to OOM the process; prove memory ceilings and prefix-overflow folding in Rattle.
- **No Rust↔JS logic divergence:** Do not hand-maintain parallel TypeScript wire decoders or aggregators; compile the proven Rattle core to WASM via `snek js`.
