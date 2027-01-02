# [S] Wire @moq/metrics browser and JS push transport over @moq/net Service::MoqPush

## Goal

Complete the browser/JS telemetry write path in `@moq/metrics` (`js/metrics/`): implement a `PublishTransport` backed by `@moq/net`'s unacked `Service::MoqPush` (`PUBLISH` + `PUBLISH_UPDATE` backpressure) targeting `<scope>` Broadcast Paths with explicit canonical QoS tracks (`counters-shared` for multi-emitter browser cumulative counters/histograms converted via collector bounded-TTL baselines to `Delta`, `counters` for uniquely-labeled single-emitter streams, `events` in ascending order, and `gauges` in descending order with `Max Delay` shedding), per-stream monotonic `batch_id`s, and `Offer::with_listener` HA dual-push, paired with a bounded CSPRNG `RunId` / per-stream `batch_id` emitter state machine in `rattle/metrics_sdk`.

Non-goals: changing `metrics_sdk`'s validation and wire encoder, adding per-group application ACKs (`PUBLISH_ACK`) to `Service::MoqPush`, or implementing `@moq/net`'s wire protocol itself (tracked upstream in `moq-dev/moq#14679` and `moq-dev/moq/quest/0.23/kixel-net/js-kixel-push.md`).

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Track browser MoQ push explicitly in `m4`:** `m3/wasm-sdk-zero-divergence.md` declared browser push a non-goal while waiting on `moq-dev/moq#14679`, leaving `@moq/metrics`'s write transport untracked.

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` MoQ alignment):
- ✅ **Use unacked `Service::MoqPush` with explicit `counters`/`events`/`gauges` QoS tracks in `@moq/metrics`:** Drops the unbacked per-group `PUBLISH_ACK` / `Ready -> InFlight -> Ambiguous` Delta diffing state machine from browser push; cumulative counters/histograms self-heal dropped groups, gauges shed cleanly under `OLD`/`TOO_FAR_BEHIND`, and events drain ascending with per-stream `batch_id` isolation (rejected: requiring per-group `PUBLISH_ACK` over `Service::MoqPush` in browsers).

Decided 2027-01-02 (`Maintainer:`, `/quest-back`):
- ✅ **Route shared multi-tab browser counters/histograms onto `counters-shared` and preserve `run_id`, cumulative totals, and `start_ms` across reconnects (no emitter rebasing):** Sending cumulative snapshots on `counters-shared` lets multiple browser tabs share `(scope, name, labels)` without clobbering each other's `start_ms` in `HotRing`, while the collector retains bounded-TTL `(scope, run_id, kind, name, peer_labels)` baselines across stream closes and relay changes (with its own collector-start `shared_forgotten_ms` watermark seeding + `DataQuality::LATE_OR_LAGGED` on eviction/restart) so increments written into a black-holed connection before QUIC timeout still arrive on the new stream without double-counting (rejected: dropping `counters-shared` for raw `Delta` or per-tab labels on `counters`; emitter-side `last_snapshot_sent` rebasing).

- **Zero-divergence emitter state & `@moq/net` `PUBLISH` transport (`rattle/metrics_sdk/`, `js/metrics/src/`):**
  - Export a bounded 128-bit CSPRNG non-zero `RunId` and per-`(broadcast, track)` monotonic `batch_id` / cumulative `start_ms` tracker from `rattle/metrics_sdk` so reloads never reuse `run_id`, separate QoS tracks/scopes never collide inside `HotRing`'s 128-ID `BATCH_WINDOW`, and both `counters` and `counters-shared` preserve `run_id`, cumulative totals, and `start_ms` unchanged across reconnects (relying on the collector's bounded-TTL `(scope, run_id, kind, name, peer_labels)` baseline table on `counters-shared` rather than emitter-side rebasing).
  - Implement `MoqPushTransport` in `js/metrics/src/` targeting `@moq/net`'s `Service::MoqPush` session API:
    - Push to `Broadcast Path = <scope>` (enforcing per-tenant `Push` grants cleanly), routing onto canonical tracks (`counters-shared` by default for browser cumulative counters, histograms, and their `EndOfSeries`; opt-in `counters` when uniquely instance-labeled plus its `EndOfSeries`; `events` ascending with a bounded reconnect tail resend so events written into a dying connection recover and deduplicate cleanly across relay switches; `gauges` descending + `Max Delay` shedding for gauges and gauge `EndOfSeries`).
    - **Fail-closed on `windowMs` (`Delta`) counters/histograms:** Reject `windowMs` `Delta` counters and histograms on unacked `MoqPushTransport` with a clear error directing callers to cumulative instruments (or acked HTTP `POST /v1/ingest`) so callers never suffer silent undercounting on shed or dropped push groups, and update `js/metrics/README.md`'s publish example to emit cumulative counters.
    - Support `Offer::with_listener(identity)` HA dual-push (discovering active collector `Identity`s automatically once [moq-dev/moq#15272](https://github.com/moq-dev/moq/issues/15272) lands) and enable per-track `Compression::Deflate` once [moq-dev/moq#15271](https://github.com/moq-dev/moq/issues/15271) lands.
  - Enforce bounded local queue/batch memory limits and clean `AbortSignal` / graceful `PUBLISH_END` + FIN shutdown.
- **Verification:**
  - Interop-test `@moq/metrics` `Emitter` end to end in Node and headless Chromium against `moq-metrics` + `moq-relay` over `Service::MoqPush`: two browser tabs simultaneously pushing `counters-shared` cumulative counters/histograms with identical labels while dropping groups (verifying exact combined totals with zero `start_ms` clobbering, and verifying that closing one tab with `EndOfSeries` leaves the surviving tab's live `increase(5m)` intact while dropping any late frame arriving after `EndOfSeries` with zero double-counting), a **black-holed network drop while the tab keeps ticking into the dead QUIC connection** until timeout and **reconnecting through a second relay in a different PoP** covering `counters`, `counters-shared`, and `events` bounded-tail resend (verifying zero double-counting, zero duplicate or lost tail events, and zero spikes), explicit refusal of `windowMs` `Delta` counters/histograms on `MoqPushTransport`, an ordinary collector restart seeding `counters-shared` with explicit `DataQuality::LATE_OR_LAGGED` and zero spike, gauges, structured `Event`s surviving concurrent gauge bursts without `Stale` drops, `PUBLISH_UPDATE` gauge shedding, HA dual-push via `Offer::with_listener`, and reconnect without counter spikes.
  - Regenerate `rattle/metrics_sdk/mir/` and `js/metrics/generated/` if WASM exports change; pass `nix develop --command just ci`.

## Waiting

- moq-dev/moq: `@moq/net` browser/JS `Service::MoqPush` (`PUBLISH` + `PUBLISH_UPDATE`) client transport alongside [moq-dev/moq#14679](https://github.com/moq-dev/moq/issues/14679)

## Required

- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - provides the collector-side `Service::MoqPush` listener (`counters-shared`, `counters`, `events`, `gauges`) tested end to end
- [Align @moq/metrics query client with .metrics namespace, multi-frame Groups, and @moq/net 0.23](/quest/m3/sdk-moq-client-alignment.md) - settles the aligned `@moq/metrics` client and `@moq/net` 0.23 surface before browser push builds on it

## Related

- [moq-dev/moq#15271](https://github.com/moq-dev/moq/issues/15271) - per-track `Compression::Deflate` on `Service::MoqPush`
- [moq-dev/moq#15272](https://github.com/moq-dev/moq/issues/15272) - `Switch::listeners(prefix)` exposing active collector `Identity`s for HA dual-push

## Hosts

- linux - Rattle proving, WASM regeneration, and end-to-end `moq-metrics` interop tests run on Linux
