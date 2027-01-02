# [M] Mount live alert loop, HA webhook/SMTP delivery, and alert-test CLI on moq-metrics

## Goal

Mount `rattle/metrics_alert` onto `moq-metrics`: drive the continuous alert evaluation loop for canonical `metrics_query` and `metrics_promql` rules with active/standby HA heartbeat failover, deliver notifications over audited outbound HTTPS webhooks and SMTP/TLS (with RFC 5322/2047 MIME framing at the transport edge), and ship the deterministic `moq-metrics alert-test` CLI replay subcommand.

Non-goals: writing the pure alert evaluator state machine (`rattle/metrics_alert`), mounting PromQL HTTP read endpoints, or putting MIME/SMTP formatting back into the sans-IO alert core.

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Split live alerting, outbound delivery, and `alert-test` CLI from PromQL HTTP routes:** Live webhook/SMTP alert delivery requires outbound TLS client sockets and explicit Landlock TCP egress allowlists, sharing the outbound TLS seam established in `m3/server-tier3-s3.md`, whereas PromQL HTTP read routes need no outbound networking (rejected: bundling both into a single `[S]` quest).

- **Live alert evaluation loop & HA failover (`rattle/metrics_server/`):**
  - Load and validate alert rule configurations and route credentials before Landlock confinement.
  - Drive `rattle/metrics_alert::Evaluator` on `moq-metrics`'s timer loop against both canonical `metrics_query` pipelines and `metrics_promql` rules via the server’s `promql::Reader::evaluate`, propagating scoped `DataQuality` into `OnIncompleteData` handling.
  - Wire active/standby primary-heartbeat exchange and dead-man heartbeat dispatch so dual-push HA collectors fail over cleanly without double-paging non-deduping sinks (such as Discord). Before mounting, fix the three `rattle/metrics_alert` HA/payload edge cases found in `#124`:
    - Order primary heartbeats by `(run_id, seq)` — treating any new `run_id` as a fresh sequence and rejecting only stale `seq <= last_seq` within the same `run_id` — and track liveness on the standby's monotonic clock instead of rejecting `at_ms <= last.sent_at` on primary wall clock (`rattle/metrics_alert/src/ha.rt:161`), so neither a primary backward NTP step nor a primary restart with a lower `run_id` can cause split-brain standby promotion and double-paging.
    - Fix missed immediate repeat notification on first standby promotion (`rattle/metrics_alert/src/eval.rt:251-254, 370`, where suppressed `last_notification == None` prevents `pending_repeat` from firing on promotion).
    - Include the `firing` / resolved status field in `JsonWebhook` serialized payloads (`rattle/metrics_alert/src/notify.rt:128-135, 171-177`).
- **Outbound webhook & SMTP/MIME delivery (`rattle/metrics_server/`, `rattle/metrics_server_core/`):**
  - Reuse the bounded outbound TLS client seam, pre-Landlock DNS `Resolver` + periodic IP re-resolution (so webhook/SMTP CDN IP rotation never wedges delivery behind Landlock), and pre-Landlock endpoint/port allowlisting established in [Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation](/quest/m3/server-tier3-s3.md), granting Landlock TCP connect rights strictly to configured alert/SMTP/HA-peer ports and confining connect syscalls in `specs/Allows.antt`.
  - Deliver structured alert payloads from `metrics_alert` to Discord, PagerDuty/incident.io, templated JSON webhooks, and SMTP/TLS—implementing RFC 5322/2047 MIME email framing strictly at this server transport edge.
- **Deterministic `alert-test` CLI (`rattle/metrics_server/src/main.rt`):**
  - Add `moq-metrics alert-test` evaluating rule configs deterministically against fixture series with a simulated clock via `metrics_alert` + `metrics_promql` (and canonical `metrics_query`), requiring zero network access.
- **Verification:**
  - Integration-test dual-push HA single-delivery alerting against local mock HTTPS webhook and SMTP sinks (verifying failover with pre+post-heartbeat firing members never double-pages Discord, dead-man alerts fire on stall, and Landlock blocks unauthorized outbound ports).
  - Test `moq-metrics alert-test` deterministically against recorded fixtures covering `OnIncompleteData`, grouping, inhibition/silencing, and resolved transitions.
  - Regenerate and publish MIR for `metrics_server_core` and `metrics_server`; pass `nix develop --command just ci` on x86-64 Linux.

## Required

- [Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation](/quest/m3/server-tier3-s3.md) - establishes the outbound TLS client seam, pre-Landlock DNS resolver, and Landlock TCP egress confinement reused by webhook/SMTP delivery
- [Add per-tenant query admission fairness, unified .self role checks, and monotonic block pins](/quest/m3/server-tenant-isolation-and-pin-safety.md) - decouples `promql::Reader` block pins from TLS `session: u64` so concurrent alert-loop evaluations cannot unpin active reads

## Related

- [Fix PromQL HTTP correctness, Grafana compatibility, pushdown, and honest output budgets](/quest/m3/server-promql-compat-and-correctness.md) - shares `promql::Reader::evaluate`

## Hosts

- linux - native Rattle server binary, Landlock confinement, and integration tests run on Linux
- x86_64 - native executable backend targets x86-64 Linux
