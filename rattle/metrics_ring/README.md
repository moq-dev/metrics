# Bounded hot ring and cardinality core

`metrics_ring` is Tier 1: the recent samples and structured events of each active series, in memory, for live views and for the writer of Tier 2 blocks. It takes and gives the values of [`metrics_wire`](../metrics_wire/README.md), with every bucket of a histogram. The ring uses the shared [sparse histogram](../metrics_sketch/README.md) for aggregation and cumulative subtraction.

`HotRing::new(limits, key0, key1)` allocates every table at once. The caller draws both keys at random and keeps them in the process. The one way in is `ingest(now_ms, source, batch)`, where `Source` has what the collector authenticated: the emitter and its metadata labels, which replace the peer's labels of the same keys.

Wire v4 groups by typed `SeriesKind`. A change in cumulative start time or a verified label override can leave several groups for one ring series. Ingestion merges their pending points by timestamp, preserving push order for equal timestamps and breaking ties by first group use. Other series keep their original positions for admission. The merge uses fixed scratch space bounded by the wire limit of 1,024 samples.

Untyped end markers join same-metadata groups in that timestamp merge. They close every matching live typed series, while a typed marker closes only its exact stream kind. A cumulative marker retains its optional start timestamp.

## What it keeps

- **Series** are keyed by scope, typed stream kind, whether it is an overflow, name and canonical labels. A lookup hashes them once with SipHash-1-3 under the caller's keys and walks one chain of a [slab](src/slab.rt) with a fixed number of slots. The series that was unused for the longest goes first, once it is idle for the TTL. If the table or the bytes are used up, a new series takes the place of one that has ended, but only if that is enough for it.
- **Points** are in a [circular buffer](src/ring.rt) for each series, which doubles up to its limit. If the limit or the byte budget is reached, a series only loses its own oldest points, so a busy one can't take the window of another. Points leave an eighth of the bytes free for new series and events.
- **Counters and histograms** are stored as increases, so the sum or merge of the points in a range is what happened in it. Each point also has the start of its stream, and a series its last counter as it was sent. `PointKind` says how each came to be:

  | Sample | Counted |
  | --- | --- |
  | Delta | All of it, also if it is late but within the window |
  | The first of a new cumulative stream with a known start | All of it (`Start`) |
  | The first without a start, or after the series was evicted | Nothing (`Baseline`) |
  | Later ones | The difference (`Increase`) |
  | A later start, or a decrease without a known start | All of it (`Reset`) |
  | A decrease under the same start | Nothing (`Reset`) |
  | An older start than the one here | Refused as late |

  Evicted cumulative series leave a tombstone, one for each slot of `max_series`. When one has to make room for another, any stream that started before its time counts as seen. So a stream is never counted twice, and in the worst case a new one starts as a baseline.
- **Batches** count once for each emitter, run and batch ID, which is settled before any value of the batch is applied. A retry is known within 128 IDs of the newest of its run, for the two newest runs of an emitter, until that is idle for the TTL and too old for its samples to be accepted. Older IDs are refused. A new emitter is refused while the table is full of active ones.
- **Events** are whole and bounded by scope and in total. One is a duplicate if the same emitter, run and sequence number is still here.

## Overflow

A new series is over a limit if its scope has `max_series_per_scope`, one of its prefixes has `max_children_per_prefix`, or the slots, prefixes or bytes are used up. Then a Delta sample goes to the overflow of the longest prefix that is here. That is a series of the prefix with `overflow: true`, which no scope, label or name of a peer can spell. Cumulative samples and gauges can't be added up without the state of each stream, so they are refused and counted in `cardinality_dropped`.

Each prefix reserves a catch-all series for each of its `max_overflow_names` metrics when it is made: the slot, the name and the first point. No other prefix can take them, so its totals are sure to have a place. A prefix without that room isn't made, and its samples go to a shorter one. With the defaults that is about 11 kB for 16 metrics, and 7 kB more of slots in the table.

Overflow series that keep labels come from a pool for the whole ring. By default it has a quarter of `max_series`, but at least 1,024, and one prefix may have up to 256 of them (`with_detail`). A prefix pays for them only while they are here, from the bytes that are free. They aren't reserved, so many busy or hostile prefixes can use up the pool. Others then lose labels and never totals, until a series is idle for the TTL.

The ring has room for `max_prefixes` prefixes over all scopes, which by default are a quarter of `max_series` and 8 more. Deep or sparse trees need more (`with_storage`).

Labels go only as far as they have to, and the first step that finds a series or room for one wins:

1. A key keeps its first `max_label_values` values, and the prefix 64 in all. Further values become `__other__`. Verified labels are exempt.
2. The key with the most values becomes `__other__` whole, then the next ones. So a user ID goes before a region.
3. All of the peer's labels go, and the verified ones stay.
4. The verified ones go too, so that only the name and the kind are left.

The steps may fill the pool, and what one prefix may have of it, up to different shares: whole label sets a quarter, those with folded values three eighths, step 2 half, and step 3 all. So half is only for verified labels, whose values a peer can't make up. With the defaults nine metrics from ten nodes, which are 90 series, keep each node and region whatever labels the peers send. Labels also go if a series with them would have more than 1,024 bytes of text and labels, or if there are no bytes for it.

Step 4 always has its reserved series. A name with two kinds is two metrics. Metrics never fold into each other: those beyond the limit are refused and counted, and not passed on to a shorter prefix, where they would take the names of its other children.

Points of an overflow series in the same step are added up, until `seal` fixes them for a block writer.

The ring copies histograms with its own 160-run capacity per sign. Cumulative subtraction tolerates a zero edge rounded down by one part per billion. If folding across that edge would put an extremum outside the new zero interval, the adapter drops the pair of bounds. Only `SketchError::Reset` signals a decrease. Other subtraction errors refuse the sample.

An integer total is exact or the sample is refused whole. A histogram's counts are exact too, but its scale goes down if the buckets don't fit in the wire's 160 runs. Float sums round. A histogram needs bytes for its buckets that aren't reserved, so without any it is refused and counted in `bytes_dropped`.

## Proven and tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| Emitter, limits, seeded arithmetic, prefix math and scalar series helpers have explicit no-heap boundaries. | **Proven** by the granular `no_more` entries in [Allows.antt](specs/Allows.antt). Ring growth, slab mutation and storage accounting retain `fallible_allocations`. |
| No call panics, overflows, indexes out of bounds or has undefined behavior, for any arguments in any order, and each one ends. | **Proven** by Rattle for the MIR of [the `.rt` sources](src), with `#![never_panics]` and `#![total]` on the whole crate and no `#[partial]`. |
| Lack of memory never aborts. A call then refuses what it can't store. | **Proven**, with [fallible allocation](specs/Allows.antt) as the only allowance. |
| Until a series is evicted, which takes its total with it, the total over all scopes is the exact sum of the accepted integer Delta samples, whatever is folded. So is that at each prefix, but for what a shorter one folded. | **Tested** in [Rust](../../tests/ring.rs) against a plain sum over random hostile traffic, and at each depth for fixed cases. No theorem says it. |
| The bytes in `memory_bytes` never exceed `max_bytes`, and are at least what the allocator has given out between calls. All of them are refunded once everything is evicted. | **Tested** in Rust with a counting allocator over the same traffic. A ring or list that grows also has its old copy for that moment. No theorem says it. |
| Series, prefixes, points, events and emitters stay within their limits. | **Tested** in Rust. No theorem says it. |
| No cumulative stream is counted twice, and unknown starts and evicted series add nothing. | **Tested** in Rust for each row of the table above, interleaved groups, verified label overrides and a full batch of restarts. No theorem says it. |
| Nine metrics from ten nodes keep the exact total of each node and region at a prefix that is over its limit, and for counters a used-up pool or budget costs only labels. | **Tested** in Rust with peer labels of low and high cardinality. No theorem says it. |
| A rounded edge with populated bounds still yields the correct cumulative increase. | **Tested** in [Rust](../../tests/ring.rs). |
| Folded histograms have the count of every bucket. | **Tested** in Rust against a map of bucket counts. |
| A retry of a batch changes nothing, and Rust and wasm32 answer as Rattle's interpreter does. | **Tested** on [recorded scripts](mir/cases.txt) in Rust and [Node.js](../../tests/ring.mjs). |
| Without memory, `HotRing::new` gives `None`. `ingest` counts what it had to drop, charges no more than it holds, leaks nothing and goes on. A retry of that batch is a duplicate. | **Tested** by refusing each allocation in turn in [Rust](../../tests/ring.rs). |
| Rust and wasm32 make the same of hostile frames. | **Tested** by seeded mutations in [Rust](../../tests/ring.rs), whose answers [Node.js](../../tests/ring.mjs) repeats. |
<!-- /proven -->

[Theorems for conservation and the bounds](https://github.com/moq-dev/metrics/issues/16) are a follow-up. The proof ends at the MIR: translations, allocators and JavaScript engines are tested. That the caller's keys are random and secret is an assumption. The crate has no foreign functions, clock, network or storage.
