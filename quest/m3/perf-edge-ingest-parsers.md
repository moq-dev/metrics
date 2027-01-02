# [S] Make PRW 2.0, Prometheus text, and OTLP edge ingest parsers single-pass and low-alloc

## Goal

Eliminate multi-pass scanning, redundant `String`/label cloning, and the OTLP/JSON padded-varint transcode trap in `rattle/metrics_prom` and `rattle/metrics_otlp` so edge ingest adapters run near memory/parse bandwidth limits (**≥ 200–400 MB/s per core** on x86-64) instead of burning CPU before samples even reach `metrics_ring`.

Non-goals: weakening input validation, scope/grant authorization checks, request byte/point DoS bounds, or mounting the HTTP routes (tracked in [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md)).

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` full hot-path physics suite):
- ✅ **Eliminate multi-pass rescans and intermediate OTLP/JSON protobuf transcoding rather than adding ingest worker threads as a crutch:** Today Prometheus text parses every line and allocates every series' labels twice just to look for `_created` lines (`rattle/metrics_prom/src/text.rt:24-37, 296-331`), PRW2 runs 2 passes over the whole payload + 2 passes per `TimeSeries` and deep-clones every label per sample (`prw2.rt:126-224`, `auth.rt:162-212`), and OTLP/JSON transcodes up to 4 MiB JSON into an 8 MiB protobuf with 4-byte non-canonical padded varints that deliberately fail `get_varint`'s fast path on every single length field (`rattle/metrics_otlp/src/json.rt:355-369`, `proto.rt:45-56`). Fixing the parsers directly yields multi-× single-core throughput and lower memory traffic (rejected: keeping multi-pass parsers and throwing more HTTP workers at ingest).

- **1. Single-pass `metrics_prom` PRW2 & Prometheus/OpenMetrics text (`rattle/metrics_prom/src/`):**
  - **Prometheus text (`text.rt:24-37, 296-331`):** Replace the unconditional full-file Pass 1 (`read_created` parsing every metric name and label set) with a fast pre-check or lightweight line scan that only parses lines whose metric name ends with `_created` (zero allocations on standard scrapes without `_created` lines!).
  - **PRW2 (`prw2.rt:24-49, 126-224`, `auth.rt:162-212`):** Avoid cloning `Scope` per series when using `default_scope`, clone/prepare `Labels` once per `TimeSeries` instead of deep-cloning every `(key, value)` `String` on every sample (`Prepared::labels()`), replace byte-by-byte `fixed64` shifting with `u64::from_le_bytes`, and use the fast varint path (`metrics_core::varint`).
  - **Batch packing (`collect.rt:196-260`):** Track active batch dictionary entries accurately instead of comparing only against the immediately preceding `SeriesGroup` (preventing premature batch splitting on interleaved series).
- **2. Eliminate OTLP/JSON padded-varint trap & multi-pass DataPoint scans (`rattle/metrics_otlp/src/`):**
  - **OTLP/JSON (`json.rt`, `export.rt:174-179`, `proto.rt:45-56`):** Either decode OTLP/JSON directly into canonical internal metrics/points (eliminating the 8 MiB intermediate protobuf allocation + 2nd full parse) OR write canonical minimal varints / fast-path unescaped JSON slices (`unescape`, `json.rt:562-606`) without scanning every string and float twice.
  - **OTLP Protobuf (`export.rt:715-1054`, `histogram.rt:72-119`, `proto.rt:71-73`, `label.rt:24-35`):**
    - Fuse multi-pass scans of `ResourceMetrics`, `ScopeMetrics`, `InstrumentationScope`, `DataPoint`, and `ExponentialHistogram` `Buckets` (eliminating 2–4 passes per message and avoiding moving `positive`/`negative` before bounds validation so failed bounds never re-decode raw bytes).
    - Replace byte-by-byte `Fixed64` loops with `u64::from_le_bytes` and replace the 20-division `label::push_digits` loop (`label.rt:24-35`) with fast stack formatting.
    - Reuse resource/library label slices across points instead of re-allocating temporary `String`s and re-sorting resource+library labels into every point (`point_labels`, `export.rt:682-705`), and avoid 163× deep-cloning all base labels during `explicit_point` expansion (`export.rt:847-859, 888-996`).
- **3. Verification & physics hillclimb:**
  - Add a frozen `just bench-ingest` harness measuring MB/s and samples/s across PRW2, Prometheus/OpenMetrics text, OTLP protobuf, and OTLP JSON against memory-bandwidth limits (≥ 5 alternating A/B trials via `quest gate`, reverting non-wins). Any Rust benchmark harness added here is tracked for native-Rattle porting in [Rewrite benchmarks in native Rattle](/quest/m5/native-rattle-benchmarks.md).
  - Preserve every `metrics_prom` and `metrics_otlp` formal proof, OOM refusal sweep, heap-limit fuzz test, and wasm32 parity in `tests/metrics_{prom,otlp}.{rs,mjs}`; regenerate and publish MIR and pass `nix develop --command just ci`.

## Related

- [Pack Tier-1 ring memory and eliminate hot-path ingest and wire overhead](/quest/m3/perf-ring-and-wire.md) - speeds up `Batch::push_sample` and `metrics_core::varint` called by both edge parsers
- [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) - mounts these parsers onto `moq-metrics` HTTP ingest routes

## Hosts

- linux - Rattle proving, MIR regeneration, and benchmark hillclimbing require Linux
