# [M] Proven base-2 exponential histograms and quantile sketches (metrics_sketch)

## Goal

Ship `rattle/metrics_sketch`: a proven, zero-panic Rattle implementation of base-2 exponential histograms (compatible with OpenTelemetry `ExponentialHistogram` and Prometheus Native Histograms) supporting observation recording, bounded-memory automatic scale downsampling, lossless cross-node merging, cumulative-to-delta differencing, and quantile estimation (`p50`, `p90`, `p99`, `p99.9`).

Non-goals: DDSketch (exponential base-2 aligns directly with OTel + Prometheus Remote Write 2.0 native histograms with zero conversion loss) or fixed classic `le` buckets (adapter maps fixed buckets only at the PRW/Prom boundary in `m3`).

## Plan

- **Representation (`rattle/metrics_sketch/src/exp.rt`):**
  - Base `2^(2^-scale)` buckets (`scale` in `[-4, 20]`, bounded bucket count e.g. default max 160 buckets per sign, zero threshold + `zero_count`, `count: u64`, `sum: FiniteF64`, `min`/`max`).
  - Dense ring/slice storage (`offset: i32`, `buckets: Vec<u64>`) with `try_reserve_exact` so a hostile or wide-range stream automatically downscales (`scale -= 1`, pairwise bucket merge) instead of allocating past its cap.
- **Core operations:**
  - `observe(value: FiniteF64, weight: u64)` — supports both count-weighted latency observations and byte-weighted timeliness histograms (matching `moq-net`'s byte-weighted egress lag/drift histograms).
  - `merge(&mut self, other: &Self)` — aligns scales downward to `min(self.scale, other.scale)` and sums buckets, zero count, count, sum, and min/max without overflow (saturating or widening cleanly as proven).
  - `sub_delta(&self, prev: &Self) -> Result<Self>` — computes an interval histogram between two cumulative snapshots (failing cleanly on reset/underflow so callers treat it as a fresh `start_time`).
  - `quantile(q: FiniteF64) -> Option<FiniteF64>` — log-linear interpolation within the target exponential bucket.
- **Proofs & verification:**
  - Prove `#![never_panics]`, bounded bucket count invariant across arbitrary `observe`/`downscale`/`merge` sequences, count conservation (`sum(buckets) + zero_count == count`), and monotonicity of quantile lookups.
  - Differential test against reference OTel/Prometheus exponential histogram bucket index formulas and verify quantile relative-error bounds across synthetic log-normal, bimodal, and heavy-tail distributions (including `moq-net` lag edges `[50ms..5s]`).

## Required

- [Bootstrap snek/Rattle toolchain, Nix dev shell, and CI queue](/quest/m0/toolchain-and-ci.md) - needs the `snek` workspace and proof runner

## Related

- [Proven Rattle data model and binary columnar wire codec (metrics_wire)](/quest/m0/data-model-and-wire.md) - encodes `ExpHistogram` payloads on the wire
- [Incremental materialized views for 1-second live tracks (metrics_live)](/quest/m1/incremental-views.md) - merges histograms across nodes in O(1) per sample

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
