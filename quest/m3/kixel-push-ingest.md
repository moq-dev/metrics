# [M] kixel-net PUBLISH ingest listener and emitter in native Rattle

## Goal

Implement the `kixel-net` `Service::MoqPush` (`PUBLISH` / `0x32` + `Publish Group` / `0x30`) collector listener and emitter client in native Rattle, supporting both direct point-to-point QUIC links (so infrastructure alerting never depends on a relay mesh) and multi-hop relayed fan-in, stamping verified `Metadata` (`scope`, `node`, `region`, `pop`) onto ingested batches, and using `PUBLISH_UPDATE` (`Max Delay`, `Subscriber Priority`) for native backpressure and freshness shedding.

Non-goals: implementing `kixel-00-wip` wire/session primitives themselves (tracked upstream in `kixel-ai/rattle2#594` and `moq-dev/moq#14674`).

## Plan

- **Collector listener (`rattle/metrics_push/src/listen.rt`):**
  - Claim configurable `Listen` path prefixes (e.g. `metrics/ingest` or per-tenant `<scope>/.metrics/ingest`) on the `Service::MoqPush` service.
  - Validate every incoming `PUBLISH` offer against verified `Metadata` (never trusting self-asserted `Publisher Identity` alone for host/scope labels); refuse unauthorized or malformed offers with `PUBLISH_REFUSE` (`UNAUTHORIZED` / `INVALID_METADATA` / `NO_CAPACITY`).
  - Negotiate `PUBLISH_OK` and dynamically send `PUBLISH_UPDATE` under collector load: keep durable rollups and critical events high priority with generous `Max Delay`, while tightening `Max Delay` on high-frequency 1s live tracks so congested emitters drop stale groups cleanly (`OLD` / `TOO_FAR_BEHIND`) rather than building head-of-line queues.
  - Decode each `Publish Group` via `metrics_wire` and feed `metrics_store` (WAL + `metrics_ring` + `metrics_live`).
- **Emitter client (`rattle/metrics_push/src/emit.rt`):**
  - Sans-IO emitter state machine supporting both direct-to-collector mode (explicit endpoint + mTLS cert) and relayed mode (push toward a relay claiming the collector prefix), with bounded local ring buffering, clean retry/reconnect preserving cumulative `start_time`, and graceful track-end FIN confirmation.
- **Proofs & verification:**
  - Prove `#![never_panics]` and bounded per-publisher memory/push-count ceilings on the sans-IO listener and emitter state machines.
  - Interop-test end-to-end against both native Rattle `native_moq` and `moq-dev/moq`'s `moq-relay` (direct P2P and 2-hop relayed push), verifying spoofed metadata rejection, `PUBLISH_UPDATE` load shedding, and clean reconnect without counter regressions.

## Waiting

- moq-dev/moq: `kixel-push-metadata.md`, `kixel-push-track-end.md`, and `kixel-00-wip` `Service::MoqPush` wire stability ([moq-dev/moq#14674](https://github.com/moq-dev/moq/issues/14674))
- kixel-ai/rattle2: `kixel-00-wip` `Service::MoqPush` (`PUBLISH` + relay `Metadata`) in Rattle `moq_wire` / `moq_session` / `native_moq` ([kixel-ai/rattle2#594](https://github.com/kixel-ai/rattle2/issues/594))

## Required

- [Cold object-store tier, WAL recovery, and 3-tier range stitching (metrics_store)](/quest/m2/object-store-cold-tier.md) - ingest destination

## Related

- [Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API](/quest/m3/native-server-and-http.md) - hosts the `PUBLISH` listener
- [Prometheus Remote Write 2.0, OTLP/HTTP, and local scrape ingest adapters](/quest/m3/ingest-adapters.md) - local scraper uses this emitter to push metrics

## Hosts

- linux - Rattle proving and native `kixel-net` interop run on Linux
