# [S] Close metrics_core contract gaps and share seeded SipHash-1-3

## Goal

Close three verified contract gaps in `rattle/metrics_core` (Issues `#56`, `#57`, `#58`) so downstream crates stop carrying redundant premises or duplicating codecs, and promote validated `HashSeed`/`SeededState` (SipHash-1-3) into `metrics_core` so `metrics_ring`, `metrics_live`, and `metrics_serve` share one proven seeded hasher.

Non-goals: changing wire/track/block byte formats or proving `HotRing` conservation theorems (`/quest/m1/ring-conservation-and-bounds-proofs.md`).

## Plan

Decided 2026-12-29 (maintainer, `/quest-plan`):
- ✅ **Fix shared proof contracts and duplicated primitives in `metrics_core` once:** Adding `ensures accepts` on `DataQuality::from_bits`, `ghost valid` on `Finite`, proven round-trip specs on `metrics_core::varint`, and shared `HashSeed`/`SeededState` removes downstream premises (`FiniteBounds` in `metrics_sketch`) and duplicate LEB128/SipHash implementations across `metrics_block`, `metrics_ring`, `metrics_live`, and `metrics_serve` (rejected: leaving Issues `#56`–`#58` as ad-hoc workarounds and duplicating `SeededState` per crate).

- **Bidirectional constructor contracts (`#56`):**
  - Add `ensures accepts { bits < 32 → (q : _) × (result ≡ Some q) }` to `DataQuality::from_bits` (`rattle/metrics_core/src/quality.rt`).
  - Audit every other non-allocating `Option`/`Result` constructor in `rattle/metrics_core` (`TimeRange::closed`, `Finite::from_bits`, `NonNegativeFinite::from_bits`, `Scope::parse` validation helper) and add any missing completeness (`accepts`) postconditions.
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

## Related

- [Rewrite metrics_ring v2: pooled overflow, string interning, fail-closed auth/dedup, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - reuses shared `HashSeed`/`SeededState`
- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - keys shared canonical views with `metrics_core::SeededState`
- [Sans-IO MoQ query track router and timed group framing (metrics_serve)](/quest/m3/moq-query-tracks-core.md) - keys preset/ad-hoc tracks with `metrics_core::SeededState`

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux
