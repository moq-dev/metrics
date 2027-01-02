# moq-dev/metrics

A MoQ-native live and historical metrics and structured-events engine, written in [Rattle](https://github.com/kixel-ai/rattle) via [snek](https://github.com/kixel-ai/snek).

## Why

Traditional observability splits live telemetry and historical TSDBs into separate stacks:

- Classic TSDBs poll every 5–15 seconds and maintain global label inverted indexes that blow up under high-cardinality dimensions (per-broadcast paths, sessions, endpoints).
- Batch columnar engines handle high cardinality, but flush in batch windows instead of streaming sub-second incremental updates.
- Bespoke live stats protocols (`moq-stats` and custom aggregators) hardcode media structs, lack durable history, and cannot carry arbitrary user metrics.

`moq-dev/metrics` unifies all three over Media over QUIC:

- **Native MoQ ingest (`Service::Moq` pull + `Service::MoqPush`):** Long-lived `moq-relay` fleets expose bounded retention rings of `MW01` `Delta` batches on hidden `Service::Moq` broadcasts (`.metrics-src/relay/<node>`) pulled via `SUBSCRIBE` + `FETCH`, while ephemeral/agent/browser emitters push unacked `Service::MoqPush` (`PUBLISH` to `<scope>` Broadcast Paths with relay-verified `Metadata` and native `PUBLISH_UPDATE` backpressure, supporting direct P2P or multi-hop relay fan-in), alongside native HTTPS `POST /v1/ingest` and edge Prometheus Remote Write 2.0, OTLP/HTTP, and `/metrics` scrape adapters.
- **3-tier streaming-first engine (design):**
  1. **Tier 1 (Live RAM):** Bounded per-series hot rings and incremental materialized views (`O(1)` folds for invertible aggregates, ordered indexes for `topk`/`min`/`max`, merged exponential histograms) with per-prefix cardinality ceilings (most limits proven, as is freedom from panics and OOM aborts).
  2. **Tier 2 (Warm local LSM):** Immutable columnar blocks sorted by `(scope_prefix, overflow_class, metric_name, series_key, ts_ms)` with per-block dictionaries and bitmap postings (no global RAM inverted index), columnar compression, and `1m`/`1h` rollups.
  3. **Tier 3 (Cold object storage):** Write-once time-keyed blocks (`<scope>/<res>/<start>-<end>-<hash>.blk`) on S3/B2/R2.
- **Pull-out (`Service::Moq` timed tracks):** Canonical queries (excluding time range) map deterministically to self-describing cached timed MoQ tracks on hidden Broadcast `.metrics/<scope>` (`Timescale::MILLI`, multi-frame keyframe+delta Groups over split `SUBSCRIBE` + `FETCH`). Historical reads replay Tier 3/2 blocks faster than real time and transition into Tier 1's live tail, fanned out by relays at `O(1)` engine cost and scoped by MoQ path permissions.
- **One Rattle core:** Protocol codecs, histograms, query planning, cardinality bounds, incremental views, and block compaction are being built in `.rt` crates targeting a static x86-64 Linux server binary plus Rust (`mir2rs`) and WebAssembly (`snek js` / `mir2llvm`) bindings with zero Rust↔JS divergence.

## Status and crates

The foundational `m0`, `m1` ring, queries and live views, `m2` block (including pure-Rattle Zstandard) and compaction cores and durable store with range queries over all tiers, `m3` Prometheus and OTLP parsers, standalone `m4` alerting and PromQL crates, the browser WASM SDK, and the native x86-64 Linux server with its HTTPS query API, native HTTPS `POST /v1/ingest`, and [Prometheus read endpoints](rattle/metrics_server/README.md#prometheus-reads) are implemented today. Edge HTTP ingest routes (PRW 2.0, text import, OTLP/HTTP), MoQ transport and object storage in the native server, and the Rust SDK are planned across `m3`–`m4` (see [quest/README.md](quest/README.md)).

| Crate | Purpose | Proven vs. tested |
| --- | --- | --- |
| [`metrics_core`](rattle/metrics_core/README.md) | Shared scopes, typed `Grant`/`PrincipalRole`, selectors, `Finite`/`NonNegativeFinite`, half-open `TimeRange`, `DataQuality`, and canonical varints. | Termination, panic freedom, `no_more` zero-alloc pure paths, fallible allocation, prefix/grant containment, role/key checks, finite/range/quality contracts **proven**. Escapes and encodings **tested** across Rust and wasm32. |
| [`metrics_wire`](rattle/metrics_wire/README.md) | Series-grouped `MW01` v4 frames with typed series, labels, shared finite values and sparse histograms, `EndOfSeries`, and structured events. | Termination, panic freedom, `no_more` read-only accessors and fail-closed allocation paths **proven**. Exact batch round-trip and Rust/wasm32 parity **tested**. |
| [`metrics_sketch`](rattle/metrics_sketch/README.md) | Bounded sparse base-2 exponential histograms with folding, merge, interval delta, and quantile estimation. | `#![never_panics]`, `#![total]`, `no_more` pure math/lookup, bucket layout, exact count conservation, monotone rank lookup, exact `ℝ` bucket mapping, `fractional_two`/`two_to` error bounds with the exact `MAX_FINITE` overflow clamp, and end-to-end `bucket_value_at`/`quantile` approximation bounds **proven**; error against raw observations and Rust/wasm32 parity **tested**. |
| [`metrics_ring`](rattle/metrics_ring/README.md) | Tier 1 in-memory hot rings: authenticated all-or-nothing ingest, deduplication, interned names and labels, cardinality ceilings with overflow folding reserved for each tenant, and a queue of changes for live views. | `#![never_panics]`, `#![total]`, fail-closed fallible allocation, the source's grant and role for all that is committed, the bytes, the limits of all tables, lookups, deduplication, that each sample is taken at most once and by a fitting series, rollback, and conservation of whole-number totals and of each Delta histogram bucket through folding and eviction **proven**; heap accounting and Rust/wasm32 parity **tested**. |
| [`metrics_query`](rattle/metrics_query/README.md) | Canonical query AST, bounded pipeline parser, scope authorization, and self-describing `<scope>/.metrics/q/<base64url>` track names. | `#![never_panics]`, `#![total]`, prefix/authorization postconditions, and `canonical_round_trip` **proven**; normalization and Rust/wasm32 parity **tested**. |
| [`metrics_live`](rattle/metrics_live/README.md) | Incremental views of the hot ring for live queries: rates, grouped folds, `topk`, quantiles and event streams, shared by all who ask the same, with keyframes and delta frames that say how complete they are. | `#![never_panics]`, `#![total]`, fail-closed fallible allocation, and grant and selector containment of every counted series **proven**; agreement with a scan of the ring, recovery from refused allocations, hostile frames, and Rust/wasm32 parity **tested**. |
| [`metrics_serve`](rattle/metrics_serve/README.md) | Query tracks over MoQ, without I/O: canonical and preset names, shared views that go when nobody watches, and timed `ML01` groups from stored history on into the live window, worked out by the evaluator of `metrics_live`. | `#![never_panics]`, `#![total]`, fail-closed fallible allocation, grant containment of resolved tracks and counted series, and group times that only grow **proven**; agreement with live views, all tiers alike, late readers, refused allocations, and Rust/wasm32 parity **tested**. |
| [`metrics_alert`](rattle/metrics_alert/README.md) | Sans-IO alert rule evaluator, `OnIncompleteData`/`DataQuality` handling, active/standby HA deduplication, dead-man heartbeat, and bounded notification builders. | `#![never_panics]`, `#![total]`, fail-closed `no_more` lookup/iteration paths, bounded sorted-`Vec` insertion contracts, and explicit `fallible_allocations` boundaries **proven**; table/queue ceilings, allocation-failure state preservation, state transitions, HA failover, and Rust/wasm32 parity **tested**. |
| [`metrics_promql`](rattle/metrics_promql/README.md) | Native-server PromQL parser, linear-time Thompson NFA regex matcher, `Grant`-contained raw-series scan, and bounded vector/range evaluator with sliding-window histogram reuse. | `#![never_panics]`, `#![total]`, fail-closed `("", no_more)` pure paths, AST/regex size ceilings, and work/regex budget decrements **proven**; PromQL answers against pinned `promtool test rules`, grant isolation, histogram range reuse, and refused allocations **tested** (native Rust only; no wasm32 build). |
| [`metrics_block`](rattle/metrics_block/README.md) | Immutable columnar blocks of series and events: per-block dictionaries, label postings, delta-of-delta/decimal/XOR columns, CRC-32C and SHA-256, and a footer that answers queries without decoding. | `#![never_panics]`, `#![total]`, exact round trips of footers, chunk and event pages modulo allocation failure, both digests, and rejection of every byte string outside the format **proven**; the builder, `select`, Zstandard interoperability, and Rust/wasm32 parity **tested**. |
| [`metrics_compact`](rattle/metrics_compact/README.md) | Compaction plans, a page-by-page block merger, `1m`/`1h` rollups that take late data, and retention. Storage stays with the caller. | `#![never_panics]`, `#![total]`, each source merged at most once and none lost, exact cursor unions, conservation of counts across buckets, event preservation, and lease-safe pruning **proven**; whole merges against a scan of random histories, the planning heuristic, and Rust/wasm32 parity **tested**. |
| [`metrics_store`](rattle/metrics_store/README.md) | Durable tiers without I/O of their own: a frame log or confirmed HA, flushes into blocks for each tenant, recovery, history that goes straight to blocks, object names, a bounded cache, range readers over all tiers that go on live, and shared journal/fetch/rewrite state machines. | `#![never_panics]`, `#![total]` and fail-closed fallible allocation **proven**; that each acknowledged batch counts once through a failure or crash at any write, rejection of damaged files, additive history, tenant isolation, each sample once in every range and live stream, and Linux durability/fault suites **tested**. |
| [`metrics_server_core`](rattle/metrics_server_core/README.md) | What the native server decides, without I/O: settings, credentials, jumps of the clock, HTTP requests, and JSON answers over all tiers with their quality. | `#![never_panics]`, `#![total]`, fail-closed fallible allocation, the permission behind each authorized action, and that nothing is admitted while the clock is in doubt **proven**; answers against a plain list of samples, refused settings and credentials, refused allocations, and Rust/wasm32 parity **tested**. |
| [`metrics_server`](rattle/metrics_server/README.md) | `moq-metrics`, the native x86-64 Linux server: an HTTPS listener with client certificates, a synced log and blocks on disk, compaction, and Landlock. | `#![never_panics]` and the system calls of each function that touches files, sockets or rights **proven**, given 10 axioms about OpenSSL and the Landlock ABI probe, with authorization over TLS, kills, damaged files, pauses, two collectors, and a soak at 100,000 samples a second **tested** with the program (x86-64 Linux only). |
| [`metrics_otlp`](rattle/metrics_otlp/README.md) | OTLP/HTTP metrics in protobuf or JSON as `metrics_wire` batches, with scope and name authorization, request budgets, and counts of dropped points for `partial_success`. | `#![never_panics]`, `#![total]`, a `no_more` cursor and scanner, and fallible allocation **proven**; exporter captures, agreement of both encodings, frame and memory budgets, and Rust/wasm32 parity **tested**. |
| [`metrics_prom`](rattle/metrics_prom/README.md) | Prometheus and OpenMetrics text and Remote Write 2.0 to authorized `metrics_wire` batches, with native histograms, starts, stale markers, and counted drops. | `#![never_panics]`, `#![total]`, fallible allocation, and scope and `moq.*` confinement of `authorize` **proven**; what samples become, captures of Prometheus, request limits, and Rust/wasm32 parity **tested**. |
| [`metrics_sdk`](rattle/metrics_sdk/README.md) / [`@moq/metrics`](js/metrics/README.md) | One proven WASM facade and headless TypeScript client for scope and name validation, canonical query and preset tracks, ML01 frames, timed-group headers, v4 telemetry batches, histogram quantiles, and bounded emitters. | Facade panic freedom, totality, and fail-closed validation **proven**; typed-array layout, native/Rust/wasm32 parity, retained views across growth, query stitching, and package contracts **tested**. |

Each crate's README documents the exact proof boundary. Proofs cover Rattle MIR. Tests exercise generated Rust (`mir2rs`), wasm32 (`snek js` via `mir2llvm`) and their runtimes.

## Development

With [Nix (flakes enabled)](https://nixos.org/download/) and [Quest](https://github.com/kixel-ai/quest/blob/main/SETUP.md) installed:

```sh
nix develop --command just ci
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for individual `just` commands, MIR hash regeneration, and PR conventions.

## Further reading

- [VISION.md](VISION.md) — architecture pillars, north star, and anti-goals.
- [quest/README.md](quest/README.md) — milestone roadmap (`m0`–`m5`) and settled design decisions.
- [CONTRIBUTING.md](CONTRIBUTING.md) — development environment, proofs, commits, and landing.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
