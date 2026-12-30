# [M] Close metrics_core contract gaps, add typed ScopeError, and share seeded SipHash-1-3

## Goal

Close four verified contract gaps in `rattle/metrics_core` and `rattle/metrics_query` (Issues `#56`, `#57`, `#58`, `#63`) so downstream crates stop carrying redundant premises or duplicating codecs, return a typed `ScopeError::{Invalid, Allocation}` with proven bidirectional contracts from `metrics_core`'s allocating scope constructors and propagate `QueryError::Allocation` through `metrics_query` so refused scope allocations are never misclassified as invalid queries, and promote validated `HashSeed`/`SeededState` (SipHash-1-3) into `metrics_core` so `metrics_ring`, `metrics_live`, and `metrics_serve` share one proven seeded hasher.

Non-goals: changing wire/track/block byte formats or proving `HotRing` conservation theorems (`/quest/m1/ring-conservation-and-bounds-proofs.md`).

## Plan

Decided 2026-12-29 (maintainer, `/quest-plan`):
- ✅ **Fix shared proof contracts and duplicated primitives in `metrics_core` once:** Adding `ensures accepts` on `DataQuality::from_bits`, `ghost valid` on `Finite`, proven round-trip specs on `metrics_core::varint`, and shared `HashSeed`/`SeededState` removes downstream premises (`FiniteBounds` in `metrics_sketch`) and duplicate LEB128/SipHash implementations across `metrics_block`, `metrics_ring`, `metrics_live`, and `metrics_serve` (rejected: leaving Issues `#56`–`#58` as ad-hoc workarounds and duplicating `SeededState` per crate).

Decided 2026-12-29 (orchestrator, `/quest-import`):
- ✅ **Fold typed `ScopeError::{Invalid, Allocation}` (`#63`) into this quest (bumped `[S]` → `[M]`):** Updating `metrics_core`'s allocating scope constructors (`Scope::parse`, `ScopeSelector::new`, `Grant::parse`, and bindings wrappers) alongside `#56`–`#58` lets all-crate MIR regeneration/upload and sequencing behind PR `#47` happen once while preventing `metrics_query`, `metrics_promql`, and future crates from conflating invalid scopes with OOM (rejected: standalone `[S]` quest forcing a second all-crate MIR rebuild; `ScopeSelector::from_scope` copy-then-validate workaround; duplicating scope validation in `metrics_query`; immediate `[XS]` fix conflicting with PR `#47`).

- **Bidirectional constructor contracts (`#56`):**
  - Add `ensures accepts { bits < 32 → (q : _) × (result ≡ Some q) }` to `DataQuality::from_bits` (`rattle/metrics_core/src/quality.rt`).
  - Audit every other non-allocating `Option`/`Result` constructor in `rattle/metrics_core` (`TimeRange::closed`, `Finite::from_bits`, `NonNegativeFinite::from_bits`, `depth`) and add any missing completeness (`accepts`) postconditions.
