# [S] Mount Service::Moq query tracks on moq-metrics and relay fan-out soak

## Goal

Mount `rattle/metrics_serve` onto `moq-metrics`'s transport-agnostic `Engine` and native `Service::Moq` event loop so any authorized subscriber — via a `moq-auth` read-only mount (`.metrics` → `.metrics/<root>`) or explicit `Subscribe` grant covering `.metrics/<scope>` at a relay, or, on direct `moq-metrics` connections, a `.metrics/<scope>` or mounted JWT grant or an `auth.json` principal's `<scope>` grant — can subscribe to Broadcast `.metrics/<scope>` Tracks `q/<canonical-b64url>`, `view/<name>`, and `catalog` over `Service::Moq`, receiving deterministic epoch-aligned multi-frame keyframe+delta `Timescale::MILLI` Groups with `Compression::Deflate`, where `FETCH` replays Tier 3/2 history and stitches cleanly onto live `SUBSCRIBE` on relays at O(1) server evaluation cost.

Non-goals: browser SDK bindings (`/quest/m3/sdk-moq-client-alignment.md`) and the Rust client SDK (`/quest/m4/rust-client-sdk.md`), which consume these tracks downstream.

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` MoQ alignment):
- ✅ **Claim hidden prefix `.metrics` (or sharded `.metrics/<tenant>`) with distinct `Identity` per HA collector replica, serving split `SUBSCRIBE` + `FETCH` with `Deflate`, `TRACKS` (`0x8`), `Mode::Timing`, and `GOAWAY` drain:** Eliminates media broadcast path collisions, enables `moq-relay` `GroupCache` + `FetchCoalescer` 1× backbone stitching across heterogeneous lookbacks, prevents frame splicing across uncoordinated HA replicas (Rendezvous Hash pins each `.metrics/<scope>` to one replica while `origin.follow()` fails over cleanly), keeps Group Keys strictly deterministic across `FETCH` and `SUBSCRIBE` (omitting mid-epoch `TrackInfo.Refresh`), and exposes presets/schema natively via `TRACKS` + `catalog` (rejected: claiming `<scope>` directly; sharing one `Identity` across uncoordinated live HA replicas; serving history+live inside one stateful `SUBSCRIBE` stream).

- **Server binary mounting (`rattle/metrics_server/`):**
  - Claim configurable hidden `Service::Moq` prefix(es) (default `.metrics`, or per-shard `.metrics/<tenant>`) under a fresh collector `Identity` per replica.
  - Enforce subscriber authorization accurately across both deployment paths using role-checked `ReadAuthority` (never bare `Grant` without `PrincipalRole`, so `.self` role confinement applies identically to MoQ query tracks as to HTTP/PromQL!):
    - *Via `moq-relay`:* rely on `moq-auth` read-only `mounts: { ".metrics": ".metrics/<root>" }` (or explicit `subscribe: [".metrics/<scope>"]`) at the relay edge, plus `moq-metrics`'s own role-checked `ReadAuthority` on `<scope>` inside `TrackRouter::resolve_for`.
    - *Direct to `moq-metrics`:* reuse `/quest/m3/server-moq-auth.md`'s normalized JWT claim translation (which maps `mounts: { ".metrics": ".metrics/<root>" }` and `subscribe: [".metrics/<scope>"]` into plain `metrics_core::Scope` read `Grant`s, ignoring `subscribe` prefixes outside `.metrics`, before `Grant` construction so the exact same JWT works through a relay, direct MoQ, and HTTPS!), cutting streams immediately on `AUTH` grant narrowing/revocation via active `ScopeView` permits.
  - Wire `rattle/metrics_serve` into `moq-metrics`'s `Engine` and native `Service::Moq` event loop:
    - Serve live `SUBSCRIBE` tracks from `metrics_live` views warmed to the current epoch + `lead_ms` horizon (deterministic epoch-aligned multi-frame keyframe+delta Groups, `Timescale::MILLI`, `Compression::Deflate`, `GROUP_END` / `GROUP_END_AT`, and `Prev`, without mid-epoch `Refresh`).
    - Serve bounded historical `FETCH` spans through `metrics_serve`'s stateless `FetchHandler` over `metrics_store` (emitting identical epoch-aligned Group Keys, multi-frame Groups, and `Prev` links so `moq-relay` caches and stitches `FETCH(< live_key)` → `SUBSCRIBE(>= live_key)` gap-free on Group boundaries without ever splicing frames inside a Group across evaluations).
    - Serve listed `view/<name>` presets and `catalog` via `TRACKS` (`0x8`) discovery, support `Mode::Timing` and `FETCH(Max Groups = 0)` probes, and emit `GOAWAY` (`0x5`) on graceful shutdown — allowing `Start::Position(G, k)` resume **only within the same publisher `Identity` / view**, while any failover to a different replica `Identity` resumes at the next Group or re-reads the current Group from **frame 0** (full keyframe) so per-view row numbering never corrupts dashboards.
- **Verification:**
  - Run an end-to-end relay fan-out & soak test against the compiled `moq-metrics` binary through `moq-relay`: verify that the exact same JWT (`mounts: { ".metrics": ".metrics/acme" }` and `subscribe: [".metrics/acme"]`) works through `moq-relay`, direct `Service::Moq`, and HTTPS `POST /v1/query`, while `subscribe: ["acme"]` alone cannot read `acme` metrics through any of the three, and a relay token with `Grant::Root` is refused `.metrics/.self` tracks; verify 100 concurrent subscribers watching the same `.metrics/<scope>` query (mixing live-only, `LiveBack(5m)`, and `Time(now - 1h)` lookbacks) trigger exactly 1 live view evaluation and 1 historical `FETCH` on the metrics server, sustaining 100k samples/sec ingest + concurrent live MoQ subscribers + `GOAWAY` replica failover (resyncing from frame 0 on `Identity` change with zero row corruption) + background compaction without missed ticks or memory growth.

## Waiting

- moq-dev/moq: native Rattle `moq-lite-08` / `kixel-00-wip` `Service::Moq` runtime and link control published for downstream Rattle binaries ([moq-dev/moq#14679](https://github.com/moq-dev/moq/issues/14679), [moq-dev/moq#15201](https://github.com/moq-dev/moq/issues/15201)) so `moq-metrics` has a MoQ event loop to mount `rattle/metrics_serve` onto

## Required

- [Align query broadcast/track namespace to .metrics and decouple path limits](/quest/m3/moq-query-namespace.md) - establishes `.metrics/<scope>` + `q/`/`view/`/`catalog` naming and decoupled path limits
- [Refactor metrics_serve to multi-frame keyframe+delta Groups and split SUBSCRIBE/FETCH](/quest/m3/moq-serve-multiframe-and-fetch.md) - supplies live `SUBSCRIBE`, stateless `FetchHandler`, and `catalog` track encoders
- [Accept verified moq-auth JWT tokens in moq-metrics](/quest/m3/server-moq-auth.md) - provides verified `moq-auth` JWT parsing and `.metrics/<scope>` / `mounts` claim normalization shared by HTTPS and direct `Service::Moq`

## Related

- [Rattle-first emitter and query client SDK (published to Rust via snek rs materialize)](/quest/m4/rust-client-sdk.md) - consumes these timed tracks in native Rattle and generated Rust crates
- [Standard MoQ relay metric conventions and moq-stats replacement adapter](/quest/m4/moq-relay-integration.md) - reuses `Service::Moq` `SUBSCRIBE` + `FETCH` for relay telemetry ingest
- [moq-dev/moq#15270](https://github.com/moq-dev/moq/issues/15270) - cacheable empty-span `FETCH_MISSING(Skipped)` proofs in `moq-lite-08` so sparse alert/error queries negatively cache on relays

## Hosts

- linux - native Rattle server binary and relay soak run on Linux
- x86_64 - native executable backend targets x86-64 Linux
