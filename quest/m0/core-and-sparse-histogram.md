# [M] Extract metrics_core and unify ExpHistogram into one bit-exact sparse core

## Goal

Extract `rattle/metrics_core` for shared bounded primitives (`Scope`, `ScopeSelector`, `boundary_prefix`, `valid_text`, `Finite(u64)`, and canonical LEB128 varints) and rewrite `rattle/metrics_sketch` around `metrics_core::Finite` and one canonical sparse `ExpHistogram` using O(1) IEEE-754 bit extraction, fixing the subnormal folding bug so `metrics_wire`, `metrics_ring`, `metrics_live`, `metrics_block`, and `metrics_compact` all share one proven histogram type and math implementation.

Non-goals: changing the wire frame codec (`/quest/m0/wire-v3-series-grouped-codec.md`) or performing the architectural reshape of `metrics_ring` (`/quest/m1/ring-reshape-and-live-hooks.md`). Where removing `FiniteF64` or updating `ExpHistogram` affects crates already on `main` (including `metrics_ring` if PR #9 has merged), include the minimal compile-and-test-passing update to those dependents so `just ci` stays green.

## Plan

- **Shared leaf crate (`rattle/metrics_core/`):**
  - Own the single canonical definitions of `Scope` (zero-allocation segment validation with `\/` and `\\` escaping, forbidding `.`, `..`, `*`, `**`, `.overflow`, and control chars), `ScopeSelector` (`Exact`, `Direct`, `Recursive`, `Overflow`) with escape-aware `boundary_prefix` and `matches`, `valid_text` (consistent control-character rule across all crates), `Finite(u64)` (bit-exact finite `f64` rejecting `NaN` and `±Inf`), and canonical LEB128 varint/zigzag helpers.
  - Prove `#![never_panics]`, `#![total]`, `specs/Allows.antt` fallible-allocation freedom, and `ScopeSelector::matches` / `boundary_prefix` containment postconditions once in `metrics_core`.
- **Canonical sparse `ExpHistogram` (`rattle/metrics_sketch/`):**
  - Replace the preallocated 2 × 160-slot dense `Vec<u64>` (2,560 bytes per empty histogram) and duplicate `FiniteF64` with `metrics_core::Finite` and sorted sparse `BucketRun { offset: i32, count: u64 }` vectors (`<= 160` non-zero runs per sign, zero heap allocation when empty).
  - Restrict bucket offsets to the representable `f64` bucket index domain for `scale ∈ [-4, 20]` (matching OpenTelemetry / Prometheus Native Histograms and preventing invalid `i32::MAX` offsets).
  - Replace the up-to-1,100-iteration floating-point divide/multiply loops in `raw_bucket_index` and `two_to` with O(1) IEEE-754 `to_bits()` / `from_bits()` exponent and mantissa extraction.
  - Add an explicit `zero_threshold == 0.0` no-fold fast path and exact representable-boundary comparison for positive/negative subnormal thresholds so merging an empty histogram is an identity on bucket placement while preserving pre- and post-alignment reset checks in `sub_delta`.
  - Provide proven `observe`, `merge`, `sub_delta`, `fold_zero`, `downscale`, `from_runs`, and `quantile` directly on sparse `ExpHistogram` so downstream crates never reimplement histogram alignment or diffing.
- **Proofs & verification:**
  - Adapt `metrics_sketch`'s structural, total-mass conservation, and rank-monotonicity proofs to sparse `BucketRun`s (`#![never_panics]`, `#![total]`, `specs/Allows.antt`).
  - Add exact Rust and WebAssembly (WasmGC + LLVM wasm32) tests covering `f64::from_bits(1..=4)` on both signs, zero and smallest positive subnormal thresholds, `merge(empty)` in both orders, scale changes, `sub_delta`, and quantile relative-error checks.
  - Regenerate MIR hashes on Linux with `quest gate snek prove --write --affected metrics_core` and `quest gate snek prove --write --affected metrics_sketch` (and any updated dependent), then verify with `just prove` and `just test`.

## Closes

- [Keep the smallest subnormal observation out of the zero bucket in metrics_sketch](https://github.com/moq-dev/metrics/issues/15)

## Related

- [Rewrite metrics_wire on wire v3 (series-grouped) with proven end-to-end round-trip](/quest/m0/wire-v3-series-grouped-codec.md) - consumes `metrics_core` and unified sparse `ExpHistogram`
- [Revise metrics_query to AST/track v2 on metrics_core and drop Tier-1 regex](/quest/m1/query-v2-and-shared-core.md) - consumes shared `metrics_core` scope and varint primitives
- [Reshape metrics_ring with pooled overflow, string interning, unified histograms, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - deletes duplicate `histogram.rt` and uses `metrics_sketch::ExpHistogram` directly

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
