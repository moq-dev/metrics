# [M] Sans-IO MoQ query track router and timed group framing (metrics_serve)

## Goal

Ship `rattle/metrics_serve`: the pure, sans-IO proven Rattle query track router and `Timescale::MILLI` timed group framer that maps stateless `<scope>/.metrics/q/<canonical-b64url>` and `<scope>/.metrics/view/<name>` tracks onto `metrics_store`'s stitched history-to-live streams, enforces MoQ `Subscribe` grant containment, and manages demand-driven live view lifecycles — running in parallel with `moq-metrics` server assembly (`/quest/m3/native-server-and-http.md`).

Non-goals: mounting onto the native `moq-metrics` server loop or running live `moq-relay` soak tests (`/quest/m3/moq-query-tracks.md`), PromQL syntax parsing (`/quest/m4/promql-evaluator-core.md`), or browser SDK bindings (`/quest/m4/wasm-sdk.md`).

## Plan

- **Stateless track addressing (`rattle/metrics_serve/src/tracks.rt`):**
  - Support two stateless MoQ-native query paths under any authorized `<scope>` (zero server-side query registration state, surviving restarts and HA failover identically):
    1. **Self-describing canonical query tracks:** `<scope>/.metrics/q/<canonical-b64url>` carrying the canonicalized binary `metrics_query` v3 `Plan` (with `scope.prefix` omitted from the base64url suffix and reconstructed from `<scope>`, <= 1,024 bytes total, excluding `TimeRange` which rides on the MoQ subscription). Decode and authorize into an `AuthorizedPlan` against the subscriber's `metrics_core::Grant`, refusing any query escaping `<scope>` with `UNAUTHORIZED`.
    2. **Named / preset views:** `<scope>/.metrics/view/<name>` (config-defined aliases such as `totals`, `regions`, `top-egress`) compiled and authorized into the exact same canonical `AuthorizedPlan` so short bookmarked paths share the underlying live view (keyed by `canonical_bytes` with `SeededState` SipHash-1-3) with equivalent ad-hoc queries.
- **Timed group framing (`rattle/metrics_serve/src/stream.rt`):**
  - Keep the timed-group codec portable across `mir2rs` and `snek js`. Frame the `metrics_live` payload intact, preserving its relative header offsets, 8-byte-aligned little-endian columns and single UTF-8 table. Keep Linux I/O and the `calls_named` policy in the server mount.
  - Every track uses `Timescale::MILLI` with group start = bucket/tick Unix milliseconds (matching `moq-control`'s `Feed` pattern) and carries `metrics_core::DataQuality` flags in every keyframe/delta group header:
    - Historical `TimeRange::Closed` requests stream compacted Tier 3/2 buckets at full transport speed (faster-than-real-time backfill) with keyframe groups at clean boundaries.
    - Open-ended `TimeRange::Live` requests transition at `handoff_ms` into Tier 1 `metrics_live` frames (keyframe every N ticks + compact delta frames in between) and drop gaps cleanly so late joiners never stall waiting on empty ticks.
    - Demand-driven lifecycle: spin up a `metrics_live` view only when a track has active demand and tear it down after a bounded idle grace when the last subscriber leaves (zero cost when unwatched).
- **Proofs & verification:**
  - Prove `#![never_panics]`, `no_more` for header reads under `specs/Allows.antt`, strict grant-scope containment (a subscriber granted `G` never observes a sample or event outside `G`), and monotonic group-key progression across history-to-live handoff.
  - Unit- and differential-test track decoding, preset alias sharing, demand/idle-grace teardown, and recorded timed-group fixtures usable directly by `@moq/metrics` and `moq-metrics-client`.
  - Check scoped `DataQuality` and `folded_mask` across the handoff and refuse unauthorized preset and ad-hoc subscriptions.

## Required

- [Fail-closed query grammar and typed authorization](/quest/m1/query-fail-closed-and-typed-auth.md) - supplies v3 track decoding and `AuthorizedPlan`
- [Unified 3-tier range query reader and live handoff (metrics_store)](/quest/m2/three-tier-range-reader.md) - supplies the stitched history-to-live stream

## Related

- [Mount Service::Moq query tracks on moq-metrics and relay fan-out soak](/quest/m3/moq-query-tracks.md) - mounts `metrics_serve` onto `moq-metrics` and runs the 100-subscriber relay soak
- [Zero-divergence browser and JS WASM SDK (metrics_sdk and @moq/metrics)](/quest/m4/wasm-sdk.md) - decodes these timed groups in browsers via `rattle/metrics_sdk`
- [Zero-divergence Rust emitter and query SDK (moq-metrics-client)](/quest/m4/rust-client-sdk.md) - consumes these timed tracks in Rust

## Hosts

- linux - Rattle proving runs on Linux
