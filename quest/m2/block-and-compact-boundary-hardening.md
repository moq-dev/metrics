# [M] Harden metrics_block and metrics_compact with typed core boundaries and function-level Allows.antt

## Goal

Close the boundary-type and proof-policy gaps left by `metrics_block` (PR `#54`) and `metrics_compact` (PR `#60`) before `rattle/metrics_store` locks onto their APIs and on-disk format: enforce `metrics_core::{Scope, ScopeSelector, TimeRange, valid_text}` (with explicit root overflow support) and non-zero `run` IDs across builders, footers, selectors, and retention policies, support `ScopeSelector::Direct` and `ScopeSelector::Overflow` in both `Index::select` and `Index::select_events`, delete duplicated text validation (`wire.rt::is_clean`), and replace all 14 module-wide `fallible_allocations` overrides in each crate (28 total) with function-level fail-closed `("", no_more)` policies.

Non-goals: changing columnar compression algorithms or CRC-32C/SHA-256 digests, duplicating the `metrics_core::varint` migration already owned by `/quest/m1/core-contracts-and-seeded-hash.md`, or implementing disk/S3 I/O (`/quest/m2/object-store-cold-tier.md`).

## Plan

Decided 2026-12-30 (maintainer, `/quest-plan`):
- ✅ **Harden `metrics_block` and `metrics_compact` typed boundaries and function-level `Allows.antt` before `metrics_store` integrates them:** Both crates currently exempt 14 modules each (28 total) as `fallible_allocations` (leaving only 1 function proven `no_more` in `metrics_compact` and failing open for new functions in both crates), accept raw unvalidated `scope: String` (allowing `"a/.metrics"`, `"a/.."`, `"a/"`, or `"a\\"` that break `retain::side`), allow `run == 0`, take raw `(start_ms, end_ms)` instead of half-open `TimeRange`, and omit `ScopeSelector::Direct` (`a/*`) in `Index::select` and `Index::select_events`. Tightening their APIs and bumping the pre-1.0 block format once before `metrics_store` writes any block avoids downstream churn (rejected: keeping raw-string APIs as-is; skipping block/compact cleanup).

- **Typed `metrics_core` boundaries in `rattle/metrics_block`:**
  - Validate every scope string referenced by `BlockBuilder`, `Series`, `Event`, `ScopeQuality`, `Index::open` (`headers`, `qualities`, `event_spans`), and decoded event pages through `metrics_core::Scope` (rejecting `.metrics`, `.overflow`, `.`, `..`, `*`, `**`, trailing `\`, >4096 bytes, or >32 segments), with an **explicit root overflow representation** (`Option<metrics_core::Scope>`, serialized as `""` in the dictionary, permitted **only** for `OverflowClass::{OverflowDetail, OverflowCatchAll}` series and root `ScopeQuality` marks — still rejecting empty scopes on `OverflowClass::Exact` series, `Event`s, and `EventSpan`s so `HotRing`'s root overflow flushes cleanly and `Grant::Root` / `selector == None` scans conserve totals).
  - Require half-open `metrics_core::TimeRange` (`Closed { start_ms, end_ms }` with `start_ms < end_ms`) on `Meta` and queries, and require non-zero `run` (`run != 0`, aligning with `metrics_wire::RunId`) on `Event`. Bump magic `MB02` → `MB03` if tightened `Index::open` / event-page validation rejects bytes previously accepted by `MB02`.
  - Reuse `metrics_core::valid_text` for control-character checks (`text.is_empty() || metrics_core::valid_text(text, text.len())` where empty strings are valid, such as optional event field values, folded label values, and root-overflow dictionary entries, deleting `wire.rt::is_clean`'s duplicate control-byte loop and its duplicate spec/lemmas).
  - Replace both `select::Query` (`Index::select`) and `Index::select_events`'s `(scope: Option<String>, is_recursive: bool, start_ms, end_ms)` with typed `Option<metrics_core::ScopeSelector>` (where `None` is root-wide, including root overflow) and `metrics_core::TimeRange` (plus optional `OverflowClass` filter on `select::Query`), matching `ScopeSelector::{Exact, Direct, Recursive, Overflow}` with `overflow = (header.key.class != OverflowClass::Exact)` using `ScopeSelector::matches` / `matches_scope` over the dictionary prefix range (`Direct` matches one unescaped child segment for `OverflowClass::Exact` and events, plus the prefix itself for `OverflowDetail`/`OverflowCatchAll`; `Overflow` matches `OverflowDetail`/`OverflowCatchAll` at the prefix).
  - Keep `Index::open` / `chunks` / `events` / `verify` round-trip and parser-characterization proofs intact over the tightened format.
- **Typed `Scope` retention policies & empty-merge handling in `rattle/metrics_compact`:**
  - Change `Policy::set` (`rattle/metrics_compact/src/retain.rt`) to take a validated `metrics_core::Scope` instead of raw `String` (eliminating `"a/"` and `"a\\"` inputs that currently misclassify descendants in `side()`), and validate scope ordering/prefix containment against `metrics_core::Scope` semantics.
  - Update `Merger::new` (`rattle/metrics_compact/src/merge.rt`) to detect the all-inputs-covered empty-merge case before constructing `Meta` (storing `builder: Option<BlockBuilder>` and marking `is_done = true` so `finish` keeps returning `Ok(None)` instead of fabricating an inverted `start_ms = u64::MAX, end_ms = 0` sentinel `Meta`).
- **Function-level fail-closed `("", no_more)` `Allows.antt` in both crates:**
  - Remove all 14 module-wide `("mod", fallible_allocations)` entries in `rattle/metrics_block/specs/Allows.antt` and all 14 in `rattle/metrics_compact/specs/Allows.antt` (28 total), naming only specific allocating and heap-freeing (`Drop`) functions under `fallible_allocations` so every pure helper, predicate, comparator, rollup math function, and footer/query accessor is proven `no_more` (including `metrics_compact`'s `rollup::{width_ms, stamp, add_counts, merge_ints, newest, int_rollup, real_rollup}`, `retain::{Retention::new, hot_ms, window_ms, is_past, horizon_ms, is_expired, side, any_of}`, `provenance::{precedes, is_same, extends, follows, are_apart, is_within}`, `plan::{above, below, partition_ms, level_of}`, `merge::{rolled, newest, is_newer}`, `happen::is_same`, `catalog::widened`, and `metrics_block`'s read/select/scan paths).
  - Remove `metrics_block` and `metrics_compact` from `tests/crates.mjs`'s shrink-only module-override grandfather list.
- **Verification:**
  - Update `rattle/metrics_block/README.md` and `rattle/metrics_compact/README.md` (`<!-- proven -->` tables and format docs), add Rust + wasm32 contract tests covering root overflow round-trips and `selector == None` scans, empty-scope rejection on `Exact` series and events, invalid scopes (`"a/.metrics"`, `"a/"`, `"a\\"`), `run == 0`, `ScopeSelector::{Exact, Direct, Recursive, Overflow}` (including escaped slashes `a\/b`) on both `select` and `select_events`, `TimeRange`, redundant empty-merge `Ok(None)`, and allocation-refusal sweeps via `tests/common/`.
  - Regenerate and publish MIR (`quest gate snek prove --write --affected metrics_block metrics_compact`, `quest gate snek upload`) and pass `nix develop --command just ci --all`.

## Required

- [Close metrics_core contract gaps, type CoreError, and share seeded SipHash-1-3](/quest/m1/core-contracts-and-seeded-hash.md) - supplies typed `CoreError`, `ScopeSelector::from_scope`, `Finite` `ghost valid`, and shared proven `metrics_core::varint`
- [Enforce proof-policy and repo-hygiene rules mechanically in CI](/quest/m1/mechanical-proof-and-hygiene-gate.md) - enforces the module-wide `fallible_allocations` ban that this quest removes `metrics_block` and `metrics_compact` from

## Related

- [Tier 2 micro-block durability and Tier 3 cold object-store (metrics_store)](/quest/m2/object-store-cold-tier.md) - builds directly on the hardened block and compaction boundaries

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux
