# [M] Rewrite metrics_alert group-notification state machine and fix HA replay, Held recovery, and email RFC bugs

## Goal

Fix the verified critical and high-severity state-machine, batch-ordering, HA-failover, `Held`-recovery, and RFC 5322/2047 email formatting bugs in `rattle/metrics_alert` — cleanly separating group-level notification/repeat state from per-fingerprint alert state — and back `README.md`'s proof claims with real MIR postconditions before mounting `metrics_alert` in `moq-metrics` (`/quest/m4/promql-compat-and-alerts.md`).

Non-goals: implementing HTTP/SMTP transport or the `moq-metrics alert-test` CLI (`/quest/m4/promql-compat-and-alerts.md`).

## Plan

- **Rewrite group-notification state separation & batch handling (`rattle/metrics_alert/src/eval.rt`):**
  - **Separate group incident/repeat state from per-fingerprint `Pending`/`Firing`/`Held` state (`eval.rt:336-353, 411-415`):** the root cause of late-joining group members emitting a duplicate `AlertAction::Started` on the next tick and silently dropping active `Repeated` notifications is splitting group timing across per-member `ActiveAlert.{notified, last_notification}` and `group_last_notification`. Move repeat cadence and group announcement tracking cleanly to group-level state (deciding and enforcing one clear late-join rule immediately on `Pending -> Firing`), never advancing repeat timers when a notification is suppressed, and delete the dead `AlertState::Resolved` branches (`eval.rt:322, 382`).
  - **Fix duplicate fingerprints in `tick_owned` (`eval.rt:178-194`):** the two-pass loop currently reorders `[high(7), end_of_series(7)]` (leaving an ended series stuck `Firing`) and drops `healthy(7)` in `[high(7), healthy(7)]`. Evaluate each fingerprint's samples strictly in input order without splitting or dropping duplicates (preserving `tests/metrics_alert.rs`'s randomized duplicate-fingerprint script coverage and ensuring one duplicate row never halts other alerts in the rule).
  - **Fix `replay_firing` failover bugs (`eval.rt:213-244`):**
    - Use `last = max(self.group_last_notification, last_primary_heartbeat)` so a stale heartbeat never moves `group_last_notification` backwards.
    - Never set `alert.notified = true` for a post-heartbeat alert (`fired_at > last_primary_heartbeat`) whose replay event was skipped (e.g., when `now_ms == last_primary_heartbeat` or mixed with pre-heartbeat alerts); ensure every unannounced firing group pages once on promotion and synchronizes group repeat timing.
  - **Fix `Held` state recovery (`eval.rt:328-355, 370`):** when `resolve_on_healthy == false` and a `Held` alert (whose `held_from == Firing`) receives a healthy sample, restore `AlertState::Firing` instead of latching in `Held` forever; emit an explicit transition event when leaving `Held` back to `Firing`/`Pending` so event-driven consumers never stay stuck showing `Held`.
- **Harden HA state machine and notification builders (`rattle/metrics_alert/src/{ha,notify}.rt`):**
  - **Reject stale heartbeats on promoted standby (`ha.rt:140-150`):** pass `now_ms` (or track `last_tick_ms`) into `receive_primary_heartbeat` and ignore heartbeats already older than `heartbeat_timeout_ms` so a delayed packet cannot trigger a spurious `Yielded -> Promoted` flap; return `HaAction::Emit` (no-op) rather than `Suppress` when called on `Primary`/`Standalone`.
  - **Fix `EmailSmtp` RFC 5322 & RFC 2047 violations (`notify.rt:45-56, 78-114, 170-182`):** reject bare `\r` (or normalize `\r` to `\r\n`) in `valid_body`/`put_email_body` to prevent RFC 5322 §2.3 violations and SMTP smuggling; fold `=?UTF-8?B?...?=` Subject encoded-words to `<= 75` characters per RFC 2047 §2 (`\r\n ` continuation); enforce `<= MAX_EMAIL_LINE_BYTES` (998) on `From:` and `To:` headers as well as body lines.
  - **Bound `DispatchQueue` (`notify.rt:251-255`):** enforce `MAX_DISPATCH_QUEUE` (e.g., 4,096, matching `MAX_ACTIVE_ALERTS`) in `DispatchQueue::new`, returning `NotifyError::Capacity` above it.
- **Close MIR proof & test gaps (`rattle/metrics_alert/README.md`, `src/{eval,notify,ha}.rt`, `tests/metrics_alert.{rs,mjs}`):**
  - Back `README.md:29`'s currently unproven claim with real MIR `ensures` contracts: `OnIncompleteData::Hold` never emits `AlertAction::Resolved` on non-exact `DataQuality`, `Evaluator::active_count() <= capacity`, `NotificationPayload.body.len() <= max_bytes` (and `<= MAX_DISCORD_BYTES` for Discord), and `DedupKey::token` length `== 37 + rule_id.len()`.
  - Add regression tests in `tests/metrics_alert.rs` and `tests/metrics_alert.mjs` for: late-joining group member at `t > 0` (with and without `repeat_ms`), duplicate fingerprints `[high, end_of_series]` and `[high, healthy]` in one `tick`, `replay_firing` at `now_ms == last_primary_heartbeat` and mixed pre/post-heartbeat groups, `resolve_on_healthy == false` + `Held` → `healthy`, `Held -> Firing` transition event, stale heartbeat on promoted standby, `EmailSmtp` bare `\r` / long UTF-8 Subject / >998-byte headers, and `DispatchQueue` capacity cap + `Exhausted` at 31 retries.
  - Regenerate and upload MIR for `metrics_alert`; pass `nix develop --command just ci`.

## Related

- [Mount PromQL HTTP endpoints, alert loop, webhook delivery, and alert-test CLI](/quest/m4/promql-compat-and-alerts.md) - mounts `metrics_alert` in `moq-metrics`
- [Deterministic crash, clock-jump, and HA simulation harness (tests/sim)](/quest/m2/deterministic-crash-and-ha-simulator.md) - simulates active/standby alert failover invariants

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux
