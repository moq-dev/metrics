# [M] Standard MoQ relay metric conventions and moq-stats replacement adapter

## Goal

Define the open, documented MoQ relay telemetry schema (metric names, label conventions, exponential histograms, and structured session outcomes) and ship a `moq-relay` emitter adapter (`moq-metrics-relay`) that replaces every capability of `moq-stats` (`Totals`, `Bucket`, `Prefix`, `Presence`, `Announced`, `Histogram` lag/drift, and `Outcome`s) using generic `moq-dev/metrics` primitives — proving full functional parity so `moq-dev/moq` can deprecate and retire `moq-stats`.

Non-goals: modifying `moq-dev/moq` directly in this repo (upstream wiring lands via `moq-dev/moq#14674` once this adapter ships) or billing/invoicing logic.

## Plan

- **Documented MoQ semantic conventions (`doc/moq-conventions.md`):**
  - Every relay media metric is emitted under its broadcast's own MoQ path `scope` (`<root>/<broadcast>`) with verified relay `Metadata` (`node`, `region`, `pop`, `principal_role=relay`) and bounded labels (`tier`, `role`, `transport`, `country`, `label`):
    - **Reserved namespace security:** the `moq.*` metric and event name prefix is reserved exclusively for authenticated relay principals (enforced by `/quest/m3/kixel-push-ingest.md` and HTTP ingest adapters); tenant publishers pushing custom metrics under the same scope are refused (`UNAUTHORIZED`) if they attempt to emit `moq.*`, preventing traffic/session forgery.
    - **Bounded per-root cumulative totals** (`Cumulative { start_ms: Some(series_created_ms) }`, keyed by `(root, tier, role)` so they stay low-cardinality and never hit per-prefix child caps): `moq.root.bytes`, `moq.root.frames`, `moq.root.groups`, `moq.root.dropped_bytes`, `moq.root.dropped_frames`, `moq.root.dropped_groups`, `moq.root.sessions_opened`, `moq.root.sessions_closed`, `moq.root.refusals`.
    - **Per-broadcast counters (`Delta { window_ms }`):** `moq.bytes`, `moq.frames`, `moq.groups`, `moq.dropped_bytes`, `moq.dropped_frames`, `moq.dropped_groups`, `moq.sessions_opened`, `moq.sessions_closed`, `moq.refusals` — emitted as interval deltas from the relay's exact local counters so high-cardinality ephemeral paths fold cleanly and **exactly** into the collector's per-prefix `overflow: true` bucket when caps trigger.
    - Gauges: `moq.sessions_active`, `moq.announced` (boolean/start timestamp per side), `moq.viewers_active`.
    - ExponentialHistograms (byte-weighted): `moq.egress_lag_ms`, `moq.ingress_drift_ms`.
    - Structured `Event`s (with `(verified_principal, run_id, seq)`): `moq.session.refused`, `moq.session.failed`, `moq.session.summary` (matching `moq-stats`'s `Outcome` taxonomy).
- **Relay emitter bridge (`rs/moq-metrics-relay/`):**
  - Drains `moq_net::stats::Registry` (or hooks directly into relay events) and pushes compact columnar batches over `kixel-net` `PUBLISH`, replacing per-node JSON snapshot broadcasts and custom `grace`/`epoch` folding.
- **Canonical query catalog for dashboards:**
  - Verify and test standard pipeline queries reproducing every view formerly hand-coded in `moq-stats::aggregate` and downstream aggregators: global totals, per-region, per-protocol/tier, per-country, top-N broadcasts, prefix rollups (`by (prefix(depth))`), single-broadcast breakdown, active sessions, and recent history + live tail.
- **Verification:**
  - Run a multi-relay integration test (including relay crashes, restarts minting fresh `run_id` and `series_created_ms`, mid-stream reconnects, tenant attempt to forge `moq.bytes` rejected with `UNAUTHORIZED`, and high-cardinality ephemeral paths triggering prefix caps) verifying that both bounded per-root cumulative totals (`moq.root.*`) and per-prefix aggregated Delta totals (including `overflow: true`) match `moq-stats` ground truth with zero counter regressions.

## Required

- [Zero-divergence Rust (mir2rs) and browser WASM (snek js) SDKs](/quest/m4/rust-and-wasm-sdks.md) - builds on the Rust emitter and query SDKs

## Related

- [moq-dev/moq#14674](https://github.com/moq-dev/moq/issues/14674) - upstream `moq-relay` integration and `moq-stats` retirement tracking issue
