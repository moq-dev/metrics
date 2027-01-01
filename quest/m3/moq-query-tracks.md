# [S] Mount Service::Moq query tracks on moq-metrics and relay fan-out soak

## Goal

Mount `rattle/metrics_serve` onto `moq-metrics`'s transport-agnostic `Engine` and native event loop so any subscriber holding a MoQ `Subscribe` grant on `<scope>` can subscribe to `<scope>/.metrics/q/<canonical-b64url>` or `<scope>/.metrics/view/<name>` over `Service::Moq`, receiving faster-than-real-time historical backfill transitioning seamlessly onto Tier 1's 1-second live tail — cached and fanned out by `moq-relay` at O(1) server evaluation cost.

Non-goals: browser SDK bindings and the Rust client SDK (`/quest/m4/rust-client-sdk.md`), which consume these tracks downstream.


## Plan

- **Server binary mounting (`rattle/metrics_server/`):**
  - Wire `rattle/metrics_serve` into `moq-metrics`'s `Engine` and native `Service::Moq` event loop, passing each subscriber's authenticated MoQ `Subscribe` grant on `<scope>`, serving historical backfill and live `Timescale::MILLI` timed groups, and driving demand-driven `metrics_live` view creation and idle-grace teardown.
- **Verification:**
  - Run an end-to-end relay fan-out & soak test against the compiled `moq-metrics` binary through `moq-relay`: 100 concurrent subscribers watching the same canonical query trigger exactly 1 live view evaluation on the metrics server, sustaining 100k samples/sec ingest + concurrent live MoQ subscribers + background compaction without missed ticks or memory growth.

## Waiting

- moq-dev/moq: native Rattle port of `kixel-00-wip` link control and `Service::Moq` / `Service::MoqPush` transport in `moq-dev/moq` ([moq-dev/moq#14679](https://github.com/moq-dev/moq/issues/14679)) so `moq-metrics` has a MoQ event loop to mount `rattle/metrics_serve` onto

## Required

- [Fix metrics_server NTP clock-jump wedge, Landlock <6.12 fallback, lock/buffer bounds, and sleep tests](/quest/m3/server-hardening-and-landlock-compat.md) - settles `moq-metrics` non-blocking query execution, lock leveling, and aggregate response-buffer bounds before mounting `Service::Moq` query tracks

## Related

- [Rattle-first emitter and query client SDK (published to Rust via snek rs materialize)](/quest/m4/rust-client-sdk.md) - consumes these timed tracks in native Rattle and generated Rust crates

## Hosts

- linux - native Rattle server binary and relay soak run on Linux
- x86_64 - native executable backend targets x86-64 Linux
