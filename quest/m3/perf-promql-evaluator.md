# [M] Replace O(S^2) PromQL index and per-step cloning with columnar sliding-window evaluation

## Goal

Fix the algorithmic bottlenecks in `rattle/metrics_promql` (and `rattle/metrics_server/src/promql.rt`) that currently force cramped Grafana-breaking caps (`MAX_SERIES = 1,024`, `MAX_POINTS = 65,536`, `MAX_OUTPUT = 65,536`):
- Eliminate `O(S²)` sorted-`Vec` `Index` insertions, `O(T × S × W)` full-window rescans on range queries, per-step deep-cloning of all series labels into flat `steps × series` vectors, and 16.4 KB stack zero-initializations on every regex match.
- Achieve **≥ 10×–50× speedup** and **≥ 10× lower peak RAM** on Grafana-scale range panels (e.g., 10,000 input series × 1 h @ 15 s step = 240 steps for aggregated panels such as `sum by (region) (rate(...[5m]))`, joins, regex matchers, and `histogram_quantile`, plus an ungrouped 500-series × 240-step panel that fits cleanly within `MAX_ANSWER = 64 MiB`).
- Once the `O(S²)` and label-cloning root causes are eliminated and byte-budget accounting is enforced, give `MAX_WORK` its own explicit independent constant (decoupled from `MAX_SERIES` / `MAX_POINTS`, `eval.rt:15-18`) and replace the `1,024` series / `65,536` points / `65,536` output crutches with byte-budgeted limits while keeping genuine DoS guards (`MAX_WORK`, `MAX_ANSWER = 64 MiB`, `MAX_QUERY_BYTES = 16 KiB`, `MAX_NFA_STATES = 512`, `MAX_MATCH_STEPS = 16,384`).

