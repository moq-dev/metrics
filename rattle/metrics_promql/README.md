# metrics_promql

`metrics_promql` is the bounded, pure PromQL read core. It has no network, storage, clock, or allocator-specific behavior. A server supplies bounded raw-series pages after enforcing its caller grant.

## API

`parse` builds a bounded postfix AST with an iterative shunting-yard parser. It supports instant and range selectors, scalar arithmetic, binary set and vector matching operators, aggregators, `topk`, `histogram_quantile` over native exponential and classic `le` bucket vectors, rate and over-time functions, `absent`, and label matchers.

`regex::compile` and `regex::is_match` use a bounded Thompson frontier. Literal and escaped atoms, `.`, classes, anchors, alternation, and `*`, `+`, and `?` repetition are handled without backtracking. NFA states and match steps have hard limits and return errors when exhausted.

`eval` runs on the native server only, because its correctly rounded math has no browser translation. It lowers a selector to a query-v3 `AuthorizedPlan`, performs `Grant`-contained `scan_raw_series`, evaluates pure vectors and ranges, handles cumulative `start_ms` resets, staleness gaps, sparse exponential histograms, scalar arithmetic, vector joins, and aggregation. A `Counter` point holds a sampled lifetime total. For store reads, an `Increase` point holds the exact increase, the running total since the read began or the last reset, and an optional delta interval start. When the first delta interval lies within the window, `increase` sums every interval and `rate` divides that sum by the window in seconds, without extrapolating outside the observed span. Otherwise counter evaluation requires two samples. Only lifetime totals constrain extrapolation through zero. An end marker can immediately follow a sample at the same timestamp, so window functions keep the sample while an instant selector sees the end. Counter starts follow the same reset rule as `metrics_ring`. Stored histogram points hold interval increases, so `rate` adds the points in the window and divides by its seconds without extrapolating. Adding histogram rates over different windows returns `Unsupported`. `DataQuality` is unioned through operators. Of the series that overflowed, `OVERFLOW_EXCLUDED` is set only for those inside the caller's grant that cover the queried scope and metric but fail its selector. A number operation or function without a finite result, such as division by zero or `ln(0)`, also drops its sample and sets that flag. Mixed-kind rows are marked `TYPE_MISMATCH_SKIPPED`, and an empty usable set returns `TypeMismatch`. A range query fails that way only if no step has a usable kind.

Range evaluation returns a matrix with one label set per identity, separate chronological number and histogram columns, and a step-order index for the Rust reader. A plain selector advances one cursor per series and creates a column only when the first live point is emitted. Direct aggregations plan group membership after the authorized scan and fold values in encounter order at each step. A stale member cannot change which live group comes first. Aggregations over unique numeric `on` pairs match the authorized inputs once, then use one cursor per side. Other joins still check cardinality against the live vectors at each step. A bounded heap retains the best `k` rows per group, breaking ties by input position. A direct ungrouped `topk` copies only the surviving labels.

The range evaluator advances both ends of each window. For gauges, monotone queues retain the live minimum or maximum and pick the later value on ties. For counters it can subtract the endpoints only when the current window is an uninterrupted nondecreasing sequence of exact integers through 2^53, with a constant start for lifetime counters or verified adjacent differences for read-relative totals. The first included interval can contribute its own increase. Every intermediate sum in this case is an integer bounded by the last total. Each point records the length of the exact run ending there. Once a reset, end marker or fractional sample leaves the window, later windows can qualify again. Other counter windows and floating averages keep the direct left-to-right operations. Dense fractional counters can exhaust the work limit even when integer counters fit.

The internal Rust binding constructs `Input::new(key0, key1)` with two process-local random words supplied by the host. The all-zero seed is refused. Both evaluation methods return an opaque `Answer` with the same step-order getters. The native server reuses its engine's `SeededState`.

Monotonic range evaluation reuses histogram `rate` and `increase` windows with a bounded two-stack queue. It is built only for histogram leaves and falls back to the direct left-to-right merge when metadata changes or a merge would downscale capacity. When a suffix would exceed the shared cache allowance the evaluator releases that series’ cache and merges directly until the window has passed. Work exhaustion or a failed allocation still refuses the whole query. Each emitted histogram keeps the exact left-to-right finite sum, including its overflow behavior, so range results remain bit-exact with repeated instant evaluation.

By default the scope of a series works like a label that queries can't name. Equal labels in two scopes stay two rows, `a / b` pairs rows of one scope, and aggregation or `on()` ignores it. Matching several left rows with one right row needs `group_left`. `scope_at` and `overflow_at` read it. The HTTPS adapter calls `project_scope` after inserting ordinary labels. This exposes the scope in a separate `moq_scope` label slot with the native scope length bound. Matching and grouping then use this label, including `ignoring(moq_scope)`. The underlying scope still governs every grant check.

The quality of a scope as a whole, such as `CARDINALITY_SHED`, has to be passed on its series, or added by the caller if there are none.

## Bounds

The parser caps input at 16 KiB, tokens at 2,048, AST nodes at 64, and nesting at 32. Label matcher text is bounded by query-v3 text limits. Regex compilation caps NFA states at 512 and matching work at 16,384 steps. A scan reuses two sparse frontiers. Exact literals, literal prefixes and suffixes, and alternatives of literals still pass through the bounded compiler before using direct text comparisons.

The query has 16,777,216 work units and at most 65,536 evaluation steps, including empty steps. Matching parser-loss scopes and evaluating the expression share this budget. Work covers visits, cursor advances, copied text, comparisons, hash probes, heap operations, regex steps and bucket runs. The following byte allowances apply separately.

