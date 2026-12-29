# [S] Make metrics_sketch fail-closed with typed errors, bounds, and extrema checks

## Goal

Eliminate silent parameter clamping, undifferentiated `bool`/`Option` failure returns (which prevent `metrics_ring` from distinguishing cumulative histogram resets from OOM/overflow refusals), and unvalidated `min`/`max`/`sum` extrema in `rattle/metrics_sketch::ExpHistogram` before `metrics_ring` deletes `histogram.rt`, while updating the already-landed `metrics_wire` codec and proofs that embed `ExpHistogram`.

Non-goals: changing the base-2 exponential bucket formula or sparse `BucketRun` representation, or performing the `metrics_ring` reshape itself (`/quest/m1/ring-reshape-and-live-hooks.md`).

## Plan

Decided 2026-12-28 (afk, /quest-afk):
- ✅ **Validated `Scale` (`-4..=20`) and `BucketLimit` (`1..=160`) newtypes instead of silent clamping:** `ExpHistogram::new(25, 0)` and `bucket_index`/`zero_boundary` currently clamp out-of-range inputs silently while `from_runs` and `downscale` reject them. Validated value types make out-of-range scales and zero/oversized capacities unrepresentable across every `metrics_sketch` entry point (alternatives: keep silent clamping in `new`; validate only inside `new` while leaving `bucket_index` clamping).
- ✅ **Structured `SketchError` distinguishing `Reset` from `Overflow`/`Full`/`Allocation`:** `ExpHistogram::sub_delta -> Option<ExpHistogram>` currently collapses bucket underflow (a genuine cumulative counter reset) with float sum overflow, capacity exhaustion, and allocation failure into `None`. When `metrics_ring` deletes `histogram.rt` and calls `metrics_sketch::ExpHistogram::sub_delta`, failing to separate `SketchError::Reset` from `SketchError::Overflow | Full | Allocation` would risk misclassifying OOM/overflow as a lifetime-spike reset or silently dropping legitimate resets (alternatives: keep `Option`/`bool` and require callers to re-check counts externally; return a two-variant `Reset | Failed` enum only on `sub_delta`).
- ✅ **Paired `Bounds { min, max }` with bucket-envelope validation in `from_runs`:** `from_runs` currently accepts `count_total == 0` with non-zero `sum`/`min`/`max`, half-specified `(Some(min), None)`, and arbitrary `min`/`max` outside the populated bucket range (which hijacks `quantile()` clamping). Validating paired `Option<Bounds>` against the populated bucket envelope makes forged extrema unrepresentable at import and wire decode (alternatives: validate only `min <= max`; drop `min`/`max` clamping in `quantile`).

- **Validated configuration & threshold types (`rattle/metrics_sketch/src/mapping.rt`, `exp.rt`):**
  - Introduce `Scale` (`Scale::new(i8) -> Result<Scale, SketchError>`, invariant `MIN_SCALE <= scale <= MAX_SCALE`) and `BucketLimit` (`BucketLimit::new(u16) -> Result<BucketLimit, SketchError>`, invariant `1 <= cap <= MAX_BUCKETS`), taking `Scale` in `bucket_index` and `zero_boundary` so invalid scales cannot be passed.
  - Store `zero_threshold: metrics_core::NonNegativeFinite` (eliminating negative thresholds and `-0.0 != +0.0` bitwise mismatches in `aligned`/`wider`), and take `NonNegativeFinite` in `fold_zero`, `from_runs`, and `zero_boundary`.
  - Keep `ExpHistogram::new(scale: Scale, max_buckets: BucketLimit) -> ExpHistogram` infallible once validated types are constructed (or provide a fallible convenience wrapper for bindings).