- **Typed `ScopeError` and allocation-vs-invalid propagation (`#63`):**
  - Add `#[repr(u8)] #[derive(Copy, Clone, Eq, PartialEq, Drop)] pub enum ScopeError { Invalid, Allocation }` in `rattle/metrics_core/src/scope.rt` and re-export it from `rattle/metrics_core/src/lib.rt` and `rattle/metrics_core/src/main.rt` (and `rattle/metrics_query/src/lib.rt` for callers using `metrics_query::{Grant, Scope}`).
  - Change `Scope::parse` (`rattle/metrics_core/src/scope.rt:70-77`), `ScopeSelector::new` (`rattle/metrics_core/src/scope.rt:112-114`), `Grant::parse` (`rattle/metrics_core/src/scope.rt:140-144`), `metrics_core::bindings::Grant::parse` (`rattle/metrics_core/src/bindings.rt:9`), and `metrics_query::cases::Grant::parse` (`rattle/metrics_query/src/cases.rt:12`) from `Option<T>` to `Result<T, ScopeError>`. Preserve validate-before-allocate order (`depth(text)` before allocating so invalid scopes never allocate) and prove bidirectional `ensures accepts` (valid input returns `Ok` or `Err(ScopeError::Allocation)`) and `ensures rejects` (`Err(ScopeError::Invalid)` implies `!ValidScope`), while preserving `scope.text ≡ text.now` (and cached `scope.depth` post-PR `#47`) on `Ok` so `Plan::authorize` (`rattle/metrics_query/src/ast.rt:202-215`) stays proven.
  - Keep `Scope::from_string(String) -> Option<Scope>` (`rattle/metrics_core/src/scope.rt:80-86`) unchanged: already-owned input cannot OOM, and `rattle/metrics_wire/proofs/Lists.antt:63` relies on `known.from_string.ensures.restores`.
  - Propagate `ScopeError::Invalid -> QueryError::Invalid` and `ScopeError::Allocation -> QueryError::Allocation` across `rattle/metrics_query/src/{decode.rt,parse.rt,ast.rt,cases.rt}` (`decode.rt:33`, `parse.rt:119-133`, `ast.rt:212`, `cases.rt:12,17,20`), ensuring `parse_scope` immediately returns `Err(QueryError::Allocation)` on OOM rather than falling through to the `/**` / `/*` suffix branches. Update `rattle/metrics_promql` as well if already on `main` when this quest executes (open PR `#48` currently maps `Option` to `QueryError::Invalid`).
  - Optionally simplify `rattle/metrics_wire/src/model.rt:71-76` to call `Scope::parse` after its `MAX_SCOPE_BYTES` check (keeping `WireError::Limit` on over-length inputs) so invalid wire scopes stop allocating before rejection.
  - Update `rattle/metrics_core/README.md` (including line 39's `<!-- proven -->` row), `rattle/metrics_query/README.md` (remove the `#63` caveat at line 57), `tests/core.{rs,mjs}` (assert `Err(ScopeError::Allocation)` in `alloc::sweep` at `tests/core.rs:293-316` and `Err(ScopeError::Invalid)` on malformed inputs), and `tests/metrics_query.{rs,mjs}` (remove the `QueryError::Invalid` arm and `invalid` counter workaround in `refused_allocations_are_errors_that_leak_nothing` at `tests/metrics_query.rs:377-416`).
- **Type-level `Finite` invariant (`#57`):**
  - Record `ghost valid` (exponent field `!= 2047`) directly on `metrics_core::Finite` (`rattle/metrics_core/src/number.rt`, matching `NonNegativeFinite`) and add `ensures` postconditions to `Finite::new`.
  - Delete the now-redundant `FiniteBounds` premise and private `finite` helper from `rattle/metrics_sketch` (specs, proofs, and `src/`).
- **Proven shared varint round trips (`#58`):**
  - Move the canonical LEB128/zigzag format specs and round-trip lemmas from `rattle/metrics_block` into `rattle/metrics_core` so `put_varint`, `get_varint`, `zigzag`, and `unzigzag` prove exact left-inverse round trips.
  - Replace `rattle/metrics_block`'s duplicated LEB128 varint encoder/decoder with `metrics_core::varint`, deleting the duplicate code and lemmas.
- **Shared `HashSeed` & `SeededState` (`rattle/metrics_core/src/hash.rt`):**
  - Add `HashSeed::new(key0: u64, key1: u64) -> Option<HashSeed>` rejecting `(0, 0)` (with `ghost valid` and no default) plus `SeededState` (SipHash-1-3 with domain-separated length-prefixed parts, proven `no_more` in `specs/Allows.antt`) so `metrics_ring`, `metrics_live`, and `metrics_serve` key hash tables and canonical query bytes with one shared proven hasher.
  - If `/quest/m1/ring-reshape-and-live-hooks.md` (ring v2) has already landed with a local `HashSeed`/`SeededState`, migrate `rattle/metrics_ring` onto `metrics_core::{HashSeed, SeededState}` (mapping `None` to `RingInitError`) and delete the ring's duplicate copy in the same PR.
- **Verification:**
  - Keep fail-closed `("", no_more)` defaults across all touched crates, update affected `README.md` `<!-- proven -->` tables, regenerate and publish MIR hashes (`quest gate snek prove --write --affected metrics_core`, `quest gate snek upload`), and pass `nix develop --command just ci --all`.

## Required

- [Polish metrics_core hot-path/layout gaps, tighten metrics_query Allows.antt, and drop stray test-alert recipe](/quest/m1/core-and-query-zero-alloc-polish.md) - lands `Scope` depth cache and `DataQuality` helpers on `metrics_core` before adding `ghost valid` and varint contracts

## Closes

- [DataQuality::from_bits omits an accepts clause for bits < 32](https://github.com/moq-dev/metrics/issues/56)
- [Record finiteness in metrics_core::Finite so quantile contracts need no premise](https://github.com/moq-dev/metrics/issues/57)
- [Prove varint round trips in metrics_core and reuse them in metrics_block](https://github.com/moq-dev/metrics/issues/58)
- [metrics_query reports a refused scope allocation as Invalid](https://github.com/moq-dev/metrics/issues/63)

## Related

- [Rewrite metrics_ring v2: pooled overflow, string interning, fail-closed auth/dedup, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - reuses shared `HashSeed`/`SeededState`
- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - keys shared canonical views with `metrics_core::SeededState`
- [Sans-IO MoQ query track router and timed group framing (metrics_serve)](/quest/m3/moq-query-tracks-core.md) - keys preset/ad-hoc tracks with `metrics_core::SeededState`

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux
