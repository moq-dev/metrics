# Bounded hot ring and cardinality core

`metrics_ring` is Tier 1: the recent samples and structured events of each active series, in memory, for live views and for the writer of Tier 2 blocks. It takes and gives the values of [`metrics_wire`](../metrics_wire/README.md), with every bucket of a histogram. The ring uses the shared [sparse histogram](../metrics_sketch/README.md) for aggregation and cumulative subtraction.

`HotRing::new(limits, seed, initial_time)` allocates every table at once, or says how many bytes they need. `LimitsConfig` names every bound, and `Limits::new` refuses those that contradict each other. Set `max_symbols` to at least 16 so each shared size class gets a slot. The caller draws both keys of the `HashSeed` at random for each start of the process and keeps them there. `ring_epoch` comes from the seed and the start time, so cursors from before a restart are never mistaken for later ones.

## The way in

`ingest(now, source, batch)` applies all of a batch or nothing. `Source` has what the collector authenticated: the emitter, its grant, its role and its metadata labels, which replace the peer's labels of the same keys. The outcome says what to do with the batch:

| `IngestOutcome` | What happened | The batch ID | The caller |
| --- | --- | --- | --- |
| `Committed(CommitSummary)` | All of it was applied. The summary counts what was stored, folded and dropped for each reason. | Used up | Acknowledges |
| `Duplicate` | It counted before. | Used up | Acknowledges again |
| `Backpressure(reason)` | The emitter table, byte budget or heap had no room, or an entry was pinned. The batch was undone. | Free | Lets it come again |
| `Stale` | It is too far behind its run to tell whether it counted. | | Drops it |
| `Unauthorized` | A scope is outside of the grant, or a name is reserved for another role. This is looked at first, for every sample and event. | Free | Refuses it |
| `ClockJump` | The collector's time went ahead by more than `max_clock_jump_ms`. | Free | Checks its clock, and calls `advance_clock` |

A store that writes a log wraps the ring in `Window`. Between `begin` and `commit`, placement and baseline seeding share a journal across all frames from the source. The journal owns displaced points and events. An abort restores their slots, order, counts and marks without allocating. The initial sweep can expire data. A flushed, ended series may give up its slot even while a baseline is being seeded. Losing a tombstone permanently advances the forgotten time. A failed seed advances it only if the write commits. Both kinds of eviction may stand after an abort. Expiry also keeps its collector time. A successful write publishes each frame’s deltas and quality marks together so live views can drain the queue between frames.

A committed `Window` write that publishes stored marks without assigning a point or event cursor consumes one cursor. This gives a marks-only block a source and keeps an earlier sealed cut fixed. There is no point or event at that cursor. Aborting a write, repeating a seal or publishing only live byte-refusal marks consumes none.

With `keep_unflushed`, every point and event after the flushed cursor is pinned. Only `mark_flushed` releases a pin. A seal on its own leaves it in place. An ended series with a pinned point keeps its slot. Each expiry list stops at its first pinned entry and can continue at the next sweep after a flush.

If a point or event needs a pinned entry’s space, `Backpressure(Unflushed)` refuses the whole batch. Flush before trying the same ID again. A batch that would have to evict its own first entries must be split. An event can reclaim bytes only from its own scope. If all event slots are taken, it may also reuse the oldest flushed slot across scopes. Without `keep_unflushed`, expiry and pressure can evict entries regardless of the cursor.

A limit on cardinality is no reason to send a batch again, so what is over it is dropped, counted and committed. So is a histogram that is larger than the whole budget. A Delta sample that only lacks bytes refuses its batch.

`seed_cumulative_baseline` moves a counter or a histogram on to a snapshot that was counted elsewhere: its last one after a restart, or a later one that went straight to storage. An older sample that comes again is then late, and the next one adds only the difference. It rejects a start after the snapshot time with `InvalidKind` and does nothing for a stream that is already that far. `set_forgotten_ms` says that older streams may have been counted already, and so does a baseline that no limit has room for. No lifetime is then counted again.

Wire v4 groups by typed `SeriesKind`. A change in cumulative start time or a verified label override can leave several groups for one ring series. Ingestion merges their pending points by timestamp, preserving push order for equal timestamps and breaking ties by first group use. Other series keep their original positions for admission. The merge uses fixed scratch space bounded by the wire limit of 1,024 samples.

Untyped end markers join same-metadata groups in that timestamp merge. They close every matching live typed series, while a typed marker closes only its exact stream kind. A cumulative marker retains its optional start timestamp.

