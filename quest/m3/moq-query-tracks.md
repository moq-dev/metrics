# [M] Serve canonical live+historical queries over Service::Moq timed tracks

## Goal

Expose the 3-tier engine's queries directly over standard `Service::Moq` (`moq-lite`) timed tracks (`Timescale::MILLI`): any subscriber holding a MoQ `Subscribe` grant on `<scope>` can subscribe to a canonical query track under `<scope>/.metrics/...`, receive faster-than-real-time historical backfill for `Time(A..B)` from Tier 3/Tier 2 blocks, and seamlessly continue onto Tier 1's 1-second incremental live tail on the exact same track — cached and fanned out by relays across all viewers sharing the query.

Non-goals: PromQL syntax parsing (`/quest/m4/promql-compat-and-alerts.md`) or custom media-only dashboard layouts.

## Plan

- **Stateless track addressing (`rattle/metrics_serve/src/tracks.rt`):**
  - Support two stateless MoQ-native query paths under any authorized `<scope>` (zero server-side query registration state, surviving restarts and HA failover identically):
    1. **Self-describing canonical query tracks:** `<scope>/.metrics/q/<canonical-b64url>` carrying the canonicalized binary `metrics_query` v2 `Plan` (with `scope.prefix` omitted from the base64url suffix and reconstructed from `<scope>`, <= 1,024 bytes total, excluding `Time(start..end)` which rides on the MoQ subscription). The server decodes, validates, and intersects the query with the subscriber's MoQ `Subscribe` grant on `<scope>`, refusing any query escaping `<scope>` with `UNAUTHORIZED`.
    2. **Named / preset views:** `<scope>/.metrics/view/<name>` (config-defined aliases such as `totals`, `regions`, `top-egress`) compiled into the exact same canonical `metrics_query::Plan` so short bookmarked paths share the underlying live view with equivalent ad-hoc queries.
- **Timed group framing (`rattle/metrics_serve/src/stream.rt`):**
  - Every track uses `Timescale::MILLI` with group start = bucket/tick Unix milliseconds (matching `moq-control`'s `Feed` pattern):
    - Historical `Time(start..end)` requests stream compacted Tier 3/2 buckets at full transport speed (faster-than-real-time backfill) with keyframe groups at clean boundaries.
    - Open-ended live requests transition at `handoff_ms` into Tier 1 `metrics_live` frames (keyframe every N ticks + compact delta frames in between) and drop gaps cleanly so late joiners never stall waiting on empty ticks.
    - Demand-driven lifecycle: spin up a `metrics_live` view only when a track has active demand and tear it down after a bounded idle grace when the last subscriber leaves (zero cost when unwatched).
- **Server binary mounting (`rattle/metrics_server/`):**
  - Mount `Service::Moq` query track serving directly onto `moq-metrics`'s transport-agnostic `Engine` and event loop (wiring MoQ `Subscribe` grant enforcement and live/historical stream handoff).
- **Proofs & verification:**
  - Prove `#![never_panics]`, strict grant-scope containment (a subscriber granted `G` never observes a sample or event outside `G`), and monotonic group-key progression across history-to-live handoff.
  - End-to-end relay fan-out & soak test against the `moq-metrics` binary: 100 concurrent subscribers watching the same canonical query through `moq-relay` trigger exactly 1 live view evaluation on the metrics server, sustaining 100k samples/sec ingest + concurrent live MoQ subscribers + background compaction without missed ticks or memory growth.

## Required

- [Cold object-store tier, micro-block recovery, and 3-tier range stitching (metrics_store)](/quest/m2/object-store-cold-tier.md) - supplies the stitched history-to-live stream
- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - hosts `Service::Moq` query tracks on its transport-agnostic `Engine`

## Related

- [Zero-divergence Rust (mir2rs) and browser WASM (snek js) SDKs](/quest/m4/rust-and-wasm-sdks.md) - consumes these timed tracks in Rust and browsers

## Hosts

- linux - Rattle proving runs on Linux
