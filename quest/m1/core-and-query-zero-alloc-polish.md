# [S] Polish metrics_core hot-path/layout gaps, tighten metrics_query Allows.antt, and drop stray test-alert recipe

## Goal

Close the concrete `metrics_core` hot-path, layout, and ergonomic gaps left by PRs #35 and #31 (`ScopeSelector::matches` re-scanning `depth(prefix)` on every call, missing `#[repr]` attributes, missing `DataQuality` query helpers), tighten `rattle/metrics_query/specs/Allows.antt` to fail-closed `("", no_more)` once v3 lands, and remove the stray bespoke `test-alert` `justfile` recipe added by PR #39.

Non-goals: changing wire/track byte formats, adding `impl Model` field contracts or nonexistent lookup-table proofs (dropped with `zero-alloc-allows-and-layout-hardening.md`), or refactoring `metrics_ring`/`metrics_wire` (handled in their own quests).

## Plan

- **`metrics_core` hot-path & layout polish (`rattle/metrics_core/src/`):**
  - Cache validated segment count `depth: u8` on `Scope` (computed once in `Scope::parse` and `Scope::from_string`) and add `ScopeSelector::matches_scope(&self, scope: &Scope, overflow: bool) -> bool` so `metrics_live`, `metrics_ring`, and `metrics_store` match typed `&Scope` values in O(prefix len) without re-scanning `self.prefix` or taking raw `&str`. Keep `ScopeSelector::matches(&self, scope: &str, overflow: bool)` reusing `self.prefix`'s cached depth.
  - Add `#[repr(u8)]` on `PrincipalRole` (`src/scope.rt`) and `#[repr(transparent)]` on `NonNegativeFinite` (`src/number.rt`) and `DataQuality` (`src/quality.rt`).
  - Add `DataQuality::is_exact(&self) -> bool` and `DataQuality::contains(&self, flag: DataQuality) -> bool` (with Rust/wasm32 binding exports as needed) and unit tests in `tests/core.rs` and `tests/core.mjs`.
- **Fail-closed zero-alloc `Allows.antt` on `metrics_query` (`rattle/metrics_query/specs/Allows.antt`):**
  - Flip `rattle/metrics_query/specs/Allows.antt` from blanket `("", fallible_allocations)` to `("", no_more)`, listing only allocating and heap-freeing paths (parsing, decoding, encoding, `Drop` impls) under `fallible_allocations`, so pure hot-path functions (`matches_labels`, `glob`, `same_bytes`, `SignalOperatorMatrix::check`, `AuthorizedPlan::matches_scope`, and getters) are proven zero-heap.
  - Update `rattle/metrics_query/README.md`'s `<!-- proven -->` table to document the proven `no_more` boundary.
- **Justfile cleanup (`justfile`):**
  - Remove the bespoke `test-alert` recipe (and its doubled comments) left by PR #39; `just test-crate metrics_alert metrics_alert --include-tests` and `just test` already cover it cleanly.
- **Verification:**
  - Regenerate and publish MIR hashes (`quest gate snek prove --write --affected metrics_core metrics_query`, `snek upload`) and pass `just ci --all`.

## Required

- [Enforce fail-closed query grammar, typed AuthorizedPlan, and anti-DoS limits (metrics_query v3)](/quest/m1/query-fail-closed-and-typed-auth.md) - avoids conflicting with PR #38 on `metrics_core` and `metrics_query`

## Related

- [Reshape metrics_ring with pooled overflow, unified histograms, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - benefits from `ScopeSelector::matches_scope` and `DataQuality` helpers
- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - benefits from `ScopeSelector::matches_scope`, `DataQuality`, and `no_more` on `metrics_query` matchers

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