Non-goals: weakening PromQL correctness against `promtool test rules` (`tests/metrics_promql.yml`), weakening grant/scope confinement proofs, or removing hostile-query work/memory ceilings.

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-plan` full hot-path physics suite; `Orchestrator:`, fix `O(S²)` + label cloning and enforce byte-budgeted admission BEFORE lifting static PromQL caps):
- ✅ **Make range evaluation columnar/matrix-native (storing each series' labels ONCE, not per step) and replace `Index` with an O(1) hash table:** Today `evaluate_range` (`rattle/metrics_promql/src/eval.rt:820-859`) calls `instant()` from scratch per step and clones every `(String, String)` label of every series into a flat `Vector` of `steps × series` `Sample`s (`vector.rt:86`), burning tens of MB on duplicate label strings, while `Index::insert` (`index.rt:71-80`) shifts a sorted `Vec` (`O(S²)`) and allocates a concatenated heap `String` key per lookup. Fixing both data structures removes the entire reason `MAX_SERIES = 1,024` and `MAX_OUTPUT = 65,536` existed (rejected: raising caps without fixing `O(S²)` and label cloning; caching PromQL responses).

- **1. O(1) hash-indexed `Index` with zero-alloc slice keying (`rattle/metrics_promql/src/index.rt`):**
  - Replace `Index`'s sorted `Vec<Entry>` + `try_insert` shift (`index.rt:14-108`) with an open-addressed SipHash-1-3 hash table (power-of-two capacity, fallible allocation) hashing canonical label slices directly with zero per-lookup concatenated heap `String` allocation (`index::key`, lines 28–43).
  - Replace linear `Labels::get` (`vector.rt:31-34`) with binary search over sorted `pairs`, and replace `O(S × k)` linear `topk` insertion (`vector.rt:502-507`) with an `O(S log k)` binary heap.
- **2. Columnar matrix-native `evaluate_range` (`rattle/metrics_promql/src/{eval,vector}.rt`, `rattle/metrics_server/src/{promql,prom_json}.rt`):**
  - Return range results as a columnar `Matrix` (`Vec<MatrixSeries { labels, samples: Vec<(u64, Value)> }>`) storing each series' labels **once** rather than cloning every label `String` at every step into a flat `Vector`.
  - Stream `prom_json::result` directly from `Matrix` (eliminating the redundant grouping/label-re-scan step in JSON output) and avoid eagerly restoring every `ExpHistogram` in `metrics_server/src/promql.rt:57-90` until needed.
- **3. `O(S × (P + T))` incremental sliding-window range evaluation (`rattle/metrics_promql/src/eval.rt`):**
  - Replace per-step `recent_bounds` binary searches + double linear scans (`eval.rt:301-376, 595-687`) with incremental sliding windows across steps while preserving bit-exact equality with repeated `evaluate_instant`:
    - Use monotonic deques for `min_over_time` / `max_over_time`, two-pointer tracking for `last_over_time`, `delta`, `idelta`, `irate`, and `count_over_time`, and prefix sums **only** for exact counts and exact integer sums (never floating-point sums, where `(1e16 + 1 + 1) - 1e16 == 0 != 2`).
    - For floating-point `rate`, `increase`, `sum_over_time`, and `avg_over_time`, use a bounded two-stack sliding-window accumulator (preserving exact left-to-right `f64` addition semantics, or an exact accumulator where bit-identical) verified bit-exact against `evaluate_instant` on adversarial float sequences like `[1e16, 1.0, 1.0]`.
  - Maintain incremental running `sum` inside the histogram `RangeCache` (`eval.rt:454-592`) via its two-stack queue so `cached_window` preserves exact left-to-right finite sum and overflow behavior without re-scanning `exact_histogram_sum(points)` (`eval.rt:575`) linearly on every step, and minimize `copy_histogram` clones.
- **4. Fast Thompson NFA regex & `metrics_query` glob matching (`rattle/metrics_promql/src/regex.rt`, `rattle/metrics_query/src/ast.rt`):**
  - Reuse a single scratch `Frontier` pair (using generation stamps instead of zeroing 16,400 bytes of stack arrays per call, `regex.rt:183-185, 234-247`) across all series matched by a selector.
  - Add O(len) fast paths for exact-literal, prefix, suffix, and simple literal-alternation (`a|b|c`) regexes before invoking the Thompson NFA.
  - In `rattle/metrics_query/src/ast.rt:66-85`, optimize `glob()` to avoid re-decoding UTF-8 `pattern.chars()` on every character of `value` and avoid zeroing `[false; 513]` on short patterns.
- **5. Byte-budgeted PromQL ceilings & `just bench-promql`:**
  - Add a frozen `just bench-promql` benchmark harness covering 10k-input-series × 240-step aggregated range panels (`sum by (region) (rate(...[5m]))`, joins, regex matchers, native & classic `histogram_quantile`) plus a 500-series × 240-step ungrouped panel within `MAX_ANSWER = 64 MiB`. Any Rust benchmark harness added here is tracked for native-Rattle porting in [Rewrite benchmarks in native Rattle](/quest/m5/native-rattle-benchmarks.md).
  - Only after benchmarks prove O(1) indexing, columnar matrices, and sliding windows are in place, give `MAX_WORK` its own independent constant (not derived from `MAX_SERIES` / `MAX_POINTS`, `eval.rt:15-18`) and replace the cramped `MAX_SERIES = 1,024`, `MAX_POINTS = 65,536`, and `MAX_OUTPUT = 65,536` crutches with explicit byte-budgeted limits (keeping `MAX_WORK`, `MAX_ANSWER = 64 MiB`, `MAX_QUERY_BYTES = 16 KiB`, `MAX_NFA_STATES = 512`, `MAX_MATCH_STEPS = 16,384` intact and testing hostile worst-case queries stay strictly within memory and CPU budgets).
  - Run ≥ 5 alternating A/B trials via `quest gate`, revert non-wins, pass `promtool test rules` (`tests/metrics_promql.yml`), OOM refusal sweeps, and hostile-mutation tests; regenerate and publish MIR and pass `nix develop --command just ci`.

## Required

- [Fix PromQL HTTP correctness, Grafana compatibility, pushdown, and honest output budgets](/quest/m3/server-promql-compat-and-correctness.md) - establishes the PromQL HTTP correctness, byte-budget, and Grafana compatibility tests that serve as the oracle for the columnar matrix rewrite

## Related

- [Fix metrics_store hot-path bugs, direct ring reads, batch query eval, and recovery seeding](/quest/m3/perf-store-engine-and-query-path.md) - accelerates the raw-series scan feeding `metrics_promql`
- [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) - scales PromQL HTTP queries across cores with streaming response budgets

## Hosts

- linux - Rattle proving, MIR regeneration, `promtool` oracle verification, and benchmark hillclimbing require Linux
