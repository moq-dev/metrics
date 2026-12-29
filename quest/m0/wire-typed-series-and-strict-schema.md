# [M] Enforce typed series groups, non-negative counters, and strict schema in metrics_wire

## Goal

Make invalid telemetry schemas unrepresentable at construction and wire decode in `rattle/metrics_wire` (cutting strict wire v4 on top of wire v3 from PR #24 before any production emitter ships): eliminate temporality on gauges, eliminate mixed-kind points inside a `SeriesGroup`, make negative float counters unrepresentable, reject zero `run_id` and `__*` reserved peer label keys, canonicalize `Event` fields, and keep validated struct fields private — preserving the proven end-to-end `Batch::decode(encode(b)) == Ok(b)` round-trip theorem.

Non-goals: preserving backward wire compatibility with pre-release v2/v3 frames, duplicating `metrics_ring` authorization or cardinality policy inside `metrics_wire`, or adding transport compression inside `metrics_wire`.

## Plan

Decided 2026-12-28 (afk, /quest-afk):
- ✅ **Typed `SeriesKind` on `SeriesGroup` (wire v4) instead of untyped `(temporality, SampleValue)`:** Today `MetricSample` forces gauges to carry a dummy `Temporality` (and `metrics_ring` silently ignores `Delta` on gauges, shedding them on overflow), while wire v3's untyped `SeriesGroup` allows mixing `Counter`, `Gauge`, and `Histogram` points under one group key (which `metrics_ring` silently drops as `kind_dropped`). Moving `SeriesKind` onto `SeriesGroup` — with `EndOfSeries` allowed inside any typed group plus an explicit untyped `EndOfSeries` group variant for metadata-less Prometheus `STALE_NAN` markers — makes temporality-on-gauge and mixed-kind groups unrepresentable while dropping per-point value-kind tag bytes on the wire (alternatives: keep untyped `SeriesGroup` and reject mismatches only in `metrics_ring`; disallow untyped `STALE_NAN` markers).
- ✅ **Non-zero `RunId`, `NonNegativeFinite` counters, `__*`-free peer `Labels`, and canonical `Event` fields:** Rejecting `run_id == 0` catches uninitialized zero-default emitters that silently blackhole post-restart batches and events; using `metrics_core::NonNegativeFinite` on `CounterValue::Float` rejects negative counters at construction/decode instead of silently dropping them as `range_dropped` in `metrics_ring`; enforcing `metrics_core::valid_peer_label_key` blocks peers from spoofing internal `__*` keys (while permitting real-world labels `name` and `kind`); and enforcing unique sorted control-free `Event` fields prevents duplicate keys from silently clobbering downstream JSON/query extractors (alternatives: allow negative counters on wire and drop on ingest; allow duplicate/control-char event fields).
- ✅ **Build on wire v3 from PR #24.** Reuse its O(N) series-grouped codec and round-trip proof infrastructure. Gate the ring reshape on v4 so it migrates once. Folding v4 into PR #24 would have delayed the codec.

- **Typed series model (`rattle/metrics_wire/src/model.rt`, `batch.rt`):**
  - Replace `(temporality, SampleValue)` with:
    - `SeriesKind`: `DeltaCounterInt { window_ms: u64 }`, `DeltaCounterFloat { window_ms: u64 }`, `DeltaHistogram { window_ms: u64 }` (all enforcing `window_ms > 0`), `CumulativeCounterInt`, `CumulativeCounterFloat`, `CumulativeHistogram`, `GaugeInt`, `GaugeFloat`, and `UntypedEndOfSeries` (for isolated stale markers without known signal type).
    - Typed per-group point payloads (`SeriesPoints`) matching `SeriesKind` (each point carries `timestamp_ms: u64` and either a typed value matching the group or `EndOfSeries`; cumulative points carry per-point `start_ms: Option<u64>` with `start_ms <= timestamp_ms` so mid-batch process restarts remain in one series group without splitting).
    - Use `metrics_core::NonNegativeFinite` for `CounterValue::Float`, making negative float counters unrepresentable.
    - Embed the hardened `metrics_sketch::ExpHistogram` (with `Scale`, `BucketLimit`, `NonNegativeFinite` `zero_threshold`, and validated `Option<Bounds>`).
  - Add non-zero `RunId` (`RunId::new(u128) -> Result<RunId, WireError>`, rejecting `0`) and require `RunId` in `Batch::new(run_id, batch_id)`.
  - Enforce `metrics_core::valid_peer_label_key` in `Label::new` / `Labels::insert` (rejecting `__*` reserved internal keys while permitting `name`, `kind`, and all other non-control keys). Provide a required collector-internal label constructor (e.g. `Label::new_internal` / `Labels::insert_internal`, not exposed on peer wire decode) so existing `rattle/metrics_ring/src/prefix.rt::build_verified` (`"__other__"`) keeps passing tests until `/quest/m1/ring-reshape-and-live-hooks.md` replaces `"__other__"` with out-of-band `LabelValue::Folded`.
  - Enforce unique, canonically sorted keys (matching `Labels`) and control-character-free values (allowing empty `""` optional values, rejecting `c.is_control()`) on `Event` `fields` via `Event::insert_field` / `Fields`.
  - Keep all validated model struct fields private (read-only accessors only) so callers cannot mutate a validated `SeriesGroup`, `Label`, `Field`, or `Event` into an invalid state after construction.
- **Wire v4 codec, DoS/varint fixes, & proofs (`rattle/metrics_wire/src/codec.rt`, `batch.rt`, `specs/Allows.antt`, `proofs/`):**
  - Bump wire header version byte from `3` to `4` (`MW01` + version `4`), omitting redundant per-point value-kind tags inside typed `SeriesGroup`s and validating `run_id != 0`, non-negative float counters, `__*`-free labels, and canonical sorted event fields on decode under the shared `DecodeBudget`.
  - Reuse `metrics_core::{put_varint, get_varint, zigzag, unzigzag}` in `codec.rt` (deleting the duplicated local varint/zigzag helpers from v3 so non-canonical overlong varints such as `[0x80, 0x00]` are rejected consistently).
  - Reject duplicate dictionary entries in `get_dictionary` and replace the quadratic O(N²) linear `batch::find` scan in `get_groups` and `push_sample` (which currently allows ~43,000× CPU amplification on hostile frames sharing long scopes/names) with O(1)/O(log N) dictionary-ID or indexed uniqueness lookup.
  - Flip `rattle/metrics_wire/specs/Allows.antt` from `("", fallible_allocations)` + enumerated private function names to fail-closed `("", no_more)` with only allocating/dropping paths exempted under `fallible_allocations`.
  - Preserve `#![never_panics]`, `#![total]`, `specs/Allows.antt`, and the proven end-to-end left-inverse theorem (`Batch::decode(encode(batch)) == Ok(batch)` modulo `WireError::Allocation`).
  - If `metrics_ring` has not yet been reshaped, include the minimal compile-and-test-passing update in `metrics_ring` so `just ci` stays green.
  - Regenerate MIR hashes with `quest gate snek prove --write --affected metrics_wire`, update `tests/metrics_wire.hex`, `rattle/metrics_wire/README.md`, and cross-target Rust and wasm32 contract tests covering every newly unrepresentable/rejected case (including overlong varints, duplicate dictionary entries, and worst-case 1,024-group decode latency).

## Required

- [Make metrics_sketch fail-closed with typed errors, bounds, and extrema checks](/quest/m0/sketch-fail-closed-errors-and-bounds.md) - supplies hardened `ExpHistogram` with `Scale`, `BucketLimit`, and validated `Bounds`

## Related

- [Reshape metrics_ring with pooled overflow, string interning, unified histograms, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - ingests typed v4 `SeriesGroup`s directly
- [Immutable columnar block codec and per-block bitmap postings (metrics_block)](/quest/m2/block-codec-and-index.md) - aligns Tier 2 columnar series typing with `SeriesKind`

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
