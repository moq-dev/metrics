# [M] Proven Rattle data model and binary columnar wire codec (metrics_wire)

## Goal

Ship `rattle/metrics_wire`: the proven, zero-panic Rattle core defining the canonical metrics and structured-events schema (`Scope`, `Labels`, `Counter`, `Gauge`, `ExpHistogram`, `Event`, `Temporality`) and a compact binary columnar batch codec that round-trips cleanly, rejects hostile or unbounded inputs without panicking or aborting on OOM, and compiles via `mir2rs` and `snek js` for both Rust and browsers.

Non-goals: exponential histogram math/merging (owned by `/quest/m0/histogram-and-sketches.md`), network framing (`kixel-net` `PUBLISH`), or on-disk storage blocks (`/quest/m2/block-codec-and-index.md`).

## Plan

- **Canonical schema (`rattle/metrics_wire/src/model.rt`):**
  - `Scope`: normalized MoQ path prefix (`kixel-net` path rules, segment-clean, bounded byte length, no `.`/`..` traversal) so every metric and event inherits MoQ path-based tenancy and authorization.
  - `Labels`: sorted, deduplicated `(key, value)` pairs with strict hard caps (max label pairs per series, max key/value bytes, UTF-8 without control characters) so label canonicalization is deterministic and hash-stable.
  - `Temporality`: `Cumulative { start_ms: u64 }` (default for reliable counters/histograms, making restarts explicit and eliminating multi-node grace/epoch heuristics) or `Delta { window_ms: u64 }` (opt-in for ephemeral emitters).
  - `Instrument`:
    - `CounterInt(u64)` (exact byte/frame/packet/request counts without `f64` precision loss past 2^53) and `CounterFloat(FiniteF64)`
    - `GaugeInt(i64)` and `GaugeFloat(FiniteF64)` (explicitly rejecting `NaN` / `±Inf` via `MaybeNan<f64>` boundary checks)
    - `ExpHistogram(EncodedExpHistogram)` (scale, count, sum, zero_count, positive/negative sparse bucket runs)
  - `Event`: structured timestamped event/outcome `(ts_ms, scope, kind, labels, fields)` with bounded payload size so `moq-stats` session outcomes and future structured logs ride the same wire batch.
- **Compact binary columnar batch codec (`rattle/metrics_wire/src/codec.rt`):**
  - Per-batch string dictionary (interns repeated scopes, metric names, label keys, and label values once per batch, matching OTel Arrow's 50–80% wire reduction over Protobuf).
  - Columnar sample layout: varint/delta-of-delta timestamps, varint-delta integer counters, Gorilla XOR floats, and run-length/varint histogram buckets.
  - Explicit framing version header + hard decode budgets (max dictionary entries, max samples, max events, max decoded bytes) using `try_reserve_exact` / `try_push` so untrusted network frames never abort on OOM.
- **Proofs & verification:**
  - Prove `#![never_panics]`, bounds safety, termination on arbitrary hostile byte slices, and `decode(encode(batch)) == Ok(batch)` for valid canonical batches in Rattle.
  - Verify `mir2rs` Rust output and `mir2llvm -> wasm32` browser output against recorded interpreter cases plus random fuzz corpora.

## Required

- [Bootstrap snek/Rattle toolchain, Nix dev shell, and CI queue](/quest/m0/toolchain-and-ci.md) - needs the `snek` workspace and proof runner

## Related

- [Proven base-2 exponential histograms and quantile sketches (metrics_sketch)](/quest/m0/histogram-and-sketches.md) - shares the wire representation of `ExpHistogram`
- [Proven hot ring and per-prefix cardinality bounds (metrics_ring)](/quest/m1/hot-ring-and-cardinality.md) - primary consumer of decoded batches

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
