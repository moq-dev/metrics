# OTLP metrics parser

`metrics_otlp` reads the body of an OTLP/HTTP metrics request, in protobuf or JSON, into [wire batches](../metrics_wire/README.md). The caller has the sockets, authentication and decompression.

```rust
let principal = Principal::new(grant, PrincipalRole::Tenant, base)?;
let export = decode_protobuf(body, &principal, run_id, first_batch_id)?;
```

`decode_json` turns JSON into protobuf first, in [one loop](src/json.rt) with a bounded stack. The transcoder emits minimal lengths, charging the original four bytes per length against its budget. Both encodings share one [decoder](src/export.rt), which also accepts padded protobuf lengths from exporters. Integers in JSON are plain digits, as every exporter writes them, and not `1e3`. Unknown fields are skipped. A field that is there twice, or both sides of a `oneof`, is an error, because readers disagree on which one counts.

OTLP integer and double data points normalize to binary64 floats at this edge adapter, matching Prometheus and PromQL. Integer values are exact through `2^53`. Native MoQ emitters using `metrics_wire` retain exact 64-bit integer counters.

## What becomes of a request

| OTLP | Wire |
| --- | --- |
| Monotonic `Sum` with delta temporality | Delta counter. Its window is the difference of the two times, each rounded down to a millisecond, and at least 1 ms, also if they are equal |
| Monotonic `Sum` with cumulative temporality | Cumulative counter with the start time, if there is one |
| Other cumulative `Sum` | Gauge, since what goes up and down is a level |
| `Gauge` | Binary64 float gauge |
| `ExponentialHistogram` | Sparse histogram with the same scale, zero threshold and buckets |
| Point with `NO_RECORDED_VALUE` | Untyped end of series |
| `Histogram` with explicit bounds | Classic `<name>_bucket{le}`, `<name>_sum` and `<name>_count` float counters. Bucket counts become cumulative and `le="+Inf"` is added |
| `Summary`, delta `Sum` that isn't monotonic, unspecified temporality | Dropped as `kind` |

**Scope.** The string attribute `metrics.scope` of a resource is the whole path. Without it, the path is the principal's base, then `service.namespace` and `service.name` as one escaped segment each. The scope has to be in the grant either way.

**Labels.** Attributes of points, resources and instrumentation scopes become labels. Those of an instrumentation scope, its name and its version start with `otel.scope.`. If a point has a key of its resource too, the one of the resource starts with `resource.`. Booleans and numbers become text. An empty value is like no label. Other attributes that no label can have, such as lists, long command lines or those after the 64th, are left out of a resource and counted in `attributes_omitted()`, so give each resource a `service.instance.id`. On a point they drop the point.

**Errors.** These refuse the whole request:

| Error | Cause |
| --- | --- |
| `Unauthorized` | A scope outside of the grant, `.self` from any role but System, or a metric `moq` or `moq.*` from a tenant |
| `InvalidScope` | Resource attributes, principal grants or principal bases that name no valid scope |
| `Malformed` | Bytes that aren't the encoding, or are ambiguous |
| `Limit` | A budget below |
| `Allocation` | No memory |

**Dropped points.** Anything wrong with a single point only drops that one. `drops()` counts them as `invalid_value` (NaN, infinite or missing), `negative_counter`, `timestamp`, `metadata`, `kind`, `histogram` and `budget`. `scope_drops(i)` and `scope_quality(i)` say so for each scope. `rejected_data_points()` is the sum. `protobuf_response()` and `json_response()` give the body to answer with, which has the sum in `partial_success`. `invalid_value_dropped()` is for the counter `metrics.invalid_value_dropped`.

A minimum or maximum outside of the outermost bucket, as from an exporter that rounds at a bucket's edge, only loses the histogram its bounds. `bounds_dropped()` counts those. The buckets stay exact. Explicit-bucket histograms keep their exact bucket edges while the parser emits classic counter series. A negative explicit sum is omitted from `_sum`, counted by `sums_omitted()`, and marked `TYPE_MISMATCH_SKIPPED` on the scope. OTLP `ExponentialHistogram` preserves signed sums natively.

## Budgets

| Budget | Limit | Reason |
| --- | --- | --- |
| Body, before JSON becomes protobuf | 4 MiB | gRPC's default receive limit, which OTLP exporters stay below |
| Points, with dropped ones | 16,384 | Twice the default batch of the OpenTelemetry Collector |
| Resources | 1,024 | Each is compared with the scopes before |
| Labels of a point | 64 | The wire's limit |
| Nesting of JSON | 64 | A request needs 14 |
| Expanded wire samples in one request | 262,144 | A Collector batch of 8,192 points with 15 explicit bounds expands to 147,456 samples |
| All wire batches, decoded | 640 MiB | Points have copies of the labels that they share. The expanded-sample budget keeps expansion bounded |
| Explicit histogram expansion, decoded | 512 MiB | Leaves 128 MiB of the request budget for ordinary points that follow a large histogram |

Batch admission uses wire v4's 132-byte group record, two vector headers and typed point sizes (8 to 136 bytes). Consecutive points that reuse a group add only their point and histogram runs to decoded batch size. The request budgets still charge the full metadata and expansion work. Fewer batches can change the batch IDs assigned to later points. The wire format and ID sequence are unchanged.

Explicit histograms accept at most 160 finite, strictly increasing bounds. Their bucket vector must have one entry per bound plus the final `+Inf` bucket, and its checked sum must equal `count`. Points with malformed bounds, bucket counts, a colliding `le` label, or an expansion that would exceed a request budget are dropped individually as `histogram` or `metadata`, so sibling points continue through the request. A single-sample point beyond the shared expansion limit counts as `budget`. Rejected shapes count toward the input limit only.

## Proven vs. tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| The parser never panics, always ends, and has no undefined behavior for any bytes, principal and batch ID. | **Proven** by Rattle for the MIR of [src](src) (`#![never_panics]`, `#![total]`). |
| The protobuf cursor, JSON scanner and numeric parsers use no heap allocation. Transcoding may grow its output and bounded nesting stack fallibly. | **Proven** by the `no_more` default in [Allows.antt](specs/Allows.antt). Only the functions named there may allocate, and only fallibly. |
| Bodies of the Python, JavaScript and .NET exporters are read in full, with delta and cumulative temporality. That includes the padded lengths and unpacked bucket counts of .NET. | **Tested** on [captured requests](../../tests/metrics_otlp_exports.txt) in [Rust](../../tests/metrics_otlp.rs) and [wasm32](../../tests/metrics_otlp.mjs). |
| Both encodings of a request give the same batches and counts, whatever the order of fields, padding, escapes and number notation. | **Tested** on seeded requests by an independent writer. |
| No foreign scope or reserved name gets in, and one refuses the whole request. | **Tested** for each role and grant. The checks themselves are proven in [`metrics_core`](../metrics_core/README.md). |
| No request has more input points, expanded samples or decoded bytes than its budgets, no batch is charged more than the wire's limits, and JSON grows to 8 MiB of protobuf at most. | **Proven** as invariants of `Spent` and `Room` in [export.rt](src/export.rt) and the contract of `transcode` in [json.rt](src/json.rt). |
| Ordinary points and explicit-histogram expansion share one request-wide expanded-sample budget. | **Proven** by `Spent::with_expanded` in [export.rt](src/export.rt), with mixed and multi-batch requests **tested** in [metrics_otlp.rs](../../tests/metrics_otlp.rs). |
| Unescaped JSON keys and numbers borrow the input. Escaped numbers use the tail of the output buffer. Packed explicit bounds stay packed. | **Tested** by allocation counts in Rust and protobuf/JSON equivalence cases in [metrics_otlp.rs](../../tests/metrics_otlp.rs) and [metrics_otlp.mjs](../../tests/metrics_otlp.mjs). |
| What batches are charged is at least what the wire counts and allocators hand out. So every batch has a frame, and memory stays within the budget. | **Tested** with strings that share nothing, histograms of the largest size, and points that share the most. |
| Floats in JSON are the nearest binary64, and float attributes are the shortest text that reads back. | **Tested** against Rust's own on seeded values. The parser of the standard library is proven. |
| Each refused allocation gives `Allocation` and leaks nothing. | **Tested** by refusing each in turn. |
| Truncated and mutated requests are answered alike in Rust and wasm32. | **Tested** on [seeded mutations](../../tests/metrics_otlp.rs) and [interpreter cases](mir/cases.txt). |
<!-- /proven -->

The proofs end at MIR. Translation, WebAssembly engines and host allocators are tested, not proven.