- The input has 256 MiB for series headers, labels, allocated point and histogram slots, and bucket runs. Numeric points store no histogram payload. At the store's minimum charge of 64 bytes per point this admits at most 4,194,304 raw points. Even an empty series can appear in every selector. Allowing 64 bytes per series per AST node for scan indices, group IDs, join pairs and cursors in 64 MiB bounds the input at 16,384 series.
- A live postfix stack holds at most 64 MiB of vectors. The current operator separately budgets its output and aggregation rows at 64 MiB each. Every append checks capacity growth, retained labels, origin, name and histogram runs. Each keyed SipHash index has 64 MiB for slots and key bytes, including growth overlap. Probes compare complete keys.
- Window state shares 64 MiB across all leaves, including cursors, monotone queues, front arrays and bucket runs on both sides of histogram windows. Popping a suffix releases its runs. Retained vector capacity stays charged.
- A matrix has 64 MiB for identities, points, bucket runs and step order. A small numeric point costs less than a histogram, so the number of output rows depends on their representation. Exceeding the matrix budget or refusing an allocation fails the query as a whole.

## Proven and tested

<!-- proven -->
| Claim | Evidence |
| --- | --- |
| Every function ends, never panics, and never aborts on a failed allocation. | **Proven** by `snek prove` under `#![total]`, `#![never_panics]`, and `specs/Allows.antt`. |
| Regex and single label matching, `charge`, arithmetic, counter rates, direct over-time folds, and getters perform no heap operations. | **Proven** by the `("", no_more)` default in [Allows.antt](specs/Allows.antt), which names each function that may allocate or free. |
| A parsed query has at most 2,048 tokens, 64 nodes, and depth 32. A compiled regex has at most 512 states. | **Proven** by postconditions in `parse.rt` and `regex.rt`. |
| Each successful charge lowers the work budget, or the regex step budget, by exactly its cost. | **Proven** by postconditions on `charge` and the regex step counter. |
| A lowered selector retains the caller `Grant` and its authorized scope stays below a prefix grant. | **Proven** by the `contained` postcondition on `lower_selector`, which carries `AuthorizedPlan::authorize`'s `boundary_prefix` contract. |
| With a prefix grant, `scan_raw_series`, `evaluate_instant`, and `evaluate_range` succeed only if a selector is given and its scope is the prefix or below it. No selector, which means all scopes, needs the root grant. | **Proven** by their `granted` postconditions. |
| With a prefix grant, every index that `scan_raw_series` returns names a series that has a scope, which is the prefix or below it. It never returns root overflow, which has no scope. | **Proven** by its `confined` postcondition (`specs.Within` for all of `indices`), from the check of each series in `is_visible`. |
| The scans that instant and range evaluation read their series by are confined in the same way. | **Proven** by the `confined` postcondition on `scans`. That evaluation reads no series but by these indices, and that quality flags tell nothing of others, is by construction and tested, with no postcondition. |
| `Access::prefix` succeeds only if the path is the grant's prefix or below it, and keeps exactly that grant and that path. | **Proven** by its `granted` postcondition. |
<!-- /proven -->

These are **tested**, not proven:

- **PromQL answers.** `tests/metrics_promql.yml` holds the queries, samples, and answers. `promtool test rules` checks that the answers are Prometheus's, and `tests/metrics_promql.rs` evaluates the same file with this crate. It covers counter resets, staleness, regexes, joins, aggregation, math, histograms, and `absent`. The `prometheus.cli` in `flake.nix` pins `promtool`.
- **Regexes and `%`.** Random patterns agree with a separate matcher, and random remainders equal Rust's `%`.
- **Refused allocations.** Refusing each allocation of a call in turn always gives `Allocation` and leaks nothing.
- **Hostile queries.** Mutated queries fail or stay within the limits, and give the same answer twice. Costly regexes and the widest labels over 1,024 series fail with `Limit`.
- **Joins.** Random joins and set operators agree with a comparison of every pair.
- **Lowered plans.** Random matchers never lower to a plan that refuses a label the query accepts.
- **Ranges.** Seeded differentials compare range rows, value bits and flags to repeated instants across cancellation, resets, gaps, kind changes, ends and known delta starts. Non-finite samples are refused at input.
- **Histogram range reuse.** Differential tests cover shifting bucket values, end markers, empty windows, varying scales and capacities, histogram quantiles, and direct fallbacks. The native-histogram panel fixture covers 120 series over one hour at a 15-second step.
- **Classic histogram quantiles.** Prometheus vectors cover `sum by (le) (rate(..._bucket[window]))`, equivalent numeric bounds, negative bounds, endpoint ranks, zero-width buckets, monotonic clamping, idle groups, and incomplete bucket sets. Rust tests cover mixed native and classic rows, invalid bounds, allocation refusal, and work exhaustion.
- **Grant isolation.** Rust tests check that overflow outside the grant never sets a flag.
- **Resource limits.** Runtime checks and peak-heap tests cover many empty series, simultaneous readers, wide operands, matrix growth and expanding histogram suffixes. The resource estimates have no proof postcondition.
- **Committed hashes.** `snek prove --check` compares them with the sources and MIR.
- **Everything below the MIR.** This means generated Rust, host allocation, store integration, foreign I/O, and durability.

Native `histogram_quantile` uses the sparse exponential sketch estimator. It reads the observation at index `floor(q * (n - 1))` rather than rank `q * n`, so with few observations it can pick a neighboring observation, even in another bucket. It also interpolates differently inside a bucket. Classic bucket vectors follow Prometheus's rank and linear interpolation rules, including monotonic forward clamping and the `+Inf` top bucket.

The crate adds internal Rust APIs and no wire or persisted block format.