## What it keeps

- **Series** are keyed by scope, typed stream kind, class, name and canonical labels. A lookup hashes them once with SipHash-1-3 under the caller's keys and walks one chain of a [slab](src/slab.rt) with a fixed number of slots. Series with all their labels and overflow series have a slab each, so neither takes the slots of the other. The series that was unused for the longest goes first, once it is idle for the TTL. If the table or the bytes are used up, a new series takes the place of one that has ended, but only if that is enough for it.
- **Names, label keys and label values** are in a [pool](src/symbol.rt) that counts who uses each text. Its slots have sizes from 8 to 256 bytes with a free list for each, so nothing is allocated for a text or fragments after the start. A text takes the smallest free slot that it fits in. If none is free, series that have ended give up their texts for a new one. Without enough of them, the sample is over a limit like any other.
- **Points** are in a [circular buffer](src/points.rt) for each series, which doubles up to 64 slots and then grows by one chunk of 64 at a time. A slot takes 20 bytes: the value, and the time, cursor and kind packed beside it. A histogram's takes 12, and its buckets are in [a buffer that only histogram series have](src/series.rt). Starts are in a list of runs, since most points have the start of the one before. What a slot can't hold, such as a time past 48 bits, is whole in a second list. If the limit or the byte budget is reached, a series only loses its own oldest points, so a busy one can't take the window of another. Points leave an eighth of the bytes free for new series and events.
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
- **Batches** count once for each emitter, run and batch ID. The ID is used up only once all of the batch is applied. A retry is known within 128 IDs of the newest of its run, for the two newest runs of an emitter, until that is idle for the TTL and too old for its samples to be accepted. Older IDs are refused. A new emitter is refused while the table is full of active ones.
- **Events** are whole and bounded by scope and in total. One is a duplicate if the same scope, emitter, run and sequence number is still here. An event whose whole scope has no prefix is dropped, and never takes the place of those of a shorter one.

## Overflow

A new series is over a limit if its scope has `max_series_per_scope`, one of its prefixes has `max_children_per_prefix`, or the slots, prefixes or bytes are used up. Then a Delta sample goes to the overflow of the longest prefix that is here. That is a series whose `series_class` is `Overflow`, which no scope, label or name of a peer can spell. Cumulative samples and gauges can't be added up without the state of each stream, so they are refused and counted in `cardinality_dropped`.

A tenant is a prefix of one segment. Each of up to `max_tenants` reserves a catch-all series for `max_overflow_names` pairs of a metric and a kind: the slot, the name and the first point. The empty prefix has as many for scopes beyond those tenants. Nobody else can take them, so whatever others send, a tenant's totals have a place. Longer prefixes reserve nothing, so a broadcast costs only what it has.

All other overflow series come from a pool for the whole ring. By default it has a quarter of `max_series`, but at least 1,024, and one prefix may have up to 256 of them (`max_detail_series` and `max_prefix_detail`). They are paid for only while they are here, from the bytes that are free. Many busy or hostile prefixes can use up the pool. Others then lose labels, or go to the catch-all of their tenant, until a series is idle for the TTL. Their totals stay.

The ring has room for `max_prefixes` prefixes over all scopes, which by default are a quarter of `max_series` and 8 more. Deep or sparse trees need more.

Labels go only as far as they have to, and the first step that finds a series or room for one wins:

1. A key keeps its first `max_label_values` values, and the prefix 64 in all. Further values are folded, which `series_label_folded` tells, so a peer's own `__other__` is a value like any other. Verified labels are exempt.
2. The key with the most values is folded whole, then the next ones. So a user ID goes before a region.
3. All of the peer's labels go, and the verified ones stay.
4. The verified ones go too, so that only the name and the kind are left: first at the prefix, and then in the reserved catch-all of the tenant.

The steps may fill the pool, and what one prefix may have of it, up to different shares: whole label sets a quarter, those with folded values three eighths, step 2 half, and step 3 all. So half is only for verified labels, whose values a peer can't make up. With the defaults nine metrics from ten nodes, which are 90 series, keep each node and region whatever labels the peers send. Labels also go if a series with them would have more than 1,024 bytes of text and labels, or if there are no bytes for it.

The first three steps have a series of class `Detail` or, without any of the peer's labels, `CatchAll`. A name with two kinds is two metrics. Metrics never fold into each other: those beyond the names of the tenant are refused and counted, and not passed on to the empty prefix, where they would take the names of others.

Points of an overflow series in the same step are added up, until `seal` fixes them for a block writer.

The ring copies histograms with its own 160-run capacity per sign. Cumulative subtraction tolerates a zero edge rounded down by one part per billion. If folding across that edge would put an extremum outside the new zero interval, the adapter drops the pair of bounds. Only `SketchError::Reset` signals a decrease. An overflow refuses the sample, and a failed allocation the batch.

An integer total is exact or the sample is refused whole. A histogram's counts are exact too, but its scale goes down if the buckets don't fit in the wire's 160 runs. Float sums round. A histogram needs bytes for its buckets that aren't reserved. Without them its batch is refused as `Backpressure`.

## The ways out

- **Changes:** `next_delta` gives each new or joined point, stored event and eviction since the last call, in a queue of `max_deltas`. If the reader falls behind, `is_lagged` stays set and no more come until it calls `resync` and builds its view from the ring again.
- **The tree:** `first_child`, `next_sibling`, `first_series`, `first_overflow` and `first_event` walk only what is below a prefix. `delta_total` takes a `ScopeSelector` and does the same. Without one it counts all scopes, which only the operator of the collector may ask for.
- **Completeness:** `last_overflow_ms` and `last_cardinality_drop_ms` say when a prefix last folded or refused a sample. `last_event_drop_ms` and `last_event_drop_seq` are a coarse, prefix-scoped signal for event drops. They are not an exact per-tenant count. A prefix that goes leaves all of these watermarks to its parent.
- **Blocks:** `seal` fixes all points that are here and gives a `SealToken`. `mark_flushed` takes it once they are stored. It refuses a token of another ring, or one that is older than what is flushed.

Evictions carry the generation of the original prefix and its seeded tenant tag. A series eviction also carries its newest point cursor. Readers ask `concerns` with a selector. A surviving prefix allows an exact scope check. Once it has gone, the check can only narrow the loss to its tenant. Tags stay inside the ring.

A tenant that has no prefix still has a place to report a refusal. [The loss table](src/loss.rt) has 1,024 buckets charged once at startup (48 KiB on 64-bit targets). A root refusal or a pruned tenant transfers the latest sample and event marks into the bucket selected by the first segment's seeded hash. Byte refusals count for live readers only. A committed write publishes its marks one frame at a time. An abort publishes none.

A collision shares the bucket and keeps the later marks. This can overstate loss for another tenant in that bucket. For 64 distinct refused tenants with independent uniform hashes, the chance that two or more land in a given bucket is about 0.2%. Only a root writer can choose multiple tenant names. Reads never expire a bucket. A write can replace its contents after more than `window_ms` of inactivity, measured from the transfer, even for an old mark.

If a series or the budget is full, its oldest unpinned points can go while still in the window. `series_evicted_ms` is the latest time of those, so what is asked of the series up to then may lack samples.

A key finds nothing once what it names is gone, nor in another ring. Until then `SeriesKey::index` is the slot of its series, so a reader such as [`metrics_live`](../metrics_live/README.md) can keep a table beside the ring without hashing.

## Memory

`max_bytes` covers every table and an upper bound of the heap of what is in them. 10,000 broadcasts with four counters each take 39 MB, of which 33 MB are tables for 40,000 series. The counting allocator has 32 MB, as slots are only allocated once they are used, and the process grows by about 35 MB. [The test](../../tests/ring.rs) prints these. While a batch is applied, its journal and the old copies of rings that grow come on top. A store window releases the displaced values after publication or rollback, but retains the journal and outcome buffers for reuse. Their capacity depends on the largest envelope seen.

