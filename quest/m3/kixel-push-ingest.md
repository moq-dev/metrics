# [M] kixel-net PUBLISH ingest listener and emitter in native Rattle

## Goal

Implement the `kixel-net` `Service::MoqPush` (`PUBLISH` / `0x32` + `Publish Group` / `0x30`) collector listener and emitter client in native Rattle, supporting both direct point-to-point QUIC links (so infrastructure alerting never depends on a relay mesh) and multi-hop relayed fan-in, stamping verified `Metadata` (`scope`, `node`, `region`, `pop`) onto ingested batches, and using `PUBLISH_UPDATE` (`Max Delay`, `Subscriber Priority`) for native backpressure and freshness shedding.

Non-goals: implementing `kixel-00-wip` wire/session primitives themselves (tracked upstream in `moq-dev/moq#14679`).

## Plan

Decided 2026-12-28 (afk, /quest-afk):
- ✅ **Per-destination emitter state machine owning `RunId`/`batch_id` + explicit `IngestOutcome` mapping on the listener:** Making the emitter own a CSPRNG non-zero `RunId` and monotonic `batch_id` behind a per-destination `Ready -> InFlight(BatchId) -> Ambiguous(BatchId)` state machine makes overlapping `current - last_acked` Delta diffs and zero/reused `run_id` bugs unrepresentable, while mapping `HotRing::ingest`'s `IngestOutcome::Backpressure` vs `Committed` guarantees transient collector memory pressure sheds instead of silently dropping Delta batches (alternatives: pass raw `run_id`/`batch_id` from callers; ACK on flat `BatchStatus::Applied` regardless of `bytes_dropped`).

- **Collector listener (`rattle/metrics_push/src/listen.rt`):**
  - Claim configurable `Listen` path prefixes (e.g. `metrics/ingest/<collector-id>` or per-tenant `<scope>/.metrics/ingest`) on the `Service::MoqPush` service.
  - **Strict link-role identity & revocation enforcement (constructing typed `metrics_ring::Source`):**
    - *Trusted relay links* (explicitly configured relay mTLS identities): accept relay-stamped `kixel-net` `Metadata` (`scope`, `node`, `region`, `pop`, `principal_role`) and map the stamped `principal_role` into `Source.role` — defaulting to `PrincipalRole::Tenant` when absent, never accepting `PrincipalRole::System` over the network, and assigning `PrincipalRole::Relay` **only** when the relay explicitly stamps its own relay-originated telemetry (so a tenant pushing through a relay receives `PrincipalRole::Tenant` and cannot forge `moq.*`).
    - *Direct point-to-point links* (hosts/agents connecting straight to the collector without a relay): **refuse** any peer-supplied `Metadata` with `PUBLISH_REFUSE(UNAUTHORIZED)` (matching `draft-lcurley-kixel.md`), and derive `Source`'s `Grant`, `PrincipalRole`, and verified metadata (`node`, `region`, `pop`) solely from the peer's authenticated mTLS certificate / connection grant in collector config.
    - *Reserved metric namespaces:* enforced authoritatively inside `HotRing::ingest` via `source.role.allows_write(&scope, name)` (`moq.*` reserved for `Relay`/`System`, leading-`.self` scopes reserved for `System`); `IngestOutcome::Unauthorized` refuses the stream/group with `UNAUTHORIZED` without mutating dedup state.
    - *Live grant revocation & expiry:* watch the configured revocation/grant source and immediately reset any open `PUBLISH` stream with `UNAUTHORIZED` when its certificate/grant is revoked, narrows past the pushed scope, or expires.
  - Negotiate `PUBLISH_OK` and dynamically send `PUBLISH_UPDATE` under collector load: keep durable rollups and critical events high priority with generous `Max Delay`, while tightening `Max Delay` on high-frequency 1s live tracks so congested emitters drop stale groups cleanly (`OLD` / `TOO_FAR_BEHIND`) rather than building head-of-line queues.
  - Decode each `Publish Group` via `metrics_wire` v4 and submit through `metrics_store`'s ingest coordinator (which in `DurabilityMode::DurableFrameLog` runs all pre-checks — `Unauthorized`, `Duplicate`, `Stale`, `ClockJump`, and `Backpressure` capacity — strictly **before** appending to disk, then appends + `fsync`s the `(Source, wire_v4_frame)` envelope before committing dedup in `HotRing::ingest`): acknowledge **only** on `IngestOutcome::Committed` or `IngestOutcome::Duplicate` (both guaranteed already `fsync`ed in `DurableFrameLog` mode); on pre-append `IngestOutcome::Backpressure` or `IngestOutcome::ClockJump` (zero bytes logged), do **not** ACK (shed/reset cleanly so the emitter merges forward without burning `batch_id`); if `fsync` stalls or fails **after** an envelope has been appended without durable truncation/tombstone, drop the connection without sending a definite shed/reset so the emitter enters `Ambiguous(BatchId)` and retries the exact same `(emitter_id, run_id, batch_id)`; on `IngestOutcome::Stale`, reply with an explicit permanent stale refusal/group reset so an emitter in `Ambiguous` exits cleanly instead of resending forever; on `IngestOutcome::Unauthorized`, refuse with `UNAUTHORIZED`.
