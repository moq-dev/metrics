# metrics_alert

`metrics_alert` is a pure, bounded alert evaluator and notification state machine. It has no clock, network, storage, TLS, or transport dependency. A host supplies evaluated values, simulated timestamps, HA heartbeats, and notification results.

## API

- `AlertRule` names an opaque query reference, comparator, finite threshold, `for` duration, resolve-on-healthy policy, maintenance hold hook, grouping key, repeat interval, and explicit `OnIncompleteData` policy.
- `Evaluator::tick` consumes scoped `DataQuality`. `TYPE_MISMATCH_SKIPPED` and every other non-exact quality enter `Hold`, `Alert`, or `EvaluateAnyway` according to the rule. Missing values are incomplete, and an explicit end-of-series marker releases a tracked fingerprint.
- `Evaluator::tick_owned` suppresses notification delivery while a standby evaluates, and `replay_firing` releases only incidents that began after the last primary heartbeat. Grouped rules retain per-fingerprint state, announce new group members, and send a group resolve only after the last firing member clears. A full active table increments `shed_count` while continuing tracked transitions.
- `AlertHaMode` requires an explicit `Standalone`, `Primary { peer }`, or `Standby { primary }` value. Standbys promote only after the primary heartbeat timeout and yield immediately when the primary returns. `DedupKey` keeps `(rule_id, fingerprint, starts_at)` together for receivers that support incident deduplication. Grouped provider keys use `AlertEvent::incident_fingerprint()` and `AlertEvent::incident_starts_at()` for both pages and resolves. Provider builders require that key for PagerDuty and incident.io.
- `DeadMan` emits at a deterministic interval. `NotificationPayload` bounds escaped Discord, RFC 5322 email/SMTP, PagerDuty Events API, incident.io alert-event, and JSON webhook payloads. `build_payload_state` accepts sender and date headers and carries trigger or resolve state where a provider supports it. `build_payload_with_key` serializes the full deterministic `DedupKey` for provider incident identity. `DispatchQueue` uses a private bounded sorted `Vec<(u64, RetryEntry)>` table, rejects duplicate IDs, and applies an explicit exponential retry cap. `Evaluator` uses the same ordered table for active alerts. Insertions reserve before mutation, then use `push_within_capacity` and `rotate_right`, so failed growth leaves state unchanged.

Every table has a caller-selected ceiling. Ordered lookup and removal are `no_more` paths, while insertion and owned drops are covered by `fallible_allocations`. A full evaluator table increments its bounded `shed_count` and continues tracked transitions, while a failed fallible allocation returns `Allocation`. The evaluator's active-alert table is keyed by fingerprint with the same bounded sorted vector insertion path. Notification queue growth returns `Capacity` at its ceiling and follows the same fallible allocation path.

## Proven and tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| The Rattle MIR is memory-safe, `#![never_panics]`, and `#![total]`. Bounds, checked arithmetic, and every state transition are covered. | **Proven** by `snek prove` for the `.rt` sources and the committed MIR hashes. |
| Active-alert and pending-dispatch tables refuse growth at their configured ceilings. Ordered lookups and deterministic ascending iteration use `no_more`, and insertion uses fallible vector growth with unchanged-on-failure contracts. Payload assembly uses fallible string growth. | **Proven** under `specs/Allows.antt` with fail-closed `no_more` defaults and explicit `fallible_allocations` entries. |
| A non-exact `DataQuality`, including `TYPE_MISMATCH_SKIPPED`, cannot silently resolve an incident under `Hold`. | **Proven** by the transition code and **tested** by the Rust and wasm32 replay contracts. |
| The generated Rust and wasm32 bindings are translations of the same MIR. | **Tested** by the native and Node.js contract suites. |
| `for` windows, flapping, resolve-on-healthy, maintenance holds, incomplete-data policies, grouping metadata, repeat intervals, HA promotion and yielding, dead-man timing, bounded payloads, and retry caps behave as intended. | **Tested** with deterministic simulated-clock replay cases in `tests/metrics_alert.rs` and `tests/metrics_alert.mjs`. |
<!-- /proven -->

Rattle proves the MIR. Rust/WASM code generation, JavaScript handle ownership, allocator behavior, and external delivery durability are tested at their respective seams.
