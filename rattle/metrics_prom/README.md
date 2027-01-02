# Prometheus parsers

`metrics_prom` turns what Prometheus and its shippers send into batches of [`metrics_wire`](../metrics_wire/README.md) v4. It reads Prometheus 0.0.4 text, OpenMetrics 1.0 text and Remote Write 2.0 protobuf. It does no I/O: the caller authenticates the peer, bounds and undoes the compression, and stores the batches.

```rust
let context = Context { grant: &grant, role, scope: "team/a", run_id, batch_id, now_ms, quality_window: metrics_core::TimeRange::live(0), max_batches: 16 };
let decoded = decode_prw2(&body, &context)?;
let decoded = decode_text(&body, TextFormat::OpenMetrics, &context)?;
```

`Context` is all that the caller knows about the request. Nothing in it comes from the body. A receiver can set `quality_window` to the interval from its raw retention cutoff through its allowed clock skew. Drops outside that window use `now_ms` for quality reporting.

## Scopes

The label `moq_scope` names the scope of a series and is not stored as a label. A series without it gets the scope of the context. Every series has to be one that the grant and the role may write, even if none of its samples are stored. A scope outside the grant, a scope that starts with `.self`, or a `moq.*` metric from a peer that is no relay refuses the whole request with `Unauthorized`.

## What samples become

| Sent | Stored |
| --- | --- |
| A counter | `CumulativeCounterFloat` |
| `_bucket`, `_count` and `_sum` of a classic histogram, `_count` and `_sum` of a summary | `CumulativeCounterFloat`, each as its own series |
| A gauge, quantile, info, state set, gauge histogram, or a float without a type | `GaugeFloat` |
| A native histogram | `CumulativeHistogram` |
| The `NaN` with the bits `0x7ff0000000000002` | `EndOfSeries`, as `UntypedEndOfSeries` without a type |

A `_sum` is a counter, as it is to Prometheus. With negative observations it may fall, which reads as a reset, and it is dropped while it is below zero. Native histograms have no such limit.

A type is never guessed from a name. Prometheus only sends the types of Remote Write 2.0 with `--enable-feature=metadata-wal-records`, and without them its counters are stored as gauges.

The start of a cumulative sample is the `start_timestamp` of Remote Write, or the last `<name>_created` that is not later than the sample. Text whose type is a counter, histogram or summary does not store its `_created` samples. Any other series of that name is stored like the rest, also from Remote Write, where a sender with start timestamps has no need for one. The `created_timestamp` that release candidates of Remote Write 2.0 had for a whole series is passed over. No start, `0`, or one that is later than its sample gives `start_ms: None`, so nothing counts from a time that was made up. `starts_discarded` counts those that were sent but could not be used.

Times are stored as they were sent, however old. Text without a time gets `now_ms`.

Native histograms keep their buckets exactly. Prometheus names a bucket by its upper edge and `ExpHistogram` by its lower one, so the offset is one less. The wire carries 160 buckets for each sign. A histogram with more has its scale halved until it fits, which joins neighbors and loses no counts.

Remote Write counts skipped exemplars and accepted native histogram messages separately for the HTTP response. `no_value()` gives the subset of `invalid_value` representing a gauge with no value. Help and units are passed over.

## What is left out

A sample that can't be stored is left out and counted by `DropCounts`. The other samples of its request are kept. `quality` lists the scopes that this left incomplete, apart from the counts.

| Count | Reason | `DataQuality` |
| --- | --- | --- |
| `invalid_value` | A `NaN` that ends no series, an infinity, or a histogram that contradicts itself | `TYPE_MISMATCH_SKIPPED`, or none for the `NaN` of a gauge, which says that there is no value |
| `negative_counter` | A counter below zero | `TYPE_MISMATCH_SKIPPED` |
| `unsupported` | A native histogram with float counts, custom buckets or gauge semantics | `TYPE_MISMATCH_SKIPPED` |
| `timestamp` | A time before 1970 or beyond what milliseconds can say | `LATE_OR_LAGGED` |
| `labels` | More than 64 labels, or a name or label that the wire can't carry, such as a reserved `__*` one | `CARDINALITY_SHED` |

`invalid_value_dropped()` is the sum of the first two, for the metric `metrics.invalid_value_dropped`.

