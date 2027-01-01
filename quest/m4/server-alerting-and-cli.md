# [M] Mount live alert loop, HA webhook/SMTP delivery, and alert-test CLI on moq-metrics

## Goal

Mount `rattle/metrics_alert` onto `moq-metrics`: drive the continuous alert evaluation loop for canonical `metrics_query` and `metrics_promql` rules with active/standby HA heartbeat failover, deliver notifications over audited outbound HTTPS webhooks and SMTP/TLS (with RFC 5322/2047 MIME framing at the transport edge), and ship the deterministic `moq-metrics alert-test` CLI replay subcommand.

Non-goals: writing the pure alert evaluator state machine (`rattle/metrics_alert`), mounting PromQL HTTP read endpoints (tracked in [Mount PromQL HTTP read and metadata endpoints on moq-metrics](/quest/m4/server-promql-http.md)), or putting MIME/SMTP formatting back into the sans-IO alert core.

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Split live alerting, outbound delivery, and `alert-test` CLI from PromQL HTTP routes:** Live webhook/SMTP alert delivery requires outbound TLS client sockets and explicit Landlock TCP egress allowlists, sharing the outbound TLS seam established in `m3/server-tier3-s3.md`, whereas PromQL HTTP read routes need no outbound networking (rejected: bundling both into a single `[S]` quest).

- **Live alert evaluation loop & HA failover (`rattle/metrics_server/`):**
  - Load and validate alert rule configurations and route credentials before Landlock confinement.
  - Drive `rattle/metrics_alert::Evaluator` on `moq-metrics`'s timer loop against both canonical `metrics_query` pipelines and `metrics_promql` rules, propagating scoped `DataQuality` into `OnIncompleteData` handling.
  - Wire active/standby primary-heartbeat exchange and dead-man heartbeat dispatch so dual-push HA collectors fail over cleanly without double-paging non-deduping sinks (such as Discord).
- **Outbound webhook & SMTP/MIME delivery (`rattle/metrics_server/`, `rattle/metrics_server_core/`):**
  - Reuse the bounded outbound TLS client seam and pre-Landlock endpoint/port allowlisting established in [Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation](/quest/m3/server-tier3-s3.md), granting Landlock TCP connect rights strictly to configured alert/SMTP/HA-peer ports and confining connect syscalls in `specs/Allows.antt`.
  - Deliver structured alert payloads from `metrics_alert` to Discord, PagerDuty/incident.io, templated JSON webhooks, and SMTP/TLS—implementing RFC 5322/2047 MIME email framing strictly at this server transport edge (matching the cleanup in `m3/adapters-promql-and-alert-cleanup.md`).
- **Deterministic `alert-test` CLI (`rattle/metrics_server/src/main.rt`):**
  - Add `moq-metrics alert-test` evaluating rule configs deterministically against fixture series with a simulated clock via `metrics_alert` + `metrics_promql` (and canonical `metrics_query`), requiring zero network access.
- **Verification:**
  - Integration-test dual-push HA single-delivery alerting against local mock HTTPS webhook and SMTP sinks (verifying failover with pre+post-heartbeat firing members never double-pages Discord, dead-man alerts fire on stall, and Landlock blocks unauthorized outbound ports).
  - Test `moq-metrics alert-test` deterministically against recorded fixtures covering `OnIncompleteData`, grouping, inhibition/silencing, and resolved transitions.
  - Regenerate and publish MIR for `metrics_server_core` and `metrics_server`; pass `nix develop --command just ci` on x86-64 Linux.

## Required

- [Strip email wire framing from metrics_alert, fix HA double-page, and fix OTLP/PRW2/PromQL regressions](/quest/m3/adapters-promql-and-alert-cleanup.md) - settles `metrics_alert`'s HA single-delivery fix and structured email payload API
- [Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation](/quest/m3/server-tier3-s3.md) - establishes the outbound TLS client seam and Landlock TCP egress confinement reused by webhook/SMTP delivery
- [Mount PromQL HTTP read and metadata endpoints on moq-metrics](/quest/m4/server-promql-http.md) - provides the shared native `metrics_server` store-backed PromQL evaluator reused by PromQL alert rules

## Hosts

- linux - native Rattle server binary, Landlock confinement, and integration tests run on Linux
- x86_64 - native executable backend targets x86-64 Linux
