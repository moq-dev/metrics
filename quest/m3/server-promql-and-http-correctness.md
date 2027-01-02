# [M] Fix PromQL metadata limits, joined range work budgets, HTTP encoding rejection, and range quality edge cases

## Goal

Fix five correctness and contract regressions across `metrics_promql`, `metrics_server_core`, and `metrics_server`:

- Enforce the `MAX_RESULTS` (1,024 -> HTTP 422) server refusal contract on `GET /api/v1/metadata?limit=N` instead of breaking early at `limit`.
- Skip pre-window samples in `O(log P)` via `partition_point` in `metrics_promql::eval::joined` / `current` so multi-leaf range queries with wider lookbacks do not burn `MAX_WORK` and spuriously return HTTP 422.
- Reject non-`Identity` `Content-Encoding` on non-ingest routes at header time (`route_head`) and emit Prometheus JSON error envelopes (`failure(prom, 415, "unsupported_encoding")`) on `/api/v1/*`.
- Avoid unconditional `OVERFLOW_EXCLUDED` tainting before negative/regex matchers and avoid allocating full `Series` structs for `/api/v1/metadata` in `metrics_server/src/promql.rt`.
- Guard `columns::events_json` against folded labels on `Exact` `EventCount` chunks, drop the unreachable `k == 0` branch in `columns.rt`, and trim two zero-allocation `metrics_server_core` `Allows.antt` entries.

Non-goals: 10,000-series PromQL histogram batching ([Serve the 10,000-series native PromQL histogram panel in bounded batches](/quest/m3/perf-promql-evaluator.md)) or mounting new HTTP ingest routes ([Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md)).

## Plan

- **1. `/api/v1/metadata?limit=N` `MAX_RESULTS` enforcement (`rattle/metrics_server/src/prom_json.rt:112-133`):**
  - Replace the early `break;` on line 127 with a `skipping` state: once `next(&mut out, &mut count, params.limit)?` returns `Ok(false)`, close the previous metric's `]` once and continue scanning distinct metric names through `next()` so `count >= MAX_RESULTS` still fails closed with `QueryError::Limit` (HTTP 422), matching `metadata()`, `rows()`, `columns()`, and `rattle/metrics_server/README.md:54`.
  - Add a regression test querying `/api/v1/metadata?limit=10` over `> 1,024` distinct metric names and asserting HTTP 422.
- **2. `eval::joined` pre-window jump (`rattle/metrics_promql/src/eval.rt:877-917`):**
  - Initialize each joined cursor pair `(x, y)` at `start` via `partition_point(|(at, _)| *at <= start)` before the step loop (matching `advance()` and `plain_range()`), rather than scanning linearly from index 0 and charging `work` for every pre-window point pulled in by a wider lookback on another leaf (e.g. `sum(a + on(k) b) + sum(rate(c[7d]))`).
  - Add a regression test combining a joined aggregation with a wide-lookback sibling leaf over dense pre-`start` history, verifying bit-exact equivalence with `evaluate_instant` and no spurious `MAX_WORK` exhaustion.
- **3. Head-first encoding check & Prometheus JSON error format (`rattle/metrics_server_core/src/http.rt:228-255`):**
  - Move the non-ingest `encoding != Encoding::Identity` rejection into `route_path` (taking `encoding: Encoding` from both `route_head` and `route`) and return `failure(prom, 415, "unsupported_encoding")` so non-ingest routes never buffer up to 128 KiB before rejecting and `/api/v1/*` returns Prometheus JSON `{"status":"error",...}`. Coordinate cleanly with PR `#196`'s `Encoding::Snappy` and `/api/v1/write`.
  - Remove zero-allocation `http::ingest_content_type` and `http::ingest_store` from `rattle/metrics_server_core/specs/Allows.antt:115, 122`.
  - Add tests verifying `POST /api/v1/query` with `Content-Encoding: zstd` is rejected at `route_head` with Prometheus error JSON.
- **4. `promql::project` scoped overflow & zero-`Series` metadata path (`rattle/metrics_server/src/promql.rt:129-139, 241-251`):**
  - For `Endpoint::Metadata`, check `item.class == OverflowClass::Exact` and label validity directly without constructing and discarding a full `Series` per row.
  - For `convert()` / `metadata()`, avoid unconditionally OR-ing `OVERFLOW_EXCLUDED` on a `moq_scope`-conflicting sibling series that would be excluded by negative/regex matchers (pass `overflow = true` rows into `scan_raw_series` where `overflow_covers` already scopes the flag, or gate on matching non-`moq_scope` matchers).
  - Add a regression test with a sibling series carrying a conflicting `moq_scope` label excluded by `moq_scope!="..."` asserting no false `overflow_excluded` warning.
- **5. `events_json` folded-label guard & dead branch removal (`rattle/metrics_server_core/src/columns.rt:454,468,531-535`):**
  - In `columns::events_json`, fall back (`Ok(None)`) when any label on an `Exact` `EventCount` chunk has `is_folded == true` (matching `metrics_live::Tally::quality()` returning `OVERFLOW_FOLDED` instead of hardcoding `DataQuality::EXACT`).
  - Delete the unreachable `TopKSpec { k: 0, .. }` branch (`columns.rt:531-535`, already rejected by `Plan::new`).
  - Add a differential test on a valid `metrics_block` containing a folded label on an `Exact` `EventCount` chunk asserting `events_json` matches `Server::reference`.
- **6. Verification:**
  - Regenerate affected MIR (`snek prove --write --affected metrics_promql`, `metrics_server_core`, `metrics_server`), upload missing packages (`snek upload`), and pass `nix develop --command just ci`.

## Related

- [Serve the 10,000-series native PromQL histogram panel in bounded batches](/quest/m3/perf-promql-evaluator.md) - also touches `metrics_promql/src/eval.rt` and `metrics_server/src/promql.rt`
- [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) - also touches `metrics_server_core/src/http.rt`

## Hosts

- linux - Rattle proving, MIR regeneration, and server/PromQL tests run on Linux
- x86_64 - native `moq-metrics` executable targets x86-64 Linux
