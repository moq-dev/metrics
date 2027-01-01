# [M] Strip email wire framing from metrics_alert, fix HA double-page, and fix OTLP/PRW2/PromQL regressions

## Goal

Clean up the concrete bugs, regressions, and core bloat introduced across `rattle/metrics_alert`, `rattle/metrics_otlp`, `rattle/metrics_prom`, and `rattle/metrics_promql` in `#92`/`#93`/`#99`/`#100`/`#102`: strip half-compliant RFC 5322/2047 email framing from `metrics_alert/src/notify.rt`, refactor `Evaluator`'s 6 flat `group_*` fields into `Option<GroupIncident>`, fix the HA failover double-page bug, and fix the verified OTLP/JSON per-number allocation regression, OTLP drop misattribution, PRW2 duplicate label sorting and uncapped allocations, and PromQL 16x classic-histogram sort-work overcharge.

Non-goals: mounting PromQL HTTP routes ([Mount PromQL HTTP read and metadata endpoints on moq-metrics](/quest/m4/server-promql-http.md)) or SMTP/webhook alert delivery ([Mount live alert loop, HA webhook/SMTP delivery, and alert-test CLI on moq-metrics](/quest/m4/server-alerting-and-cli.md)), or reverting classic histogram support (`#92`/`#93`).

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Strip RFC 5322/2047 email wire formatting out of `metrics_alert/src/notify.rt`:** `metrics_alert` has zero production callers yet, and `notify.rt:81-156,213-229` carries ~150 LOC of half-compliant MIME/Base64 formatting (copy-pasted twice) while leaking email-only `sender`/`date` params onto Discord/PagerDuty/Webhook APIs. Keep structured alert payloads/routes in `metrics_alert` and implement MIME/SMTP framing at the server transport edge in `m4/server-alerting-and-cli.md` (rejected: maintaining half-compliant RFC 5322/2047 email inside the sans-IO alert core).

- **`metrics_alert` cleanup & HA single-delivery fix (`rattle/metrics_alert/`):**
  - **Strip email wire framing (`src/notify.rt:81-229`):** remove CRLF/998-byte/RFC 2047 Base64 email formatting and remove unused `sender`/`date` parameters from `build_payload_state` / `build_payload_with_key` (returning structured route/incident fields for email transport instead).
  - **Collapse flat group state (`src/eval.rt:138-145,435-442,484-490`):** replace `group_last_notification`, `group_fingerprint`, `group_starts_at`, `group_announced`, `group_repeat_attempt_at`, and `group_repeat_pending` with a single `Option<GroupIncident>` struct so invalid combinations are unrepresentable.
  - **Fix HA failover double-page bug (`src/eval.rt:220-275`):** in `replay_firing`, if *any* active firing member has `fired_at <= last_primary_heartbeat`, treat the group as already announced (`group_announced = true`) so failover never emits a duplicate `Started` page when a second member joins after the primary's last heartbeat.
  - **Harden `HaState` & fix README contradictions (`src/ha.rt:145-156`, `README.md:10,27`):** reject/bound future-skewed `receive_primary_heartbeat(at_ms)` timestamps (and remove the dead `else` branch at `ha.rt:150`); align `README.md:10` with single-page-per-group late-joiner suppression and tighten `README.md:27` so `tick_one` doesn't claim to MIR-prove absence of silent `Ok(None)` removal.
- **`metrics_otlp` regression & budget fixes (`rattle/metrics_otlp/`):**
  - **Eliminate per-number heap allocation (`src/json.rt:455-461`):** factor `numeric` to take `&mut Vec<u8>` / `&[u8]` and reuse `self.scratch` instead of allocating a fresh `Vec::new()` for every string-encoded JSON number.
  - **Fix drop attribution & budget burn (`src/export.rt:829-849`, `src/report.rt:78`):** charge `Spent::with_expanded(1)` only *after* `shape` is validated/accepted, and stop attributing non-histogram `Reason::Budget` drops to `drops.histogram`.
  - Clean up unused `CoreError` import (`src/principal.rt:3`), redundant `|| is_explicit` (`src/export.rt:813`), and tighten `README.md:69` `<!-- proven -->` wording.
- **`metrics_prom` allocation & cap fixes (`rattle/metrics_prom/`):**
  - **Eliminate duplicate label construction/sorting (`src/prw2.rt:171,205`):** validate series metadata without building and discarding `Labels` on every series, and reuse validated labels across samples of the same series instead of re-sorting `self.keys` on every sample.
  - **Bound `side.spans` and `symbols` (`src/prw2.rt:122,296-306`):** cap `side.spans.len()` (e.g., `MAX_NATIVE_DELTAS`) and `symbols.len()` against request/batch limits before allocating; guard new-batch `BATCH_BYTES` and `fresh_strings` caps in `src/collect.rt:213`; remove unused `get_varint` import (`src/prw2.rt:3`).
- **`metrics_promql` work-budget & edge fixes (`rattle/metrics_promql/`):**
  - **Fix 16x `classic_quantile` sort-work overcharge (`src/vector.rt:305`):** charge `length.saturating_mul(usize::BITS.saturating_sub(length.leading_zeros()).max(1) as usize)` (matching `index.rt:66`) instead of `length * usize::BITS`.
  - Accept standard Prometheus `+INF`/`inf` spellings in `classic_bound` (`src/vector.rt:232`) and set `OVERFLOW_EXCLUDED` when `q > 0` underflows `rank` to `0.0` on an empty first bucket (`src/vector.rt:389-394`).
- **Verification:**
  - Add targeted regression tests in `tests/metrics_alert.rs`, `tests/metrics_otlp.rs`, `tests/metrics_prom.rs`, `tests/metrics_promql.rs`, and wasm32 parity suites covering every bug above (including HA failover with pre+post-heartbeat group members, OTLP/JSON zero-alloc scratch reuse, PRW2 hostile zero-length span/symbol amplification, and multi-route 241-step classic histogram range panels under `MAX_WORK`).
  - Regenerate and publish MIR across `metrics_alert`, `metrics_otlp`, `metrics_prom`, and `metrics_promql`; pass `nix develop --command just ci`.

## Related

- [Mount PromQL HTTP read and metadata endpoints on moq-metrics](/quest/m4/server-promql-http.md) - mounts cleaned-up `metrics_promql` on `moq-metrics`
- [Mount live alert loop, HA webhook/SMTP delivery, and alert-test CLI on moq-metrics](/quest/m4/server-alerting-and-cli.md) - inherits SMTP/RFC 5322 email framing at the transport edge and mounts cleaned-up `metrics_alert`

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux
