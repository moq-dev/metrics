# [M] Proven sans-IO alert evaluator and notification state machine (metrics_alert)

## Goal

Ship `rattle/metrics_alert`: a pure, zero-I/O proven Rattle crate implementing the typed alert rule evaluator state machine (`Pending` / `Firing` / `Resolved` / `Held`), `for` durations, maintenance-hold suppression, alert grouping/repeat intervals, HA deduplication and active/standby primary-heartbeat logic, dead-man heartbeat emission, and bounded notification payload builders + retry queues — building directly on `metrics_core` so alerting core logic proves and lands in parallel with `m0`/`m1`/`m2`.

Non-goals: PromQL expression parsing or evaluation (`/quest/m4/promql-evaluator-core.md`), or wiring the evaluator loop, webhook/SMTP socket I/O, and `moq-metrics alert-test` CLI into `moq-metrics` (`/quest/m4/promql-compat-and-alerts.md`).

## Plan

- **Declarative alert rule model & sans-IO state machine (`rattle/metrics_alert/src/eval.rt`):**
  - Model typed alert rules (rule ID, opaque query reference for either canonical pipeline or PromQL rules, threshold/comparator, `for` duration, explicit resolve-on-healthy-value semantics, maintenance-hold suppression hooks, and grouping/repeat intervals) using `metrics_core::{Scope, valid_text, Finite}`.
  - Drive rule transitions purely via `Evaluator::tick(now_ms, evaluated_series)` over bounded active-alert tables keyed by fingerprint using `BTreeMap::try_put` with explicit capacity and allocation errors, cleanly tracking `Pending`, `Firing`, `Resolved`, and `Held` states per alert fingerprint without unbounded label/group growth.
- **HA deduplication & dead-man heartbeat (`rattle/metrics_alert/src/ha.rt`):**
  - Emit a deterministic `(rule_id, fingerprint, starts_at)` deduplication key for receivers that support it.
  - Implement active/standby primary-heartbeat tracking (standby promotes only on primary heartbeat timeout and yields cleanly on recovery) so dual-push active/active HA pairs never double-page non-deduping webhooks (such as Discord), plus a built-in dead-man heartbeat emitter so external monitors detect evaluator stalls.
- **Bounded notification payload formatters & backoff queue (`rattle/metrics_alert/src/notify.rt`):**
  - Build strictly size-bounded notification payloads for Discord, email/SMTP, PagerDuty/incident.io, and templated JSON webhooks, scheduled through a bounded sans-IO backoff/retry state machine returning concrete dispatch actions for the host transport.
- **Proofs & verification:**
  - Prove `#![never_panics]`, `#![total]`, OOM-abort freedom under `specs/Allows.antt` (`fallible_allocations` for table growth and payloads, `no_more` for read-only lookups), and bounded active-alert / pending-dispatch ceilings across `Pending` / `Firing` / `Resolved` / `Held` transitions.
  - Ship a deterministic simulated-clock replay test suite verifying `for` durations, flapping and resolve-on-healthy transitions, maintenance-hold suppression, alert grouping/repeat intervals, HA active/standby promotion without double-paging, dead-man heartbeat timing, and retry backoff caps.


Decided 2026-12-28 (afk, `/quest-afk` anti-misuse contract):
- ✅ Require explicit `AlertHaMode::Standalone | Primary { peer } | Standby { primary }` and `OnIncompleteData::Hold | Alert | EvaluateAnyway`. Alert evaluation consumes scoped `DataQuality`, including `TYPE_MISMATCH_SKIPPED`, so incomplete data never silently resolves an incident.

## Required
- [Typed auth, range, and quality primitives](/quest/m0/core-auth-and-range-primitives.md) - supplies `DataQuality`

## Related

- [Mount PromQL HTTP endpoints, alert loop, webhook delivery, and alert-test CLI](/quest/m4/promql-compat-and-alerts.md) - mounts `metrics_alert` on `moq-metrics` with HTTP/SMTP delivery and `moq-metrics alert-test`
- [Proven PromQL parser, bounded NFA regex matcher, and vector evaluator (metrics_promql)](/quest/m4/promql-evaluator-core.md) - evaluates PromQL alert expressions fed into `metrics_alert`

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