- **Server binary mounting (`rattle/metrics_server/`):**
  - Mount the `Service::MoqPush` `PUBLISH` listener directly onto `moq-metrics`'s transport-agnostic `Engine` and event loop (wiring config, mTLS/grant revocation watcher, and backpressure controls).
- **Emitter client (`rattle/metrics_push/src/emit.rt`):**
  - Sans-IO emitter state machine owning a fresh CSPRNG non-zero `metrics_wire::RunId` (never caller-defaulted or reused across restarts) and strictly monotonic `batch_id`, supporting both direct-to-collector mode (one or more explicit endpoints + mTLS cert, dual-pushing to every configured HA collector so both nodes receive the full stream despite `Service::MoqPush`'s single-listener routing) and relayed mode (push toward distinct HA listener prefixes such as `metrics/ingest/a` and `metrics/ingest/b`), with bounded local buffering, clean retry/reconnect preserving cumulative `start_ms`, and graceful track-end FIN confirmation.
  - **Zero-loss, zero-double-count Delta counters (enforced by per-destination state machine):** for Delta counter emitters backed by local cumulative counters, maintain `last_acked` and an explicit per-destination state (`Ready`, `InFlight(BatchId)`, `Ambiguous(BatchId)`) independently **per destination collector** so the API makes computing a new `current - last_acked` batch **unrepresentable** while an earlier batch for that destination is unresolved. Only transition back to `Ready` on explicit ACK (advancing `last_acked`) or explicit Publish Group reset/shed (`OLD` / `TOO_FAR_BEHIND`, leaving `last_acked` unchanged so the next batch folds the missed increment forward automatically). On ambiguous disconnect, transition to `Ambiguous(BatchId)` and resend the exact same samples under the same `(emitter_id, run_id, batch_id)` until acknowledged or explicitly shed.
- **Proofs & verification:**
  - Prove `#![never_panics]` and bounded per-publisher memory/push-count ceilings on the sans-IO listener and emitter state machines.
  - Interop-test end-to-end against both native Rattle `native_moq` (hosted in the `moq-metrics` binary) and `moq-dev/moq`'s `moq-relay` (direct P2P and 2-hop relayed push), verifying: spoofed metadata rejection on direct links, reserved `moq.*` metric refusal from non-relay publishers, live revocation/expiry closing open `PUBLISH` sessions, `PUBLISH_UPDATE` load shedding with Delta forward-merge losing zero counts, slow collector ACKs exceeding the emit interval (zero double-counting while a batch is in flight), one HA collector shedding while its peer ACKs (independent per-destination `last_acked` baselines), ambiguous-disconnect retry `(emitter_id, run_id, batch_id)` deduplication before overflow folding, dual-push HA delivery, sustained `moq-metrics` `PUBLISH` ingest soak, and clean reconnect without counter regressions.

## Waiting

- moq-dev/moq: `kixel-00-wip` `Service::MoqPush` wire stability (tracked in [moq-dev/moq's `quest/0.23/kixel-net/lite-08-and-defaults.md`](https://github.com/moq-dev/moq/blob/main/quest/0.23/kixel-net/lite-08-and-defaults.md); `kixel-push-metadata` landed in [moq-dev/moq#14390](https://github.com/moq-dev/moq/pull/14390) and `kixel-push-track-end` in [moq-dev/moq#14482](https://github.com/moq-dev/moq/pull/14482))
- moq-dev/moq: native Rattle port of `kixel-00-wip` link control and `Service::MoqPush` (`PUBLISH` + relay `Metadata`) in `moq-dev/moq`'s `rattle/kixel_link_*` and `rattle/moq_push_*` crates ([moq-dev/moq#14679](https://github.com/moq-dev/moq/issues/14679), tracked in [moq-dev/moq's `quest/0.24/rattle-kixel-push/README.md`](https://github.com/moq-dev/moq/blob/main/quest/0.24/rattle-kixel-push/README.md))

## Required

- [Fix metrics_server NTP clock-jump wedge, Landlock <6.12 fallback, lock/buffer bounds, and sleep tests](/quest/m3/server-hardening-and-landlock-compat.md) - settles `moq-metrics` concurrency, lock leveling, and clock handling before mounting the `Service::MoqPush` listener

## Related

- [Companion Prometheus scraper and shipper (moq-metrics-agent)](/quest/m4/metrics-agent-scraper.md) - uses this emitter to push scraped metrics
- [Wire @moq/metrics browser and JS push transport over @moq/net Service::MoqPush](/quest/m4/wasm-sdk-browser-push.md) - consumes this collector listener from browser/JS clients

## Hosts

- linux - Rattle proving and native `kixel-net` interop run on Linux
