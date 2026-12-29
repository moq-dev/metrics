# [M] kixel-net PUBLISH ingest listener and emitter in native Rattle

## Goal

Implement the `kixel-net` `Service::MoqPush` (`PUBLISH` / `0x32` + `Publish Group` / `0x30`) collector listener and emitter client in native Rattle, supporting both direct point-to-point QUIC links (so infrastructure alerting never depends on a relay mesh) and multi-hop relayed fan-in, stamping verified `Metadata` (`scope`, `node`, `region`, `pop`) onto ingested batches, and using `PUBLISH_UPDATE` (`Max Delay`, `Subscriber Priority`) for native backpressure and freshness shedding.

Non-goals: implementing `kixel-00-wip` wire/session primitives themselves (tracked upstream in `moq-dev/moq#14679`).

## Plan

- **Collector listener (`rattle/metrics_push/src/listen.rt`):**
  - Claim configurable `Listen` path prefixes (e.g. `metrics/ingest/<collector-id>` or per-tenant `<scope>/.metrics/ingest`) on the `Service::MoqPush` service.
  - **Strict link-role identity & revocation enforcement:**
    - *Trusted relay links* (explicitly configured relay mTLS identities): accept relay-stamped `kixel-net` `Metadata` (`scope`, `node`, `region`, `pop`, `principal_role`).
    - *Direct point-to-point links* (hosts/agents connecting straight to the collector without a relay): **refuse** any peer-supplied `Metadata` with `PUBLISH_REFUSE(UNAUTHORIZED)` (matching `draft-lcurley-kixel.md`), and derive verified `scope`, `node`, `region`, `pop`, and `principal_role` solely from the peer's authenticated mTLS certificate / connection grant in collector config.
    - *Reserved metric namespaces:* enforce principal-level metric prefix reservations (e.g. reserving `moq.*` for relay principals so tenant publishers pushing under their own scope cannot forge relay traffic or session metrics; refuse reserved names from non-privileged principals with `UNAUTHORIZED`).
    - *Live grant revocation & expiry:* watch the configured revocation/grant source and immediately reset any open `PUBLISH` stream with `UNAUTHORIZED` when its certificate/grant is revoked, narrows past the pushed scope, or expires.
  - Negotiate `PUBLISH_OK` and dynamically send `PUBLISH_UPDATE` under collector load: keep durable rollups and critical events high priority with generous `Max Delay`, while tightening `Max Delay` on high-frequency 1s live tracks so congested emitters drop stale groups cleanly (`OLD` / `TOO_FAR_BEHIND`) rather than building head-of-line queues.
  - Decode each `Publish Group` via `metrics_wire` v3, deduplicating retried Delta batches by `(emitter_id, batch_id)` before applying or overflow-folding into `metrics_store` (Tier 2 micro-blocks / durable frame log + `metrics_ring` + `metrics_live`, acknowledging only after durable persistence in zero-loss ACK mode or documenting the bounded flush window in micro-block-only HA mode).
- **Server binary mounting (`rattle/metrics_server/`):**
  - Mount the `Service::MoqPush` `PUBLISH` listener directly onto `moq-metrics`'s transport-agnostic `Engine` and event loop (wiring config, mTLS/grant revocation watcher, and backpressure controls).
- **Emitter client (`rattle/metrics_push/src/emit.rt`):**
  - Sans-IO emitter state machine supporting both direct-to-collector mode (one or more explicit endpoints + mTLS cert, dual-pushing to every configured HA collector so both nodes receive the full stream despite `Service::MoqPush`'s single-listener routing) and relayed mode (push toward distinct HA listener prefixes such as `metrics/ingest/a` and `metrics/ingest/b`), with bounded local buffering, clean retry/reconnect preserving cumulative `start_ms`, and graceful track-end FIN confirmation.
  - **Zero-loss, zero-double-count Delta counters (per destination collector):** for Delta counter emitters backed by local cumulative counters, maintain `last_acked` and at most **one unresolved Delta batch** independently **per destination collector** (so dual-push HA collectors A and B never interfere when one ACKs and the other sheds). Only compute the next interval's `current - last_acked` batch once the prior batch for that destination is either **acknowledged** (advancing `last_acked`) or **explicitly known undelivered** via a Publish Group reset/shed (`OLD` / `TOO_FAR_BEHIND`, leaving `last_acked` unchanged so the next batch folds the missed increment forward automatically). If a disconnect leaves an in-flight batch's delivery ambiguous, keep it unresolved and resend the exact same samples under the same `(emitter_id, batch_id)` until acknowledged or replaced after explicit negative status, with the collector deduplicating `(emitter_id, batch_id)` before applying or overflow-folding.
- **Proofs & verification:**
  - Prove `#![never_panics]` and bounded per-publisher memory/push-count ceilings on the sans-IO listener and emitter state machines.
  - Interop-test end-to-end against both native Rattle `native_moq` (hosted in the `moq-metrics` binary) and `moq-dev/moq`'s `moq-relay` (direct P2P and 2-hop relayed push), verifying: spoofed metadata rejection on direct links, reserved `moq.*` metric refusal from non-relay publishers, live revocation/expiry closing open `PUBLISH` sessions, `PUBLISH_UPDATE` load shedding with Delta forward-merge losing zero counts, slow collector ACKs exceeding the emit interval (zero double-counting while a batch is in flight), one HA collector shedding while its peer ACKs (independent per-destination `last_acked` baselines), ambiguous-disconnect retry `(emitter_id, batch_id)` deduplication before overflow folding, dual-push HA delivery, sustained `moq-metrics` `PUBLISH` ingest soak, and clean reconnect without counter regressions.

## Waiting

- moq-dev/moq: `kixel-00-wip` `Service::MoqPush` wire stability (tracked in [moq-dev/moq's `quest/0.23/kixel-net/lite-08-and-defaults.md`](https://github.com/moq-dev/moq/blob/main/quest/0.23/kixel-net/lite-08-and-defaults.md); `kixel-push-metadata` landed in [moq-dev/moq#14390](https://github.com/moq-dev/moq/pull/14390) and `kixel-push-track-end` in [moq-dev/moq#14482](https://github.com/moq-dev/moq/pull/14482))
- moq-dev/moq: native Rattle port of `kixel-00-wip` link control and `Service::MoqPush` (`PUBLISH` + relay `Metadata`) in `moq-dev/moq`'s `rattle/kixel_link_*` and `rattle/moq_push_*` crates ([moq-dev/moq#14679](https://github.com/moq-dev/moq/issues/14679), tracked in [moq-dev/moq's `quest/0.24/rattle-kixel-push/README.md`](https://github.com/moq-dev/moq/blob/main/quest/0.24/rattle-kixel-push/README.md))

## Required

- [Tier 2 micro-block durability and Tier 3 cold object-store (metrics_store)](/quest/m2/object-store-cold-tier.md) - durable ingest destination
- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - hosts the `PUBLISH` listener on its transport-agnostic `Engine`

## Related

- [Companion Prometheus scraper and shipper (moq-metrics-agent)](/quest/m3/metrics-agent-scraper.md) - uses this emitter to push scraped metrics

## Hosts

- linux - Rattle proving and native `kixel-net` interop run on Linux
