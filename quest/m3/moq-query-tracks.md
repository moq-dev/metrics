# [M] Serve canonical live+historical queries over Service::Moq timed tracks

## Goal

Expose the 3-tier engine's queries directly over standard `Service::Moq` (`moq-lite`) timed tracks (`Timescale::MILLI`): any subscriber holding a MoQ `Subscribe` grant on `<scope>` can subscribe to a canonical query track under `<scope>/.metrics/...`, receive faster-than-real-time historical backfill for `Time(A..B)` from Tier 3/Tier 2 blocks, and seamlessly continue onto Tier 1's 1-second incremental live tail on the exact same track — cached and fanned out by relays across all viewers sharing the query.

Non-goals: PromQL syntax parsing (`/quest/m4/promql-compat-and-alerts.md`) or custom media-only dashboard layouts.

## Plan

- **Query registration & track addressing (`rattle/metrics_serve/src/tracks.rt`):**
  - Support two ergonomic MoQ-native query paths under any authorized `<scope>`:
    1. **Direct parameterized tracks** for common built-in views and canonical query strings (URL/path-safe encoded pipeline query or hash after lightweight registration over `kixel-net` `DIAL` / HTTP / track metadata), strictly scoped so a subscriber under grant `<scope>` can never read metrics outside `<scope>`.
    2. **Named / preset views** (optional config-defined aliases such as `totals`, `regions`, `top-egress`) backed by the exact same canonical `metrics_query::Plan` so dashboards and CLI users can bookmark short paths while sharing cache entries with equivalent ad-hoc queries.
- **Timed group framing (`rattle/metrics_serve/src/stream.rt`):**
  - Every track uses `Timescale::MILLI` with group start = bucket/tick Unix milliseconds (matching `moq-control`'s `Feed` pattern):
    - Historical `Time(start..end)` requests stream compacted Tier 3/2 buckets at full transport speed (faster-than-real-time backfill) with keyframe groups at clean boundaries.
    - Open-ended live requests transition at `handoff_ms` into Tier 1 `metrics_live` frames (keyframe every N ticks + compact delta frames in between) and drop gaps cleanly so late joiners never stall waiting on empty ticks.
    - Demand-driven lifecycle: spin up a `metrics_live` view only when a track has active demand and tear it down after a bounded idle grace when the last subscriber leaves (zero cost when unwatched).
- **Proofs & verification:**
  - Prove `#![never_panics]`, strict grant-scope containment (a subscriber granted `G` never observes a sample or event outside `G`), and monotonic group-key progression across history-to-live handoff.
  - End-to-end relay fan-out test: 100 concurrent subscribers watching the same canonical query through `moq-relay` trigger exactly 1 live view evaluation on the metrics server.

## Required

- [Cold object-store tier, WAL recovery, and 3-tier range stitching (metrics_store)](/quest/m2/object-store-cold-tier.md) - supplies the stitched history-to-live stream

## Related

- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - wires track serving into the server binary
- [Zero-divergence Rust (mir2rs) and browser WASM (snek js) SDKs](/quest/m4/rust-and-wasm-sdks.md) - consumes these timed tracks in Rust and browsers

## Hosts

- linux - Rattle proving runs on Linux
