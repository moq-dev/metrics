# [S] Add typed auth, range, and quality primitives to metrics_core

## Goal

Harden `rattle/metrics_core` so scope/control-track path collisions, swapped `(grant, scope)` authorization arguments, negative counter/threshold magnitudes, reserved `__*` peer label keys, and inclusive-vs-half-open time-range drift are unrepresentable at compile or parse time — while proving `ScopeSelector::prefix` preserves bytes alongside the existing `Scope::as_str` proof so `metrics_query` can delete its local `ScopeSelector` copy (closing Issue #27).

Non-goals: removing `boundary_prefix(&str, &str)` before open PR #25 (`metrics_query` v2) migrates off it (removed in `/quest/m1/query-fail-closed-and-typed-auth.md`), or migrating `metrics_sketch`, `metrics_wire`, `metrics_ring`, or `metrics_query` onto these new types (owned by their respective follow-up quests).

## Plan

Decided 2026-12-28 (afk, /quest-afk):
- ✅ **Forbid `.metrics` unconditionally in `Scope::parse` and reserve only leading `.self` scopes for `PrincipalRole::System`:** Today `Scope::parse` rejects `.`, `..`, `.overflow`, `*`, and `**`, but accepts `.metrics`, letting peer scopes such as `tenant/.metrics/q/evil` collide with MoQ control/query/ingest track paths `<scope>/.metrics/{q,view,ingest}` and confuse `decode_track`. Forbidding `.metrics` unconditionally makes control-path collisions unrepresentable, while reserving only leading-`.self` scopes (`Scope::is_system_scope()`, i.e. `.self` or `.self/...`) for `PrincipalRole::System` lets relays emit telemetry for legitimate tenant dot-leading broadcast paths such as `acme/.hidden/cam` without rejecting an entire relay batch (alternatives: keep `.metrics` valid and rely on `rfind("/.metrics/q/")` disambiguation; gate every dot-leading segment on `System` and let a tenant's `.hidden` broadcast break relay telemetry batches).
- ✅ **Typed `Grant::{Prefix(Scope), Root}`, `PrincipalRole`, `NonNegativeFinite`, `TimeRange`, `DataQuality`, and `valid_peer_label_key` in `metrics_core`:** Centralizing these small leaf types prevents swapped `(&str, &str)` authorization inversions (`boundary_prefix(requested, grant)` returns `true` when `grant` is a child of `requested`), gives root operators / `System` an explicit `Grant::Root` distinct from tenant prefix grants (covering all scopes and root overflow without allowing empty tenant scopes), replaces duplicated prose checks for `moq.*` and `.self` across four ingest crates with one proven function, unifies half-open `[start_ms, end_ms)` range semantics across Tier 1–3, and gives every tier and SDK one completeness bitflag vocabulary including `TYPE_MISMATCH_SKIPPED` (alternatives: keep raw `&str` grants and per-crate prose checks; introduce a separate `metrics_auth` crate).
- ✅ **Retain `boundary_prefix` temporarily until `metrics_query` migrates:** Keeping `boundary_prefix` exported (marked deprecated in favor of `Grant::allows` / `Grant::allows_selector`) lets this quest land immediately on `main` without breaking in-flight PR #25 (`query-v2-and-shared-core.md`), after which `/quest/m1/query-fail-closed-and-typed-auth.md` removes the raw `(&str, &str)` export (alternatives: delete `boundary_prefix` immediately and break PR #25).

- **Scope & authorization primitives (`rattle/metrics_core/src/scope.rt`):**
  - Add `b".metrics"` to `forbidden()` in `Scope::parse`.
  - Add `Scope::is_system_scope(&self) -> bool` returning `true` iff the first segment is `b".self"` (i.e. `.self` or `.self/...`; other dot-leading tenant segments such as `acme/.hidden` remain valid normal scopes).
  - Add the remaining proven byte-preservation postcondition on `ScopeSelector::prefix` (`result.now ≡ self.now.prefix.text`), closing Issue #27.
  - Add `Grant` (enum `Grant::Prefix(Scope)` | `Grant::Root`, distinct from data `Scope`; `Grant::parse(&str) -> Option<Grant>` constructs `Grant::Prefix` only, while `Grant::root()` is explicitly separated for system/root-operator config so no tenant string can ever parse into root access) with proven `Grant::allows(&self, scope: &Scope) -> bool`, `Grant::allows_root_overflow(&self) -> bool` (`Root` only), and `Grant::allows_selector(&self, selector: &ScopeSelector) -> bool` (`Prefix` proves `specs.boundary_prefix`).
  - Add `PrincipalRole { Tenant, Relay, System }` with proven `PrincipalRole::allows_write(&self, scope: &Scope, name: &str) -> bool`: leading-`.self` scopes (`scope.is_system_scope()`) require `System`; reserved `moq.*` (and literal `"moq"`) metric names and event kinds require `Relay` or `System`; all other valid scopes/names (including tenant dot-leading paths like `acme/.hidden/cam`) are permitted for all roles.
  - Add `valid_peer_label_key(key: &str, max: usize) -> bool`: enforces `valid_text(key, max)` and rejects reserved internal `__*` double-underscore prefixes (preventing peer collision with internal/synthetic keys while permitting real-world labels such as `name` and `kind`).
- **Numeric, time-range, and completeness primitives (`rattle/metrics_core/src/number.rt`, `time.rt`, `quality.rt`):**
  - Add `NonNegativeFinite(Finite)`: constructs only from finite binary64 `>= 0.0`, canonicalizing `-0.0` bits to `+0.0` (`0u64`) so bitwise equality agrees with numerical zero.
  - Add `TimeRange` (`Closed { start_ms: u64, end_ms: u64 }` enforcing half-open `[start_ms, end_ms)` with `start_ms < end_ms`, and `Live { start_ms: u64 }` covering `[start_ms, +inf)`) with `TimeRange::closed`, `TimeRange::live`, `TimeRange::contains(ts_ms) -> bool`, and `TimeRange::overlaps(&self, other: &TimeRange) -> bool`.
  - Add `DataQuality` (bitmask/struct tracking `EXACT`, `OVERFLOW_FOLDED`, `OVERFLOW_EXCLUDED`, `CARDINALITY_SHED`, `LATE_OR_LAGGED`, and `TYPE_MISMATCH_SKIPPED` with monotone `union(&self, other)` merge) so live views, historical readers, timed MoQ groups, HTTP responses, alerts, and SDKs share one exact completeness contract.
- **Proofs & verification:**
  - Preserve `#![never_panics]`, `#![total]`, and `specs/Allows.antt` fallible-allocation freedom across `metrics_core`, proving `ScopeSelector::prefix`, `Grant::allows`, `Grant::allows_selector`, `NonNegativeFinite` non-negativity/canonical-zero, and `TimeRange::closed` `start_ms < end_ms`.
  - Regenerate MIR hashes with `quest gate snek prove --write --affected metrics_core`, export the new APIs in `rattle/metrics_core/snek.toml`, update `rattle/metrics_core/README.md`, and verify parity across Rust (`tests/core.rs`), WasmGC, and LLVM wasm32 (`tests/core.mjs`) including `.metrics` rejection, `.self` + `moq.*` role enforcement (and permitting `acme/.hidden`), `Grant::Prefix` non-commutativity vs `Grant::Root`, `-0.0` canonicalization, `__*` label-key rejection, and half-open `TimeRange` boundaries.

## Closes

- [Prove the metrics_core scope accessors preserve prefix bytes](https://github.com/moq-dev/metrics/issues/27)

## Related

- [Make metrics_sketch fail-closed with typed errors, bounds, and extrema checks](/quest/m0/sketch-fail-closed-errors-and-bounds.md) - consumes `NonNegativeFinite`
- [Enforce typed series groups, non-negative counters, and strict schema in metrics_wire](/quest/m0/wire-typed-series-and-strict-schema.md) - consumes `NonNegativeFinite` and `valid_peer_label_key`
- [Enforce fail-closed query grammar, typed AuthorizedPlan, and anti-DoS limits (metrics_query v3)](/quest/m1/query-fail-closed-and-typed-auth.md) - consumes `Grant`, proven `ScopeSelector`, and deletes deprecated raw `boundary_prefix`
- [Enforce fail-closed auth, transactional dedup, and typed handles in metrics_ring](/quest/m1/ring-fail-closed-ingest-contract.md) - consumes `Grant`, `PrincipalRole`, `TimeRange`, and `DataQuality`

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
