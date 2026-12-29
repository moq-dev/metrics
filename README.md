# moq-dev/metrics

A MoQ-native live and historical metrics and structured-events engine, written in [Rattle](https://github.com/kixel-ai/rattle) via [snek](https://github.com/kixel-ai/snek).

## Why

Traditional observability splits live telemetry and historical TSDBs into separate stacks:

- Classic TSDBs poll every 5–15 seconds and maintain global label inverted indexes that blow up under high-cardinality dimensions (per-broadcast paths, sessions, endpoints).
- Batch columnar engines handle high cardinality, but flush in batch windows instead of streaming sub-second incremental updates.
- Bespoke live stats protocols (`moq-stats` and custom aggregators) hardcode media structs, lack durable history, and cannot carry arbitrary user metrics.

`moq-dev/metrics` unifies all three over Media over QUIC:

- **Push-in (`kixel-net` `PUBLISH`):** Emitters push compact binary columnar batches (`Counter`, `Gauge`, `ExponentialHistogram`, and structured `Event`s) with zero route-table overhead, relay-verified `Metadata` (node/region/scope), and built-in backpressure (`PUBLISH_UPDATE`). Supports direct point-to-point pushes as well as multi-hop relay fan-in, plus Prometheus Remote Write 2.0, OTLP/HTTP, and `/metrics` scrape adapters.
- **3-tier streaming-first engine (design):**
  1. **Tier 1 (Live RAM):** Bounded per-series hot rings and incremental materialized views (`O(1)` folds for invertible aggregates, ordered indexes for `topk`/`min`/`max`, merged exponential histograms) with per-prefix cardinality ceilings (tested limits, with proven panic and OOM-abort freedom).
  2. **Tier 2 (Warm local LSM):** Immutable columnar blocks sorted by `(scope_prefix, metric_id, series_key, timestamp)` with per-block dictionaries and bitmap postings (no global RAM inverted index), columnar compression, and `1m`/`1h` rollups.
  3. **Tier 3 (Cold object storage):** Write-once time-keyed blocks (`<scope>/<res>/<start>-<end>.blk`) on S3/B2/R2.
- **Pull-out (`Service::Moq` timed tracks):** Canonical queries (excluding time range) map deterministically to self-describing cached timed MoQ tracks (`Timescale::MILLI`). Subscribing to `Time(now - 24h .. ∞)` replays Tier 3/2 blocks faster than real time and transitions into Tier 1's 1-second live tail on the same track, fanned out by relays at `O(1)` engine cost and scoped by MoQ path permissions.
- **One Rattle core:** Protocol codecs, histograms, query planning, cardinality bounds, incremental views, and block compaction are being built in `.rt` crates targeting a static x86-64 Linux server binary plus Rust (`mir2rs`) and WebAssembly (`snek js` / `mir2llvm`) bindings with zero Rust↔JS divergence.

## Status and crates

The foundational `m0` and initial `m1` crates listed below are implemented today; incremental views, durable storage tiers, ingest adapters, MoQ query tracks, and the native server binary are planned across `m1`–`m4` (see [quest/README.md](quest/README.md)).

| Crate | Purpose | Proven vs. tested |
| --- | --- | --- |
| [`metrics_core`](rattle/metrics_core/README.md) | Shared scopes, selectors, finite binary64 values, and canonical varints. | Termination, panic freedom, fallible allocation, prefix containment and finite bit construction **proven**. Escapes and integer encodings **tested** across Rust and WebAssembly. |
| [`metrics_wire`](rattle/metrics_wire/README.md) | Canonical scopes, labels, finite numeric values, `EndOfSeries`, structured events, and `MW01` v2 columnar batch codec. | `#![never_panics]`, `#![total]`, fallible allocation, and primitive/column codec round-trips **proven**; full batch round-trip and Rust/WASM parity **tested**. |
| [`metrics_sketch`](rattle/metrics_sketch/README.md) | Bounded sparse base-2 exponential histograms with folding, merge, interval delta, and quantile estimation. | `#![never_panics]`, `#![total]`, bucket layout, exact count conservation, and monotone rank lookup **proven**; IEEE-754 quantile error and Rust/WASM parity **tested**. |
| [`metrics_ring`](rattle/metrics_ring/README.md) | Tier 1 in-memory hot rings, SipHash-1-3 slab indexing, deduplication, and per-prefix cardinality ceilings with overflow folding. | `#![never_panics]`, `#![total]`, and fallible allocation **proven**; exact Delta conservation, memory/limit bounds, and Rust/WASM parity **tested**. |
| [`metrics_query`](rattle/metrics_query/README.md) | Canonical query AST, bounded pipeline parser, scope authorization, and self-describing `<scope>/.metrics/q/<base64url>` track names. | `#![never_panics]`, `#![total]`, prefix/authorization postconditions, and `canonical_round_trip` **proven**; normalization and Rust/WASM parity **tested**. |
| [`metrics_smoke`](rattle/metrics_smoke/README.md) | Minimal end-to-end smoke crate exercising Rattle proofs and Rust, WasmGC, and LLVM wasm32 codegen. | Exact successor of every `u8` **proven**; generated Rust and both WebAssembly bindings **tested**. |

Each crate's README documents the exact proof boundary. Proofs cover the Rattle MIR; translation (`mir2rs`, `mir2wasmgc`, `mir2llvm`) and target runtimes are tested.

## Development

With [Nix (flakes enabled)](https://nixos.org/download/) and [Quest](https://github.com/kixel-ai/quest/blob/main/SETUP.md) installed:

```sh
nix develop --command quest gate just ci
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for individual `just` commands, MIR hash regeneration, and PR conventions.

## Further reading

- [VISION.md](VISION.md) — architecture pillars, north star, and anti-goals.
- [quest/README.md](quest/README.md) — milestone roadmap (`m0`–`m4`) and settled design decisions.
- [CONTRIBUTING.md](CONTRIBUTING.md) — development environment, proofs, commits, and landing.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
