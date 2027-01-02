# [S] Align @moq/metrics query client with .metrics namespace, multi-frame Groups, and @moq/net 0.23

## Goal

Fix the MoQ transport bugs and `0.22`→`0.23` API leaks uncovered in `js/metrics/` (`@moq/metrics`) and cut the browser/Node query client over to the `.metrics/<scope>` broadcast layout and multi-frame keyframe+delta Group model:

- Resolve queries onto Broadcast `.metrics/<scope>` (or bare `.metrics` / `.metrics/<subscope>` when a `mountRoot` is configured for a tenant read-only mount) + Track `q/<b64url>` / `view/<name>` / `catalog`, with `client.catalog(scope)` and `TRACKS` preset discovery.
- Fix the default live-join bug (`{ live: { min: null, max: null } }` joined at the oldest cached group instead of the live edge).
- Replace leaked `@moq/net 0.22` `ranges[]` / `MoqTrack.Subscription` options on `QueryOptions` with clean domain time-range options (`startMs`, `endMs`, `liveBackMs`, `maxDelayMs`, `priority`, `order`) translated internally to `@moq/net` (shielding callers across `@moq/net 0.23` single-range `Subscription`).
- Switch from per-query `origin.request()` to refcounted `origin.follow()` per broadcast path (surviving restarts, HA failover, and on-demand claims), and switch `ordered().readFrame()` to `ordered().nextItem()` so dropped/evicted `{ kind: "gap" }` items surface `DataQuality.LATE_OR_LAGGED` honestly instead of silently dropping ticks.

Non-goals: browser `Service::MoqPush` write transport (owned by `/quest/m4/wasm-sdk-browser-push.md`).

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` MoQ alignment):
- ✅ **Shield `@moq/metrics` callers from `@moq/net 0.22` vs `0.23` subscription shapes and use `origin.follow()` + `ordered().nextItem()`:** Exposing raw `MoqTrack.Range[]` breaks on `moq-lite-08` (`0.23` single-range `Subscription`), `max: null` accidentally backfills entire caches on live joins, `origin.request()` dies on restarts/failover, and `ordered().readFrame()` silently swallows dropped groups (rejected: keeping `ranges[]`, `origin.request()`, and `ordered().readFrame()`).

- **1. Broadcast/track resolution & shared `origin.follow()` handles (`js/metrics/src/{client,types,wasm}.ts`):**
  - Map queries to Broadcast `.metrics/<scope>` and Track `q/<b64url>` / `view/<name>` / `catalog`, adding an explicit optional `mountRoot?: string` (e.g. `"acme"` for `moq-auth` `mounts: { ".metrics": ".metrics/acme" }`): callers always write normal absolute scopes (`metrics('acme/**', 'requests') | sum`, never empty `''`); when `mountRoot` is set, verify the query scope is under `mountRoot`, strip `mountRoot` when forming the Broadcast Path, and allow the bare `".metrics"` Broadcast Path when `scope === mountRoot` (and `".metrics/<relative>"` for descendants).
  - Refcount one `origin.follow(broadcastPath)` per active broadcast path on `MetricsClient` so a dashboard with 15 charts on one scope shares one discovery watch and automatically follows across `moq-metrics` restarts, HA failovers, and on-demand claim handoffs (always resyncing from frame `0` / next Group on publisher `Identity` change, never splicing mid-Group deltas across different replicas).
  - Add `client.catalog(scope)` and `client.listPresets(scope)` over the broadcast's `catalog` track and `TRACKS` (`0x8`) listing.
  - Remove dead mock-only `MetricsConnection.consumeBroadcast` and `TransportFrame.qualityByScope` plumbing; type the connection contract strictly against real `@moq/net` `Connection` / `Origin.Reader`.
- **2. Domain `QueryOptions`, fixed live default, & gap-honest multi-frame reading (`js/metrics/src/{client,types}.ts`):**
  - Replace `ranges` / `subscription` on `QueryOptions` with domain options (`startMs?: bigint`, `endMs?: bigint`, `liveBackMs?: number`, `maxDelayMs?: number`, `priority?: number`, `order?: "ascending" | "descending"`). Default live queries to joining at the **live edge** (`max: Duration.ZERO` / `Latest`, never `max: null`), and translate `startMs`/`endMs`/`liveBackMs` internally to `@moq/net`'s subscription API. Because Groups span an entire epoch and delta decoding must start at `frame 0`, decode leading frames to build row state while yielding **only** frames satisfying `startMs <= timestampMs < endMs` when bounds fall mid-epoch.
  - Read via `ordered().nextItem()` and each group's `readFrame()` instead of `ordered().readFrame()`:
    - On `{ kind: "gap", start, end, error }`, mark `LATE_OR_LAGGED` on the next yielded frame (`resynced: true`) so clients never confuse transport loss with an idle step.
    - Key frame continuity off `(groupKey, frameIndex)` (`frameIndex === 0` is always a full keyframe resetting row state; mid-group frame drop or publisher `Identity` change sets `awaitingKeyframe` until the next group's frame `0`).
  - Fix `AbortSignal` early and in-flight cancellation: check `options.signal` / `cancel` before resolving the broadcast or subscribing (so pre-aborted signals never open transport), wire abort listeners around awaiting broadcast discovery (closing/releasing the follow handle on abort), and forward `options.signal?.reason ?? cancel?.reason` to `ordered.close(...)` instead of discarding it.
- **3. Tests & bundle verification (`js/metrics/test/`, `rattle/metrics_sdk/`):**
  - Update `js/metrics/test/metrics.mjs`, `js/metrics/test/types.ts`, and `tests/metrics_sdk.{rs,mjs}` to test `.metrics/<scope>` routing, `mountRoot: "acme"` querying the tenant root (`metrics('acme/**', ...)` → Broadcast `".metrics"`), mid-epoch `startMs`/`endMs` filtering (decoding from frame `0` without yielding out-of-range frames on either edge), default live-edge join (no accidental oldest-group backfill), shared `origin.follow()` across concurrent queries and `Identity` failover (resyncing from frame `0` with zero row-ID corruption), `{ kind: "gap" }` → `LATE_OR_LAGGED` + `resynced: true`, multi-frame keyframe+delta groups, `catalog` reading, and webpack zero-warning bundling.
  - Regenerate `js/metrics/generated/` if `rattle/metrics_sdk` exports change; pass `nix develop --command just ci`.

## Required

- [Align query broadcast/track namespace to .metrics and decouple path limits](/quest/m3/moq-query-namespace.md) - supplies `.metrics/<scope>` Broadcast + `q/`/`view/`/`catalog` Track naming from `metrics_sdk`
- [Refactor metrics_serve to multi-frame keyframe+delta Groups and split SUBSCRIBE/FETCH](/quest/m3/moq-serve-multiframe-and-fetch.md) - supplies multi-frame keyframe+delta Group fixtures and `catalog` track format

## Related

- [Wire @moq/metrics browser and JS push transport over @moq/net Service::MoqPush](/quest/m4/wasm-sdk-browser-push.md) - adds the write side on top of this aligned `@moq/metrics` client

## Hosts

- linux - Rattle proving, WASM generation, and Node/webpack SDK tests run on Linux