- **Typed `SketchError` across all fallible operations (`rattle/metrics_sketch/src/exp.rt`):**
  - Define `SketchError { InvalidScale, InvalidCapacity, InvalidThreshold, InvalidBounds, InvalidRuns, InvalidQuantile, Reset, Overflow, Full, Allocation }`.
  - Return `Result<(), SketchError>` from `observe`, `merge`, `downscale`, and `fold_zero` (leaving `self` untouched on any `Err`), `Result<ExpHistogram, SketchError>` from `from_runs` and `sub_delta`, and `Result<Finite, SketchError>` (or `Option` only for empty histogram + `SketchError::InvalidQuantile` for `q` outside `[0, 1]`) from `quantile`.
  - In `sub_delta`: return `Err(SketchError::Reset)` strictly when `previous.count_total > self.count_total`, `previous.zero_count > self.zero_count`, or any aligned zero/sign bucket underflows; return `Err(SketchError::Overflow)` on non-finite sum difference, `Err(SketchError::Full)` on capacity exhaustion, and `Err(SketchError::Allocation)` on OOM.
- **Extrema & empty-histogram consistency in `from_runs` (`rattle/metrics_sketch/src/exp.rt`):**
  - Replace separate `(min: Option<Finite>, max: Option<Finite>)` with `bounds: Option<Bounds>` where `Bounds::new(min: Finite, max: Finite) -> Result<Bounds, SketchError>` enforces `min <= max`.
  - When `count_total == 0`, require `bounds.is_none()` and `sum.get() == 0.0` (canonicalized `+0.0`).
  - When `bounds == Some(Bounds { min, max })` (and `count_total > 0`), validate the exact bucket envelope preserved across `observe`, `merge`, `downscale`, and straddling `fold_zero`:
    - If `positive` is non-empty: `max > 0.0` and `bucket_index(max, scale) == positive.last().offset`; else if `zero_count > 0`: `max <= zero_threshold` and `max >= -zero_threshold` (unconditionally whenever `zero_count > 0`, even if `negative` is non-empty, since at least one observation fell in the zero bucket); else: `max < 0.0` and `bucket_index(max, scale) == negative.first().offset`.
    - Mirror symmetrically for `min`: if `negative` is non-empty: `min < 0.0` and `bucket_index(min, scale) == negative.last().offset`; else if `zero_count > 0`: `min >= -zero_threshold` and `min <= zero_threshold` (unconditionally whenever `zero_count > 0`); else: `min > 0.0` and `bucket_index(min, scale) == positive.first().offset`.
- **Dependent updates & verification:**
  - Update `metrics_ring` call sites and its histogram adapter while `histogram.rt` remains, then remove that adapter in the reshape. Preserve its one-part-per-billion zero-edge tolerance by keeping it in the ring adapter. Drop optional bounds if a tolerated fold moves an extremum outside the new envelope. Test this with populated bounds. Keep the receiver bucket capacity explicit so a sender `max_buckets` cannot silently change the ring overflow policy.
  - Update the already-landed `metrics_wire` call sites (`from_owned_runs`, `is_importable`, and the `Importable` proof) to use `Bounds`, and include codec/proof, Rust, WasmGC, and LLVM wasm32 coverage for round-trip rejection of invalid bounds.
  - Preserve all proven MIR invariants (`#![never_panics]`, `#![total]`, `specs/Allows.antt`, bucket layout, exact count conservation, monotone rank lookup) and prove receiver immutability on `Err(_)`.
  - Regenerate MIR hashes with `quest gate snek prove --write --affected metrics_sketch`, update `rattle/metrics_sketch/README.md`, and test `SketchError::Reset` vs `Overflow`/`Full`/`Allocation`, invalid scale/capacity rejection, and forged `min`/`max`/`sum` rejection across Rust (`tests/sketch.rs`), WasmGC, and LLVM wasm32 (`tests/sketch.mjs`).

## Required

- [Add typed auth, range, and quality primitives to metrics_core](/quest/m0/core-auth-and-range-primitives.md) - supplies `NonNegativeFinite`

## Related

- [Enforce typed series groups, non-negative counters, and strict schema in metrics_wire](/quest/m0/wire-typed-series-and-strict-schema.md) - embeds `ExpHistogram` with validated `Bounds`, `Scale`, and `NonNegativeFinite`
- [Reshape metrics_ring with pooled overflow, string interning, unified histograms, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - relies on `SketchError::Reset` vs `Overflow`/`Allocation` when deleting `histogram.rt`
- [Immutable columnar block codec and per-block bitmap postings (metrics_block)](/quest/m2/block-codec-and-index.md) - encodes and decodes validated sparse `ExpHistogram`s

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