## Proven and tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| No call panics, overflows, indexes out of bounds or has undefined behavior, for any arguments in any order, and each one ends. | **Proven** by Rattle for the MIR of [the `.rt` sources](src), with `#![never_panics]` and `#![total]` on the whole crate and no `#[partial]`. |
| Lack of memory never aborts, and only the listed functions can allocate or free. | **Proven**. [Allows.antt](specs/Allows.antt) has `no_more` for everything, and `fallible_allocations` for each function by its name. |
| If `ingest` gives `Committed`, the source's grant has the scope of every sample and event of the batch, and its role may write each of their names. | **Proven** as the postcondition `contained` of `HotRing::ingest`. The steps that apply a sample or stage an event also require it of the very one they get. |
| If `ingest` gives `Unauthorized`, nothing of the ring changed but its counts: no series, event, emitter, batch ID, clock or budget. | **Proven** as the postcondition `unauthorized` of `HotRing::ingest`. |
| After a `Committed` batch, the totals that the series have and those that the evicted ones had are the totals from before and what the accepted samples added. This is so for any choice of series by scope, name, labels, kind and class, and with folded samples. What counts is whole numbers: integer totals, and for histograms the number of observations. | **Proven** as the postcondition `conserved` of `HotRing::ingest`, which gives [each step of the batch](specs/Story.antt), and the theorem [`conserves`](proofs/Story.antt) on them. Every evicted series is one that was in a slot. The summary's `folded` is the number of these steps that an overflow series took, and `stored` that of the others and of what has nothing to count, such as end markers, each up to the largest `u32`. |
| Each of these steps is a sample of the batch, and no sample is two of them. The series that takes it has its scope, name, kind and labels, with the verified labels in place of the peer's, or is an overflow series of its name and kind at its scope or a shorter one. | **Proven** in the same postcondition, by `Own`, `Once`, [`Suits`](specs/Identity.antt) and `Fitting`, which has the kind from the sample's group on the wire. Which overflow series takes it, and that every sample is applied or counted as dropped, is only tested. |
| After a `Committed` batch, each bucket of the Delta histograms that are here and of the points that went has the count from before and what the accepted samples brought, also for folded samples. This is so at every scale from `-4` on that all of them can be reduced to, for each bucket above their zero buckets. The points that went were the oldest ones of their series. | **Proven** by the theorem [`buckets_conserved`](proofs/Stock.antt) on the same steps, from what [`merge`](../metrics_sketch/README.md) does to each bucket. The increase of a cumulative histogram is only counted whole. |
| A Delta sample adds all that it counts. A cumulative one never adds more than its snapshot says and never lowers a total. To a series without an earlier snapshot it adds all of it if its stream says that it started after `forgotten_ms` and has no tombstone, and otherwise nothing. So a stream with a tombstone never counts in full. | **Proven** in the same postcondition, by [`Counts`](specs/Series.antt) and [`Takes`](specs/Story.antt), with the watermark and the tombstones that the ring has at that step. |
| An evicted cumulative stream that had a sample or a seeded counter or histogram leaves a tombstone unless the forgotten watermark already covers it. It stays until `forgotten_ms` covers it or a series of the same stream is here again, and `forgotten_ms` never goes back. | **Proven** as the postconditions of `evict`, `bury`, `ingest` and `set_forgotten_ms`. |
| A batch that is refused as `Backpressure` makes no series, and leaves of every other one the total, the times, the last value, the last histogram, and each point with its buckets. Only series that had ended or that nobody used for `idle_ttl_ms`, emitters that were silent for that long and past the window, and events past the window may be gone. No emitter knows of the batch, and one that is still there knows all that it did. | **Proven** as the postconditions `conserved`, `judged` and `recollected` of `HotRing::ingest`, by [`Fades`, `Lapses`](specs/Ledger.antt) and [`Fewer`](specs/Story.antt). The journal has every change, and `undo` is proven to take back [exactly that change](specs/Series.antt). |
| `Duplicate` and `Stale` are only for a batch ID that its emitter had applied, or that was behind the 128 IDs of its run, and `Committed` and `Backpressure` only for one that its emitter didn't know, unless the emitter was silent for so long that it was forgotten. What was applied is known from then on: it gives `Duplicate`, or `Stale` once it is behind the window, as long as its run is one of the two that the emitter keeps. | **Proven** as the postconditions `judged` and `recollected`, by [`knows`](specs/Emitters.antt) and the invariant that no emitter is there twice. |
| A lookup finds a series, a tombstone or an emitter if it is there. | **Proven** from the invariants that [`Slab`](src/slab.rt) has every used slot in the hash chain of its tag and every other one in the free list, each once, and that `HotRing` files each series, tombstone and emitter under its tag. The tag is [SipHash-1-3](../metrics_core/specs/Sip.antt) of all that identifies it, so it is always the same one. That it is the function of `std` is **tested** in the interpreter and in both translations. |
| The lists of a prefix have exactly the children, series, overflow series and events that are at it, each once, and as many as it counts. | **Proven** as the invariant `listed` of [`Tables`](src/tables.rt). That the walks of the caller and `delta_total` follow them is only tested. |
| A text and the scope of a prefix stay as they are for as long as a series refers to them, so a series tells the same scope, name and labels for its whole life. | **Proven** by the invariants `backed` of `HotRing` and `listed` of `Tables`, and by `SameNames` in every step above. |
| Between calls, the pool counts exactly the references that the names and labels of all series have. So a text whose last series went is free again, whatever was refused or undone. | **Proven**. A new ring is [`Accounted`](specs/Ledger.antt), and each public method that changes a `HotRing` directly has the postcondition `repaid`, or, for `advance_clock`, that only the time changes. [`stays_accounted`](proofs/References.antt) joins the two. The `Window` and `Publication` paths are **tested**. |
| A ring's epoch isn't 0, what is flushed is sealed, and what is sealed was stored. | **Proven** as invariants of `HotRing`. |
| `memory_bytes` is what was charged for the tables and for all that is in them, and never more than `max_bytes`. | **Proven** as the postcondition of `memory_bytes`, and as an invariant of [`Tables`](src/tables.rt) that sums all slots. |
| With `keep_unflushed`, popping a pinned point or evicting a pinned event leaves it in place. | **Proven** as the `retained` postconditions of `Series::pop` and `HotRing::evict_event`. Whole-series reclamation and expiry are **tested** for exact and overflow series. |
| If `mark_flushed` succeeds, the token is of this ring, and its cursor is the one that is flushed. | **Proven** as its postcondition. |
| Series, overflow series, prefixes, points, events, emitters, tombstones, symbols and waiting changes stay within their limits. So do the series, overflow names, events and children at each prefix, the tenants, and the values that a prefix keeps of one label. Its count of each is the number that is there, and only tenants and the empty prefix have reserved floors. | **Proven** as invariants of `HotRing`, `Tables`, [`Slab`](src/slab.rt) and [`Ring`](src/ring.rt). |
| A batch that is refused as `Backpressure` also leaves the bytes and the queue of changes as they were, but for what was too old or had ended. The same batch then does what it would have done. | **Tested** in [Rust](../../tests/ring.rs) by refusing each allocation in turn, once and from then on, and by using up the budget. No theorem says it. |
| The total over all scopes is the exact sum of the integer Delta samples that were sent and accepted, and so is that of each tenant, and that at each prefix, but for what a shorter one folded. | **Tested** in Rust against a plain sum over random hostile traffic, with a tenant that floods another, and at each depth for fixed cases. The theorems above are about the ring's own steps. |
| The compact points of a series read as whole ones would. | **Proven** for each operation of [`PointRing`](src/points.rt) as its postcondition over the sequence of points. Also **tested** against [a ring of whole points](src/twins.rt) in the interpreter, Rust and wasm32, and against answers recorded from the layout before it over random traffic of every stream kind. |
| `memory_bytes` is at least what the allocator has given out between calls. All of it is refunded once everything is evicted. | **Tested** in Rust with a counting allocator over the same traffic. No theorem says it. |
| No cumulative stream is counted twice, and unknown starts and evicted series add nothing. | **Tested** in Rust for each row of the table above, interleaved groups, verified label overrides, a restart and a full batch of restarts. The theorems above are about one batch each. |
| A bucket accepts each incoming mark and retains earlier marks and their coverage through a window from its last write. | **Proven** for [`Bucket::merge`](src/loss.rt) by `accepts`, `written` and `retains`. Routing, publication, saturation and reads are **tested** in [Rust](../../tests/metrics_live.rs). |
| A view that only follows `next_delta` has the same totals and events as the ring. | **Tested** in Rust over random traffic with evictions and a reader that lags. No theorem says it. |
| Nine metrics from ten nodes keep the exact total of each node and region at a prefix that is over its limit, and for counters a used-up pool or budget costs only labels. | **Tested** in Rust with peer labels of low and high cardinality. No theorem says it. |
| A rounded edge with populated bounds still yields the correct cumulative increase, and neither an overflow nor a failed allocation looks like a reset. | **Tested** in Rust. |
| Folded histograms have the count of every bucket. | Also **tested** in Rust against a map of bucket counts. |
| A retry of a batch changes nothing, and Rust and wasm32 answer as Rattle's interpreter does. | **Tested** on [recorded scripts](mir/cases.txt) in Rust and [Node.js](../../tests/ring.mjs). |
| Rust and wasm32 make the same of hostile frames. | **Tested** by seeded mutations in Rust, whose answers Node.js repeats. |
<!-- /proven -->

The proof ends at the MIR: translations, allocators and JavaScript engines are tested. That the caller's keys are random and secret is an assumption. The crate has no foreign functions, clock, network or storage.
