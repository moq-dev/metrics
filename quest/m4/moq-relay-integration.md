# [M] Standard MoQ relay metric conventions and moq-stats replacement adapter

## Goal

Define the open, documented MoQ relay telemetry schema (metric names, label conventions, exponential histograms, and structured session outcomes) and ship a `moq-relay` emitter adapter (`moq-metrics-relay`) that replaces every capability of `moq-stats` (`Totals`, `Bucket`, `Prefix`, `Presence`, `Announced`, `Histogram` lag/drift, and `Outcome`s) using generic `moq-dev/metrics` primitives — proving full functional parity so `moq-dev/moq` can deprecate and retire `moq-stats`.

Non-goals: modifying `moq-dev/moq` directly in this repo (upstream wiring will reopen or refile `moq-dev/moq#14674` once this adapter ships) or billing/invoicing logic.

## Plan

- **Documented MoQ semantic conventions (`doc/moq-conventions.md`):**
  - Every relay media metric is emitted under its broadcast's own MoQ path `scope` (`<root>/<broadcast>`) with verified relay `Metadata` (`node`, `region`, `pop`, `principal_role=relay`) and bounded labels (`tier`, `role`, `transport`, `country`, `label`):
    - **Reserved namespace security:** the `moq.*` metric and event name prefix is reserved exclusively for authenticated relay principals (enforced by `/quest/m3/kixel-push-ingest.md` and HTTP ingest adapters); tenant publishers pushing custom metrics under the same scope are refused (`UNAUTHORIZED`) if they attempt to emit `moq.*`, preventing traffic/session forgery.
    - **Single prefix-tree `moq.*` counter family (`Delta { window_ms }` with per-destination `current - last_acked` diffing):** `moq.bytes`, `moq.frames`, `moq.groups`, `moq.dropped_bytes`, `moq.dropped_frames`, `moq.dropped_groups`, `moq.sessions_opened`, `moq.sessions_closed`, `moq.refusals` — emitted at each broadcast's real MoQ path with at most one unresolved batch per destination collector (per `/quest/m3/kixel-push-ingest.md`). Shed or expired groups merge forward into the next interval automatically, ambiguous reconnects retry under the same `(emitter_id, run_id, batch_id)` deduplicated before overflow folding, and high-cardinality subpaths collapse **only the child path** into each parent prefix's `overflow: true` series while **preserving verified relay `Metadata` (`node`, `region`, `pop`) and bounded labels (`tier`, `role`, `transport`, `country`)** out of `metrics_ring`'s bounded shared label pool, half of which only verified labels can use — so totals at every prefix depth stay 100% exact, and per-tier, per-role, per-region, and per-country breakdowns stay exact while the pool (`with_detail`, sized for this family) has room, without maintaining a duplicate `moq.root.*` metric family.
    - Gauges: `moq.sessions_active`, `moq.announced` (boolean/start timestamp per side), `moq.viewers_active`.
    - ExponentialHistograms (byte-weighted): `moq.egress_lag_ms`, `moq.ingress_drift_ms`.
    - Structured `Event`s (with `(verified_principal, run_id, seq)`): `moq.session.refused`, `moq.session.failed`, `moq.session.summary` (matching `moq-stats`'s `Outcome` taxonomy).
- **Native Rattle relay emitter adapter (`rattle/metrics_relay/`):**
  - Implement the relay semantic-convention adapter in proven Rattle (`rattle/metrics_relay/`, built on `rattle/metrics_client/` and `rattle/metrics_push/`), pushing compact columnar batches over `kixel-net` `PUBLISH` and replacing per-node JSON snapshot broadcasts and custom `grace`/`epoch` folding; expose `[rs]` exports for `snek rs materialize` only if downstream `moq-relay` still needs a transitional Rust package while completing its own Rattle migration (no permanent hand-written Rust in `rs/moq-metrics-relay/`).
  - **Unparseable broadcast path isolation:** before pushing a batch, map every broadcast path through `metrics_core::Scope::parse`; if a peer attempts to publish a MoQ path containing forbidden segments (`.metrics`, `.overflow`, `.`, `..`, `*`, `**`, control characters, or `> 32` segments / `> 4096` bytes) or a reserved leading-`.self` scope, fold its relay counters into the longest valid parent prefix (or a dedicated sanitized relay invalid-path scope) with a diagnostic counter so one malformed broadcast path can never trigger whole-batch rejection on the relay's shared telemetry stream.
- **Canonical query catalog for dashboards:**
  - Verify and test standard `metrics_query` v3 pipeline queries (`metrics('<scope>', '<metric>')` with explicit aggregation and relative `by (prefix(relative_depth))`) reproducing every view formerly hand-coded in `moq-stats::aggregate` and downstream aggregators: global totals (`<root>/**`), per-region, per-protocol/tier, per-country, top-N broadcasts, prefix rollups, single-broadcast breakdown, active sessions, `histogram_quantile` lag/drift, and recent history + live tail with `DataQuality` completeness verification.
- **Verification:**
  - Run a multi-relay integration test covering relay crashes, restarts minting fresh `run_id`, mid-stream reconnects (ambiguous retry dedup via `(emitter_id, run_id, batch_id)`), slow collector ACKs exceeding the emit interval, `PUBLISH_UPDATE` load shedding on one HA collector while its peer ACKs, tenant attempt to forge `moq.bytes` rejected with `UNAUTHORIZED`, and high-cardinality ephemeral paths triggering per-prefix `overflow: true` folding — verifying that prefix aggregates at every depth AND per-tier, per-role, per-region, and per-country totals match `moq-stats` ground truth with zero double-counting, regressions, or lost traffic.

## Required

- [Rattle-first emitter and query client SDK (published to Rust via snek rs materialize)](/quest/m4/rust-client-sdk.md) - builds on the native-Rattle emitter and query client SDK
- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - enforces collector-side ACK, dedup, and reserved `moq.*` authorization tested end to end

## Related

- [moq-dev/moq#14674](https://github.com/moq-dev/moq/issues/14674) - closed as unready until this adapter ships; reopen or refile for upstream `moq-relay` integration and `moq-stats` retirement
