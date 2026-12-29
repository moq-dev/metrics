# [XS] Remove stranded metrics_sketch quantile/reduction proofs and exp.rt wrappers

## Goal

Prune the incomplete quantile/argument-reduction real-analysis scaffolding left behind by PR #33 (`Quantile.antt`, `Reduction.antt`, unused reduction definitions in `specs/Interpolation.antt`, and the four proof-only helper wrappers in `src/exp.rt`) while keeping the already-proved `Bucket`/`Magnitude`/`Accuracy`/`Scaling` certificates and the 4-line `two_to` `MAX_FINITE` overflow guard and regression tests, and align `rattle/metrics_sketch/README.md`.

Non-goals: proving end-to-end Dedekind-real `bucket_value_at`/`quantile` accuracy bounds (explicitly dropped on 2026-12-29), reverting the `Bucket`/`Magnitude`/`Accuracy`/`Scaling` proofs, or changing public `ExpHistogram` signatures.

## Plan

- **Remove stranded `.antt` modules (`rattle/metrics_sketch/`):**
  - Delete `rattle/metrics_sketch/proofs/Quantile.antt` and `rattle/metrics_sketch/proofs/Reduction.antt`, and drop their module declarations from `rattle/metrics_sketch/proofs/Lib.antt`.
  - Remove the unused argument-reduction and quantile definitions (`clamped`, `fine`, `coarse`, `interpolate`, `midpoint`, `rank`, and any now-unused imports) from `rattle/metrics_sketch/specs/Interpolation.antt` and `rattle/metrics_sketch/specs/Lib.antt`, preserving `horner`, `fractional`, `power`, `clamp`, and `two` used by `Polynomial.antt`, `Accuracy.antt`, `Power.antt`, and `Scaling.antt`.
  - Keep `MappingReal.antt`, `FixedPoint.antt`, `Refine.antt`, `Edges.antt`, `Bucket.antt`, `Coarse.antt`, `Magnitude.antt`, `Polynomial.antt`, `Accuracy.antt`, `Power.antt`, and `Scaling.antt` intact.
- **Simplify `src/exp.rt` and `src/mapping.rt`:**
  - Remove the stranded `ensures` wrappers in `rattle/metrics_sketch/src/exp.rt` (`selected_estimate`, `clamp_extrema`, `rank_of`, and `midpoint`'s unused `specs.midpoint` postcondition) and `specs.interpolate`/`specs.clamped` postconditions on `bucket_value_at`/`clamp_fraction` in `rattle/metrics_sketch/src/mapping.rt`, respecting the fail-closed `Bounds`/`SketchError` API landed by `/quest/m0/sketch-fail-closed-errors-and-bounds.md`.
  - Keep the 4-line `two_to` `MAX_FINITE` top-binade guard in `src/mapping.rt` and its regression tests in `tests/sketch.rs` and `tests/sketch.mjs`.
- **Docs & verification:**
  - Update `rattle/metrics_sketch/README.md`'s `<!-- proven -->` table to remove references to `Reduction.antt` and `Quantile.antt`, keeping exact bucket mapping (`MappingReal`/`Bucket`/`Magnitude`) and `fractional_two`/`two_to` bounds as **Proven** and end-to-end `bucket_value_at`/`quantile` accuracy and real overflow cutoff as **Tested**.
  - Regenerate and publish MIR hashes (`quest gate snek prove --write --affected metrics_sketch`, `snek upload`) and pass `just ci`.

## Required

- [Make metrics_sketch fail-closed with typed errors, bounds, and extrema checks](/quest/m0/sketch-fail-closed-errors-and-bounds.md) - runs after PR #40 lands to avoid conflicting on `mapping.rt` and `exp.rt`

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
