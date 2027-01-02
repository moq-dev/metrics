# [S] Align query broadcast/track namespace to .metrics and decouple path limits

## Goal

Fix the MoQ broadcast-path collision and coupled path-length ceiling across `metrics_query`, `metrics_serve`, `metrics_server_core`, and `metrics_sdk`:

- Move canonical and preset query routing off Broadcast `<scope>` + Track `.metrics/...` (which collides with live media broadcasts at `<scope>` under MoQ's longest-prefix terminal-`NOT_FOUND` resolution and bypasses `moq-hidden`) to **Broadcast `.metrics/<scope>`** + **Track `q/<base64url>`** | **`view/<name>`** | **`catalog`**, matching `moq-relay`'s read-only `mounts` pattern (`.metrics` → `.metrics/<root>`).
- Decouple standalone canonical plan bytes (`MAX_PLAN_BYTES = MAX_SCOPE_BYTES + MAX_TRACK_BYTES = 5,120 B`), MoQ Broadcast Path (`<= 4,096 B` and `<= 32` segments for `.metrics/<scope>`, i.e., `scope <= 4,087 B` and `<= 31` segments), and scope-free canonical Track Name (`q/<base64url>` `<= 1,024 B`), while keeping valid 32-segment or `4,088..=4,096 B` scopes queryable over HTTP by making the MoQ track metadata optional in `metrics_server_core::Question`.

Non-goals: multi-frame keyframe+delta Group framing and `SUBSCRIBE`/`FETCH` splitting in `metrics_serve` (`/quest/m3/moq-serve-multiframe-and-fetch.md`), `@moq/metrics` TypeScript client updates (`/quest/m3/sdk-moq-client-alignment.md`), or mounting `Service::Moq` onto `moq-metrics` (`/quest/m3/moq-query-tracks.md`).

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` MoQ alignment):
- ✅ **Broadcast = `.metrics/<scope>`, Track = `q/<b64url>` | `view/<name>` | `catalog`:** Disjoint hidden root prefix gives O(1) prefix claims on `moq-relay`, zero collision with media broadcasts at `<scope>`, native `moq-hidden` suppression, `TRACKS` (`0x8`) discovery for presets/catalog, and read-only tenant isolation via `moq-auth` `mounts: { ".metrics": ".metrics/<root>" }` (rejected: keeping Broadcast = `<scope>` + Track = `.metrics/q/...`, which hijacks or gets terminal `NOT_FOUND` from media broadcasts; Broadcast = `<scope>/.metrics`, which still loses to longer exact media broadcasts without an upstream `Exact` claim flag).
- ✅ **Decouple `MAX_PLAN_BYTES` (`5,120 B`), Broadcast Path (`<= 4,096 B` / `<= 32` segments), and Track Name (`<= 1,024 B`):** MoQ carries `Broadcast Path` and `Track Name` as separate wire fields, and `Plan::canonical_bytes()` / `decode_plan()` embed `<scope>` (rejected: keeping the coupled `1,024 B` combined limit across `canonical_bytes()` and `track_name()`, which rejects valid scopes `> 1,000 B`).

- **1. Decoupled `Plan` bytes and `QueryTrack` (`rattle/metrics_query/`):**
  - Separate `MAX_PLAN_BYTES = MAX_SCOPE_BYTES + MAX_TRACK_BYTES` (`5,120 B`, bounding `Plan::canonical_bytes()` and `decode_plan()`, which embed `scope`) from `MAX_TRACK_BYTES = 1,024 B` (bounding only the scope-free `encode(false)` / `track = "q/<base64url>"` string).
  - Introduce `QueryTrack { broadcast: String, track: String }` returned by `Plan::moq_track()` (replacing coupled `<scope>/.metrics/q/<b64url>`):
    - `broadcast = ".metrics/<scope>"`, checked strictly against the MoQ wire limits `broadcast.len() <= MAX_SCOPE_BYTES` (`4,096 B`, i.e. `scope.len() <= 4,087 B`) and `<= 32` segments (i.e. `scope.depth() <= 31`) **before** allocating.
    - `track = "q/<base64url>"`, checked strictly against `<= MAX_TRACK_BYTES` (`1,024 B`) **before** allocating.
  - Update `decode_track(broadcast, track, &grant)` to strip `".metrics/"` from `broadcast`, restore `<scope>`, decode `"q/<base64url>"`, authorize against `grant`, and verify canonical round-trip.
- **2. `TrackRouter`, `Question`, and `metrics_sdk` (`rattle/metrics_serve/src/tracks.rt`, `rattle/metrics_server_core/`, `rattle/metrics_sdk/`):**
  - Update `TrackRouter::resolve_for(broadcast, track, grant)` and `preset_track(scope, name)` to use Broadcast `".metrics/<scope>"` + Track `"q/<b64url>"` or `"view/<name>"`, and reserve `CATALOG_TRACK = "catalog"` (`broadcast = ".metrics/<scope>"`, `track = "catalog"`).
  - Make the MoQ `QueryTrack` on `metrics_server_core::Question` optional (`Option<QueryTrack>`, returning `broadcast` and `track` in HTTP JSON when representable and omitting them for valid `32`-segment or `4,088..=4,096 B` scopes) so HTTP `/v1/query` never regresses on valid `metrics_core::Scope` inputs that exceed `.metrics/<scope>`'s 31-segment / 4,087-byte MoQ headroom.
  - Export the decoupled `(broadcast, track)` helpers from `rattle/metrics_sdk` and regenerate `js/metrics/generated/` (keeping existing `@moq/metrics` contract tests green until `/quest/m3/sdk-moq-client-alignment.md` cuts `client.ts` over).
- **3. Verification:**
  - Prove `#![never_panics]`, `#![total]`, fail-closed pre-allocation limit checks (`Limit` under OOM), `QueryTrack` / `preset_track` exact `.metrics/<scope>` prefix invariants, and `Grant` containment on 64-bit MIR.
  - Test long valid scopes (`> 1,024 B` up to `4,087 B` / `31` segments succeeding on MoQ tracks and `canonical_bytes()`, `4,088..=4,096 B` and `32`-segment scopes failing `moq_track()` cleanly with `Limit` while still succeeding on `canonical_bytes()` and HTTP `POST /v1/query`), escaped slashes (`a\/.metrics/b`), and Rust/wasm32 parity across `tests/metrics_query.*`, `tests/metrics_serve.*`, `tests/metrics_server_core.*`, and `tests/metrics_sdk.*`.
  - Regenerate and publish MIR for all affected crates; pass `nix develop --command just ci`.

## Related

- [Refactor metrics_serve to multi-frame keyframe+delta Groups and split SUBSCRIBE/FETCH](/quest/m3/moq-serve-multiframe-and-fetch.md) - builds multi-frame Groups and `catalog` track on the `.metrics/<scope>` layout
- [Align @moq/metrics query client with .metrics namespace, multi-frame Groups, and @moq/net 0.23](/quest/m3/sdk-moq-client-alignment.md) - cuts `@moq/metrics` over to `.metrics/<scope>` Broadcast + `q/`/`view/`/`catalog` Tracks

## Hosts

- linux - Rattle proving, MIR regeneration, and full suite execution require Linux
