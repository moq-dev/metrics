# [M] Standard MoQ relay metric conventions and moq-stats replacement adapter

## Goal

Define the open, documented MoQ relay telemetry schema (metric names, label conventions, exponential histograms, and structured session outcomes) and ship a `moq-relay` emitter adapter (`moq-metrics-relay`) that replaces every capability of `moq-stats` (`Totals`, `Bucket`, `Prefix`, `Presence`, `Announced`, `Histogram` lag/drift, and `Outcome`s) using generic `moq-dev/metrics` primitives — proving full functional parity so `moq-dev/moq` can deprecate and retire `moq-stats`.

Non-goals: modifying `moq-dev/moq` directly in this repo (upstream wiring lands via `moq-dev/moq#14674` once this adapter ships) or billing/invoicing logic.

## Plan

- **Documented MoQ semantic conventions (`doc/moq-conventions.md`):**
  - Every relay media metric is emitted under its broadcast's own MoQ path `scope` (`<root>/<broadcast>`) with verified relay `Metadata` (`node`, `region`, `pop`) and bounded labels (`tier`, `role`, `transport`, `country`, `label`):
    - Counters (`Cumulative { start_ms }`): `moq.bytes`, `moq.frames`, `moq.groups`, `moq.dropped_bytes`, `moq.dropped_frames`, `moq.dropped_groups`, `moq.sessions_opened`, `moq.sessions_closed`, `moq.refusals`.
    - Gauges: `moq.sessions_active`, `moq.announced` (boolean/start timestamp per side), `moq.viewers_active`.
    - ExponentialHistograms (byte-weighted): `moq.egress_lag_ms`, `moq.ingress_drift_ms`.
    - Structured `Event`s: `moq.session.refused`, `moq.session.failed`, `moq.session.summary` (matching `moq-stats`'s `Outcome` taxonomy).
- **Relay emitter bridge (`rs/moq-metrics-relay/`):**
  - Drains `moq_net::stats::Registry` (or hooks directly into relay events) and pushes compact columnar batches over `kixel-net` `PUBLISH`, replacing per-node JSON snapshot broadcasts and custom `grace`/`epoch` folding.
- **Canonical query catalog for dashboards:**
  - Verify and test standard pipeline queries reproducing every view formerly hand-coded in `moq-stats::aggregate` and downstream aggregators: global totals, per-region, per-protocol/tier, per-country, top-N broadcasts, prefix rollups (`by (prefix(depth))`), single-broadcast breakdown, active sessions, and recent history + live tail.
- **Verification:**
  - Run a multi-relay integration test (including relay crashes, restarts, mid-stream reconnects, and high-cardinality ephemeral paths triggering prefix overflow rollup) comparing `moq-dev/metrics` query outputs against `moq-stats` ground truth with zero counter regressions.

## Required

- [Zero-divergence Rust (mir2rs) and browser WASM (snek js) SDKs](/quest/m4/rust-and-wasm-sdks.md) - builds on the Rust emitter and query SDKs

## Related

- [moq-dev/moq#14674](https://github.com/moq-dev/moq/issues/14674) - upstream `moq-relay` integration and `moq-stats` retirement tracking issue
