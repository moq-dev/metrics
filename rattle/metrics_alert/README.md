# metrics_alert

`metrics_alert` is a pure, bounded alert evaluator and notification state machine. It has no clock, network, storage, TLS, or transport dependency. A host supplies evaluated values, simulated timestamps, HA heartbeats, and notification results.

## API

- `AlertRule` names an opaque query reference, comparator, finite threshold, `for` duration, resolve-on-healthy policy, maintenance hold hook, grouping key, repeat interval, and explicit `OnIncompleteData` policy.
- `Evaluator::tick` consumes scoped `DataQuality`. `TYPE_MISMATCH_SKIPPED` and every other non-exact quality enter `Hold`, `Alert`, or `EvaluateAnyway` according to the rule. Missing values are incomplete, and an exact end-of-series marker releases a tracked fingerprint. Under `Hold`, a non-exact end marker remains held until an exact marker arrives.
- `Evaluator::tick_owned` suppresses notification delivery while a standby evaluates, and `replay_firing` releases only incidents that began after the last primary heartbeat. Grouped rules retain per-fingerprint state, announce new group members, and send a group resolve only after the last firing member clears. A full active table increments `shed_count` while continuing tracked transitions.
- `AlertHaMode` requires an explicit `Standalone`, `Primary { peer }`, or `Standby { primary }` value. Standbys promote only after the primary heartbeat timeout and yield immediately when the primary returns. `DedupKey` keeps `(rule_id, fingerprint, starts_at)` together for receivers that support incident deduplication. `DedupKey::token()` is the exported canonical formatter, and `DedupKey::hash()` is no longer part of the API. It emits `v1:<16hex-fingerprint>:<16hex-starts_at>:<rule_id>` with lowercase, zero-padded, big-endian fields. Grouped provider keys use `AlertEvent::incident_fingerprint()` and `AlertEvent::incident_starts_at()` for both pages and resolves. Provider builders require that key for PagerDuty and incident.io.
- `DeadMan` emits at a deterministic interval. `NotificationPayload` bounds escaped Discord, RFC 5322 email/SMTP, PagerDuty Events API, incident.io alert-event, and JSON webhook payloads. `build_payload_state` accepts sender and date headers and carries trigger or resolve state where a provider supports it. `build_payload_with_key` serializes the full deterministic `DedupKey` for provider incident identity. `DispatchQueue` uses a private bounded sorted `Vec<(u64, RetryEntry)>` table, rejects duplicate IDs, and applies an explicit exponential retry cap. `Evaluator` uses the same ordered table for active alerts. Insertions reserve before mutation, then use `push_within_capacity` and `rotate_right`, so failed growth leaves state unchanged.

Every table has a caller-selected ceiling. Ordered lookup and removal are `no_more` paths, while insertion and owned drops are covered by `fallible_allocations`. A full evaluator table increments its bounded `shed_count` and continues tracked transitions, while a failed fallible allocation returns `Allocation`. The evaluator's active-alert table is keyed by fingerprint with the same bounded sorted vector insertion path. Notification queue growth returns `Capacity` at its ceiling and follows the same fallible allocation path.

## Provider deduplication contract

PagerDuty and incident.io receive a UTF-8 provider key no longer than 255 bytes. The fixed `v1:` prefix and two 16-byte hexadecimal fields consume 37 bytes, so keyed providers accept rule IDs through 218 UTF-8 bytes. `AlertRule` and `DedupKey` retain their 256-byte limits, and Discord, email, and JSON webhook payloads do not apply the provider-key cap. Oversized keyed-provider payloads return `NotifyError::Limit` before token or payload allocation.

Host integrations must reject a rule ID longer than 218 bytes while loading configuration when that rule routes to PagerDuty or incident.io. They must persist the emitted provider key with each active incident before introducing any provider-key format after `v1:`. This crate performs the bounded validation and formatting, while configuration loading and incident persistence remain host responsibilities.

## Proven and tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| The Rattle MIR is memory-safe, `#![never_panics]`, and `#![total]`. Bounds, checked arithmetic, and every state transition are covered. | **Proven** by `snek prove` for the `.rt` sources and the committed MIR hashes. |
| Active-alert and pending-dispatch tables refuse growth at their configured ceilings. Ordered lookups and deterministic ascending iteration use `no_more`, and insertion uses fallible vector growth with unchanged-on-failure contracts. Payload assembly uses fallible string growth. | **Proven** under `specs/Allows.antt` with fail-closed `no_more` defaults and explicit `fallible_allocations` entries. `Evaluator::active_count() ≤ capacity` follows from `Table::insert_reserved`'s MIR postcondition, and `NotificationPayload` construction never appends beyond its caller-selected `max_bytes` or the Discord ceiling. |
| `DedupKey::token()` uses a fixed 37-byte prefix, lowercase big-endian hexadecimal fields, and appends the complete rule ID. | **Proven** by the MIR postcondition `length token == 37 + rule_id.len()`, with formatter contents tested at zero and maximum `u64` values, identity changes, UTF-8, escaping, and the 255-byte provider boundary in the Rust and wasm32 suites. |
| PagerDuty and incident.io reject provider keys over 255 UTF-8 bytes before token allocation. | **Tested** for 218-byte success and 219-byte failure on both provider paths. |
| A non-exact `DataQuality`, including `TYPE_MISMATCH_SKIPPED`, cannot silently resolve an incident under `Hold`. | **Proven** by the `tick_one` postcondition and hold dispatch, including non-exact end-of-series samples, and **tested** by the Rust and wasm32 replay contracts. |
| The generated Rust and wasm32 bindings are translations of the same MIR. | **Tested** by the native and Node.js contract suites. |
| `for` windows, flapping, resolve-on-healthy, maintenance holds, incomplete-data policies, grouping metadata, repeat intervals, HA promotion and yielding, dead-man timing, bounded payloads, and retry caps behave as intended. | **Tested** with deterministic simulated-clock replay cases in `tests/metrics_alert.rs` and `tests/metrics_alert.mjs`. |
| Without memory, rules, ticks, replays, payloads and `enqueue` give `Allocation`, change nothing and leak nothing. | **Tested** by refusing each allocation in turn in [Rust](../../tests/metrics_alert.rs). |
| Any sequence of calls and any payload text comes to the same in Rust and wasm32. | **Tested** by mutated call scripts and texts in [Rust](../../tests/metrics_alert.rs), whose answers [Node.js](../../tests/metrics_alert.mjs) repeats. |
<!-- /proven -->

Rattle proves the MIR, memory safety, totality, bounds, and fail-closed allocation allowances. Rust/WASM code generation, JavaScript handle ownership, allocator behavior, JSON escaping, and external delivery durability are tested at their respective seams. The provider wire format and the removal of `DedupKey::hash()` are breaking public API changes.
