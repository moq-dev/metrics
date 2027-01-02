# [S] Charge only per-point wire budget on repeated Prometheus series samples

## Goal

Fix `metrics_prom::Collector::push_series` (`rattle/metrics_prom/src/collect.rt:117, 213-220`) so repeated samples of the active series charge only their incremental per-point wire budget (derived from `metrics_wire`'s `DecodeBudget`, mirroring `metrics_otlp`'s `Cost::reuse`) instead of re-charging the full `series_bytes` metadata (up to 18–36 KiB of labels) on every point.

Non-goals: mounting additional HTTP ingest routes ([Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md)) or raising `MAX_DECODED_BYTES` / `MAX_BATCH_SAMPLES`.

## Plan

Decided 2027-01-02 (`Orchestrator:`, `claude-opus-5-6` advice):
- ✅ **Keep this fix in its own `[S]` quest sequenced after PR `#196` (`ingest-adapters.md`), deriving the repeated-point charge from `DecodeBudget`:** Folding this into `ingest-adapters.md` risks dropping the finding if `#196` retires that quest, and `metrics_prom` shares no code with `metrics_live`. Deriving the repeated-point charge directly from `metrics_wire`'s `DecodeBudget` guarantees batches never exceed `MAX_DECODED_BYTES` on decode while stopping valid multi-sample wide-label PRW2 series from splitting early and tripping `PromError::Limit` (rejected: leaving `prev.bytes` re-charging in place; bundling with `metrics_live` histogram work).

- **1. Reproduce & fix `Collector::push_series` (`rattle/metrics_prom/src/collect.rt:117, 213-220`):**
  - Add a failing regression test first: a single PRW2 `TimeSeries` (and consecutive Prometheus text samples) with wide labels (e.g., 64 × 256 B labels) and 1,000 float samples under `max_batches = 8`. Today `Collector` charges `1000 * ~36 KiB ≈ 36 MiB`, splits across `> 8` batches, and fails with `PromError::Limit` even though the decoded batch is ~100 KiB (`< 5%` of `MAX_DECODED_BYTES = 2 MiB`).
  - On the `if let Some(prev) = *group` fast path in `Collector::push_series`, charge only the incremental per-point wire budget (matching `metrics_wire::codec`'s `DecodeBudget` charge for a point of `kind` plus `histogram_bytes(&value)`) instead of `prev.bytes`, and remove the unused `bytes` field from `Group`.
  - Verify the encoded batch always decodes within `metrics_wire::model::MAX_DECODED_BYTES` across all `SeriesKind`s (counters, gauges, native histograms, and `EndOfSeries` markers), including OOM refusal sweeps and wasm32 parity.
- **2. Verification:**
  - Regenerate affected MIR (`snek prove --write --affected metrics_prom`), upload missing packages (`snek upload`), and pass `nix develop --command just ci`.

## Related

- [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) - coordinates on `rattle/metrics_prom/src/collect.rt` (PR `#196`)

## Hosts

- linux - Rattle proving, MIR regeneration, and contract/parity tests run on Linux
