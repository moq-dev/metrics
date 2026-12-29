# [S] Preserve full incident identity in metrics_alert provider dedup keys

## Goal

Encode the full `(rule_id, fingerprint, starts_at)` tuple unambiguously in `rattle/metrics_alert` provider deduplication keys (`v1:<16hex-fp>:<16hex-starts_at>:<rule_id>`), enforce the 255-UTF-8-byte provider key cap in `build_payload_with_key`, drop unseeded `DedupKey::hash()` while exporting `DedupKey::token()`, and verify both providers (`PagerDuty` and `IncidentIo`) across Rattle proofs, Rust/wasm32 tests, READMEs, and regenerated Linux MIR hashes.

Non-goals: adding legacy v0 dual-resolve fallback machinery (neither `rattle/metrics_server` nor any live incidents exist before `/quest/m4/promql-compat-and-alerts.md`), changing `AlertRule::new` (`MAX_RULE_TEXT = 256`) or `DedupKey::new` (`MAX_PEER_TEXT = 256`) limits for non-keyed channels, or modifying non-`metrics_alert` crates.

## Plan

### Settled decisions

- ✅ **Provider wire format:** Encode provider keys as `v1:<16hex-fp>:<16hex-starts_at>:<rule_id>` using lowercase zero-padded 16-character big-endian hex for `fingerprint` and `starts_at` (fixed 37-byte ASCII prefix leaving 218 UTF-8 bytes for `rule_id` under PagerDuty's 255-character limit; strictly injective even when `rule_id` contains `:`, `"`, `\`, or multi-byte UTF-8, with zero escaping expansion and fixed-offset parsing at bytes `3..19`, `20..36`, and `37..`) (rejected: unversioned `<rule_id>:<16hex-fp>:<16hex-starts_at>`).
- ✅ **Provider 255-byte length boundary:** Keep `AlertRule::new` (`MAX_RULE_TEXT = 256`, `rattle/metrics_alert/src/eval.rt:6`) and `DedupKey::new` (`MAX_PEER_TEXT = 256`, `rattle/metrics_alert/src/ha.rt:4`) at 256 UTF-8 bytes so non-keyed channels (`Discord`, `EmailSmtp`, `JsonWebhook`) are unaffected, and fail loud in `build_payload_with_key` (`rattle/metrics_alert/src/notify.rt`) with `NotifyError::Limit` when the encoded provider key exceeds **255 UTF-8 bytes** (checked in UTF-8 bytes before JSON escaping — and checked via `37 + key.rule_id().len() > 255` before allocating the token so oversized keys fail zero-alloc) for both `PagerDuty` (`dedup_key`) and `IncidentIo` (`deduplication_key`) (rejected: tightening `DedupKey::new` / `AlertRule::new` max `rule_id` length across all channels).
- ✅ **Public API surface (`rattle/metrics_alert/snek.toml:48-52`):** Drop unseeded FNV-1a `DedupKey::hash()` from `snek.toml` and `ha.rt` (matching PR `#38` removing unseeded FNV plan hashing in `metrics_query`) and export `DedupKey::token()` in `snek.toml` so Rust and wasm32 callers share the canonical full-tuple key formatter; the implementation PR title must carry a breaking `!` marker because removing exported `DedupKey::hash()` is a breaking API change (zero crates depend on `metrics_alert` today) (rejected: keeping `DedupKey::hash()` exported or leaving `DedupKey::token()` internal).

### Implementation

- **Root cause on `origin/main`:**
  - `rattle/metrics_alert/src/ha.rt:32-54`: `DedupKey::token` formats lossy `"{rule_id}:{16-hex-fnv64}"` via unseeded 64-bit FNV-1a `DedupKey::hash()`, contradicting `ha.rt:21-22,46-47` and `rattle/metrics_alert/README.md:10-11` (which state receivers compare all three fields and that `build_payload_with_key` serializes the full deterministic `DedupKey`).
  - `rattle/metrics_alert/src/notify.rt:145-154,186-213`: `build_payload_inner` emits `key.token()` directly into `PagerDuty` `"dedup_key"` (`192-193`) and `IncidentIo` `"deduplication_key"` (`204-205`) with no provider key length check, and unconditionally allocates either `key.token()` (for `build_payload_with_key`) or a dead `fallback` `String` copy of `destination` (`149-153`, for `build_payload` / `build_payload_state`) even for non-keyed channels (`Discord`, `EmailSmtp`, `JsonWebhook`).
- **Canonical full-tuple token & API update (`rattle/metrics_alert/src/ha.rt`, `snek.toml`):**
  - Define `pub const DEDUP_TOKEN_PREFIX_BYTES: usize = 37;` (`"v1:"` + 16 hex + `":"` + 16 hex + `":"`) and replace `DedupKey::token(&self) -> Option<String>` to emit `v1:<16hex-fp>:<16hex-starts_at>:<rule_id>` using lowercase `0-9a-f` big-endian bytes of `fingerprint` and `starts_at` followed by `self.rule_id.as_str()` (e.g., `DedupKey::new("cpu", 7, 1000)` encodes to `"v1:0000000000000007:00000000000003e8:cpu"`). Keep `DedupKey::token` total over all valid `DedupKey`s (`rule_id` up to 256 bytes, yielding up to 293 UTF-8 bytes) so `None` signals only fallible allocation failure rather than conflating OOM with provider limits.
  - Delete `DedupKey::hash(&self)` from `ha.rt` and `rattle/metrics_alert/snek.toml:52`, and export `metrics_alert::ha::impl-DedupKey::token` in `snek.toml`.
- **Zero-alloc provider length check & dead-allocation cleanup (`rattle/metrics_alert/src/notify.rt`):**
  - Add `pub const MAX_PROVIDER_DEDUP_KEY_BYTES: usize = 255;` alongside the channel bounds (`notify.rt:6-10`).
  - In `build_payload_inner` (`notify.rt:136-162`), after existing `NotifyError::Invalid` validation, handle `dedup_key` **only** for `NotificationKind::PagerDuty | NotificationKind::IncidentIo`: require `Some(key)` (`NotifyError::Invalid`), check `DEDUP_TOKEN_PREFIX_BYTES + key.rule_id().len() > MAX_PROVIDER_DEDUP_KEY_BYTES` (equivalently `key.rule_id().len() > 218`, checked in UTF-8 bytes before JSON escaping and before allocating `key.token()`, `target`, `content_type`, or `out`) and return `Err(NotifyError::Limit)` zero-alloc if exceeded, then materialize `key.token().ok_or(NotifyError::Allocation)?`.
  - Remove the unused `fallback` `String` allocation (`notify.rt:149-153`) and skip both token formatting and the 255-byte provider key cap on `Discord`, `EmailSmtp`, and `JsonWebhook` (including when called via `build_payload_with_key` with a 219–256-byte `rule_id`).
  - Because `valid_text` (`rattle/metrics_core/src/scope.rt:6-17`) guarantees valid non-empty UTF-8 without C0/DEL/C1 control characters and every Unicode scalar satisfies `1 <= utf16_units <= utf8_bytes`, enforcing `token.len() <= 255` UTF-8 bytes before JSON escaping guarantees `<= 255` UTF-8 bytes, Unicode scalar values, and UTF-16 code units while `put_json` continues to enforce `max_bytes` on the escaped JSON body.
- **Cutover & host-integration contract (`rattle/metrics_alert/README.md`):**
  - Perform a clean cutover without legacy v0 dual-resolve machinery (confirm `rattle/metrics_server` has not yet landed when starting; `/quest/m4/promql-compat-and-alerts.md` is currently gated behind `m3/native-server-and-http.md`, so no live incidents exist today).
  - Document the `v1:<16hex-fp>:<16hex-starts_at>:<rule_id>` format, `DedupKey::token()` export, removal of `DedupKey::hash()`, and the 255-byte provider cap (218-byte max `rule_id` for PagerDuty/incident.io; 256 bytes retained for `AlertRule`/`DedupKey` and non-keyed channels). Also note the host-integration requirements for downstream mounts (such as `/quest/m4/promql-compat-and-alerts.md`): reject `rule_id.len() > 218` at rule-config load time and in `alert-test` when a rule routes to `PagerDuty` or `IncidentIo` (so misconfigured rules fail at load rather than on first page), and persist the emitted provider key per active incident if a future key format version beyond `v1:` is introduced.
- **Fail-closed `Allows.antt`, proofs, tests, READMEs, & MIR:**
  - Preserve fail-closed `rattle/metrics_alert/specs/Allows.antt` (`("", no_more)` + minimal `fallible_allocations`, built on `/quest/m4/alert-zero-alloc-and-fallible-tables.md`), keeping `DedupKey::token` (and any allocating formatting helper) under `fallible_allocations` and any fixed-buffer hex or length-check helper under `no_more`.
  - Add lightweight Rattle proofs (e.g., exact `37 + rule_id.len()` byte length and injectivity of `v1:<16hex-fp>:<16hex-starts_at>:<rule_id>` over `(rule_id, fingerprint, starts_at)` via a pure hex helper, plus the `<= 255`-byte provider key rejection on `PagerDuty`/`IncidentIo`) and state clearly what is proven vs tested in `rattle/metrics_alert/README.md` (and root `README.md` if the crate summary changes).
  - Expand `tests/metrics_alert.rs` (updating `key.hash()` at `191-192` and loose `"cpu:"` substring checks at `341,371,417`) and `tests/metrics_alert.mjs` (currently zero `DedupKey`/payload coverage) to verify:
    - Exact `v1:<16hex-fp>:<16hex-starts_at>:<rule_id>` trigger and resolve parity for both `PagerDuty` (`dedup_key`) and `IncidentIo` (`deduplication_key`), including `0` and `u64::MAX` zero-padding and grouped alerts using `incident_fingerprint()` / `incident_starts_at()`.
    - Distinct `fingerprint` and distinct `starts_at` produce distinct serialized provider keys.
    - `rule_id` containing `:`, `"`, `\`, and multi-byte UTF-8 round-trips unambiguously inside the JSON payload and matches `DedupKey::token()`.
    - Boundary lengths: 218-byte `rule_id` (ASCII and multi-byte UTF-8) → 255-byte key succeeds on `PagerDuty` and `IncidentIo` (trigger and resolve); 219-byte `rule_id` → 256-byte key returns `Err(NotifyError::Limit)` on `PagerDuty` and `IncidentIo` while `AlertRule::new` / `DedupKey::new` (up to 256 bytes), `DedupKey::token()`, and `build_payload` / `build_payload_with_key` on `Discord`, `EmailSmtp`, and `JsonWebhook` still succeed.
    - `DedupKey::token()` and `build_payload_with_key` Rust↔wasm32 parity.
  - On x86-64 or ARM64 Linux, regenerate and publish MIR hashes (`quest gate snek prove --write --affected metrics_alert` and `quest gate snek upload`, documenting the maintainer upload step if MIR store credentials are unavailable) and pass `nix develop --command just ci --all`.

## Related

- [Mount PromQL HTTP endpoints, alert loop, webhook delivery, and alert-test CLI](/quest/m4/promql-compat-and-alerts.md) - mounts `metrics_alert` onto `moq-metrics` (follow up there for config-load `rule_id` length checks on keyed providers and per-incident key persistence before any post-`v1:` format bump)

## Closes

- [Preserve full incident identity in metrics_alert provider deduplication keys](https://github.com/moq-dev/metrics/issues/46)

## Hosts

- linux - Rattle proving and MIR hash regeneration require x86-64 or ARM64 Linux