Malformed text or protobuf, a repeated label, a series without a name, or a malformed scope refuses the whole request. So does Remote Write 1.0, with `Unsupported`. OpenMetrics text without its `# EOF` is `Truncated`.

## Limits

| What | Limit |
| --- | --- |
| Request | 8 MiB, the default `-remoteWrite.maxBlockSize` of vmagent |
| Batches | `max_batches`, each within all limits of `metrics_wire`, with consecutive IDs |
| Text that Remote Write series refer to, and `_created` lines | `max_batches` times 2 MiB |
| Remote Write symbols | 4,096 per allowed batch, capped at 524,288 to fit the index in 8 MiB at 16 bytes per reference |
| Native histogram spans and deltas | 65,536 of each per side, including empty spans |
| Scopes with samples left out | 1,024 |

A request over any of these is refused with `Limit`. Symbols, spans and deltas take at most a constant number of bytes for each byte of the request. References let a few bytes stand for a long text, so the text that they stand for is limited as well, and the decoder sorts borrowed labels once per series. Only stored samples receive owned labels. A Remote Write series shares its parsed scope and label costs across points. The parser still checks each metric name against the grant and role, including on a reused scope.

## Batch admission

Repeated series points reuse their existing group metadata. Prometheus batches also track distinct dictionary strings across every group until rollover, so interleaved series can remain in one batch when their combined dictionary and decoded-byte costs fit. Batch IDs stay consecutive, while `max_batches` admission can accept a request that previously needed a second batch or refuse at the exact point where the active batch cannot fit. Every new batch still checks all wire limits before changing the output.

## Proven vs. tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| Neither parser panics, runs forever or has undefined behavior for any bytes and context. | **Proven** by Rattle for the MIR of [src](src), under `#![never_panics]` and `#![total]`. |
| Any allocation may fail without aborting. The cursors, the readers of fields, numbers and times, and the lookup of starts do not allocate. | **Proven** by [Allows.antt](specs/Allows.antt), which defaults to `no_more` and names each function that allocates or frees. |
| `authorize` never gives a prefix grant a scope outside its prefix, never gives a tenant a system scope or a `moq.*` name, and never gives a relay a system scope. | **Proven** by the `confined`, `tenant` and `relay` contracts in [auth.rt](src/auth.rt). |
| Each series passes through `authorize` before anything of it is stored or left out. | **Tested** in both formats, with every role, for stored, dropped and empty series. |
| Samples become what the tables above say, with their times, starts and losses. | **Tested** with text fixtures, two captures of Prometheus 3.16.0, and seeded requests against a model. |
| Native histograms keep every count and the edges of every bucket. | **Tested** against edges computed apart from the crate, for every schema and for halved scales. |
| Native histogram spans are monotone and every populated run is in the original schema domain before any scale halving. | **Tested** by the span and original-domain checks in [native.rt](src/native.rt), with wide and malformed inputs in [metrics_prom.rs](../../tests/metrics_prom.rs). |
| Collector text references, samples, strings and labels stay within the configured batch budgets. | **Tested** by the `Collector` budget state and `has_room` checks in [collect.rt](src/collect.rt). |
| Numbers are read to the nearest float, and seconds to the nearest millisecond. | **Tested** with Rust's reader as the oracle. |
| Every batch can be encoded, and its frame decodes to the same. | **Tested** for every accepted request of the suite, including mutated ones and those that fill a batch by samples, bytes or dictionary. |
| A refused allocation gives `Allocation` and leaks nothing. | **Tested** by refusing each allocation in turn. |
| Rust and wasm32 give the same answers. | **Tested** on every fixture and mutation in [Rust](../../tests/metrics_prom.rs) and [Node.js](../../tests/metrics_prom.mjs), and against the [interpreter's answers](mir/cases.txt). |
<!-- /proven -->

The proof ends at MIR. Translation, WebAssembly engines and host allocators are tested, not proven.

The captures in [tests/metrics_prom](../../tests/metrics_prom) are the uncompressed bodies that Prometheus 3.16.0 sent with `--enable-feature=st-storage,metadata-wal-records`, and one that vmagent 1.158.0 sent. That vmagent only speaks Remote Write 1.0, so its body tests the refusal.
