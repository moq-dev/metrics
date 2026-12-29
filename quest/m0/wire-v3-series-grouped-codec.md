# [M] Rewrite metrics_wire on wire v3 (series-grouped) with proven end-to-end round-trip

## Goal

Rewrite `rattle/metrics_wire` onto wire format v3 — series-grouped columnar framing built on `metrics_core` and unified sparse `metrics_sketch::ExpHistogram`, with O(N) dictionary interning, `wrapping_sub` zigzag varints, raw little-endian floats, and a proven end-to-end `Batch::decode(encode(batch)) == Ok(batch)` theorem (modulo `WireError::Allocation`) — replacing the complex v2 row-oriented codec and closing the wire round-trip proof issue.

Non-goals: keeping backward wire compatibility with pre-release v2 frames (no production emitters exist yet), or adding `zstd` compression inside `metrics_wire` (compression stays at the transport / Tier 2 block layer).

## Plan

- **Shared model cleanup (`rattle/metrics_wire/src/model.rt`):**
  - Depend on `metrics_core` and `metrics_sketch`, deleting duplicated `Scope`, `valid_text`, `Finite`, and `ExpHistogram` definitions from `metrics_wire`.
  - Align histogram run offsets to `metrics_sketch`'s representable `f64` bucket index domain (dropping arbitrary `i32::MIN`/`i32::MAX` test vectors).
- **Wire v3 series-grouped codec (`rattle/metrics_wire/src/codec.rt`):**
  - Bump wire header version from `2` to `3` (`MW01` + version `3` + `run_id` + `batch_id`).
  - Build the per-batch string dictionary in a single O(N) pass (seeded open-addressing index or sort-and-dedup) and pass an immutable `&Dictionary` during frame emission, eliminating the O(N²) linear scan in `Dictionary::intern` and making dictionary lookup invariance trivial to prove.
  - Group samples by series descriptor `(scope, name, labels, temporality, value_kind)` into `SeriesGroup`s so repeated ticks for one series emit metadata once and run timestamp/counter deltas over homogeneous same-series points:
    - Timestamps: base `u64` varint + signed zigzag varints over `wrapping_sub` delta (or delta-of-delta), eliminating the 3-byte `[mode][sign][varint]` encoding and the `Clock` sign/magnitude state machine.
    - Integer counters: base `u64` varint + reset-safe delta varint within each series.
    - Floats (`GaugeFloat` / `CounterFloat`): raw 8-byte little-endian `f64` bits (dropping byte-aligned fake-Gorilla XOR across heterogeneous rows; transport/Tier 2 `zstd` and Tier 2 bit-packed Gorilla handle compression where series are long).
    - Histograms: sparse `BucketRun` delta-offset varints directly from `metrics_sketch::ExpHistogram`.
    - Structured `Event`s: dictionary-indexed `(scope, kind, labels, field keys)` + inline bounded field values.
  - Replace the duplicated `estimate_decoded_cost` traversal with structural limit-derived bounds (or one shared budget-charging helper) so encode and decode cannot drift.
- **Proofs & verification:**
  - Prove `#![never_panics]`, `#![total]`, `specs/Allows.antt` fallible-allocation freedom, and the full end-to-end left-inverse theorem: whenever `batch.encode() == Ok(bytes)` and `Batch::decode(&bytes)` does not fail with `WireError::Allocation`, `Batch::decode(&bytes) == Ok(batch)` (exact bit-for-bit equality via `Finite(u64)`).
  - Update `rattle/metrics_wire/README.md` (`<!-- proven -->` table) to document v3 and the proven end-to-end round-trip theorem, regenerate `tests/metrics_wire.hex` for v3, and verify cross-target parity across Rust, WasmGC, and LLVM wasm32 plus full-batch encode latency improvements.

## Required

- [Extract metrics_core and unify ExpHistogram into one bit-exact sparse core](/quest/m0/core-and-sparse-histogram.md) - supplies shared `Scope`, `Finite`, canonical varints, and sparse `ExpHistogram`

## Closes

- [Prove that metrics_wire's decode undoes encode](https://github.com/moq-dev/metrics/issues/8)

## Related

- [Immutable columnar block codec and per-block bitmap postings (metrics_block)](/quest/m2/block-codec-and-index.md) - reuses `metrics_core`, sparse `ExpHistogram`, and v3 series-grouped/zigzag primitives
- [Reshape metrics_ring with pooled overflow, string interning, unified histograms, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - ingests v3 `Batch` and unified `ExpHistogram`

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
