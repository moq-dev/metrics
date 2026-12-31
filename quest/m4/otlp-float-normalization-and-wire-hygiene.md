# [S] Normalize OTLP numbers to float, preserve CoreError in Principal, and prune dead wire lemmas

## Goal

Eliminate OTLP dynamic int↔float counter double-counting (`#77`) at the edge adapter without weakening native wire/ring/block typing or churning `metrics_ring`'s 15k-line proof tower, stop swallowing `CoreError` in `metrics_otlp::Principal`, and delete the dead unimported `rattle/metrics_wire/lemmas/*` files left behind after PRs `#53` and `#85`.

Non-goals: widening integer streams to float inside `metrics_ring` or `metrics_block` (native MoQ emitters keep exact 64-bit integer counters), translating OTLP explicit-bucket histograms (`/quest/m4/otlp-explicit-histograms.md`), or reverting PR `#86`'s `metrics_promql` sliding-window histogram cache.

## Plan

Decided 2026-12-30 (maintainer, `/quest-plan`):
- ✅ **Normalize OTLP `NumberDataPoint` values to float in `metrics_otlp` (`#77`) and fold post-`#85` Linux-MIR hygiene into one `[S]` `m4` quest:** Quarantining OTLP's dynamic numeric typing in the edge adapter matches `metrics_prom` (which already emits `CumulativeCounterFloat`/`GaugeFloat`) and keeps `metrics_wire`, `metrics_ring`, and `metrics_block` strictly typed with zero proof churn (rejected: widening int→float inside `metrics_ring`/`metrics_block`; deferring `#77`; reverting `#86`).

- **OTLP numeric float normalization (`rattle/metrics_otlp/src/export.rt`):**
  - In `Point::value` (`export.rt`), convert `Number::Integer(value)` to `f64` and emit `SeriesKind::GaugeFloat` / `SampleValue::Gauge(GaugeValue::Float(_))` for gauges and `SeriesKind::DeltaCounterFloat` / `SeriesKind::CumulativeCounterFloat` + `SampleValue::Counter(CounterValue::Float(_))` for monotonic sums, matching `metrics_prom`.
  - Keep checking `value < 0` on integer counter points before conversion so negative integer counters continue to drop under `Reason::NegativeCounter` (and `invalid_value_dropped()`).
  - Document in `rattle/metrics_otlp/README.md` that OTLP numbers normalize to binary64 floats at the edge (matching Prometheus/PromQL, exact up to `2^53`), while native MoQ `metrics_wire` emitters retain exact 64-bit integer counters.
- **Preserve `CoreError` on `Principal` (`rattle/metrics_otlp/src/principal.rt`):**
  - Change `Principal::scoped` and `Principal::root` (and `Principal::new` as needed) to return `Result<Principal, OtlpError>` instead of `Option<Principal>`, mapping `CoreError::Allocation` → `OtlpError::Allocation`, invalid grant/scope syntax → `OtlpError::InvalidScope`, and grant/role violations → `OtlpError::Unauthorized` instead of collapsing OOM and malformed inputs via `.ok()?`.
  - Update `rattle/metrics_otlp/src/cases.rt`, `rattle/metrics_otlp/specs/Allows.antt`, and Rust/wasm32 bindings tests so allocation refusal sweeps assert `Err(OtlpError::Allocation)` distinctly from invalid/unauthorized principals.
- **Prune dead `metrics_wire` lemmas (`rattle/metrics_wire/`):**
  - Delete unimported `rattle/metrics_wire/lemmas/{Keys,Lists,Signed,Varints}.antt` and `rattle/metrics_wire/specs/Lemmas.antt`, removing `pub mod Lemmas` from `rattle/metrics_wire/specs/Lib.antt` (canonical varint/signed lemmas now live in `rattle/metrics_core/specs/Lemmas/`).
- **Verification:**
  - Add a test feeding an OTLP cumulative stream that alternates `as_int(10)` and `as_double(12.5)` (and gauges alternating `0` and `0.5`) through `metrics_otlp` into `metrics_ring::HotRing`, verifying a single series and total `12.5` (no double-counting).
  - Update `tests/metrics_otlp.rs`, `tests/metrics_otlp.mjs`, and `rattle/metrics_otlp/mir/cases.txt`.
  - Regenerate and publish MIR for affected crates (`nix develop --command quest gate snek prove --write --affected metrics_wire metrics_otlp`, `quest gate snek upload`) and pass `nix develop --command just ci --all`.

## Closes

- [metrics_ring counts a cumulative counter twice when it changes from integer to float](https://github.com/moq-dev/metrics/issues/77)

## Related

- [Translate OTLP explicit-bucket Histograms into classic counter series (metrics_otlp)](/quest/m4/otlp-explicit-histograms.md) - builds on the float-normalized `metrics_otlp` decoder and typed `Principal` API
- [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) - mounts `metrics_otlp` on HTTP

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux
