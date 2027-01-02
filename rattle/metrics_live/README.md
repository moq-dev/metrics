# Live views of the hot ring

`metrics_live` answers Tier 1 queries. Each view follows the changes of a [`metrics_ring`](../metrics_ring/README.md) for one [canonical plan](../metrics_query/README.md), and gives a small binary frame every step. A sample costs the views its own series and group. A tick costs what is due and what changed. No step scans the series again.

## The engine

`Engine::new(ring, config, seed)` is the one reader of the ring's queue of changes. The caller draws the seed at random, as for the ring.

- `advance(ring, now)` takes in all changes and lets go of what is over by now. Call it often enough that the ring's queue doesn't overflow. A time that the ring would refuse as a jump of the clock is `Invalid` and changes nothing.
- `subscribe(ring, now, plan)` takes only an `AuthorizedPlan`. Plans with the same canonical bytes share a view, which is found by a SipHash-1-3 tag under the seed and then by comparing the bytes. `unsubscribe` gives up one place. A view without subscribers goes after `idle_grace_ms`. If a subscriber returns during that interval, the next frame is a keyframe.
- `absorb(ring, now)` only takes in the changes. A host that calls it after each batch loses none, however rarely it calls `advance`.
- `next_due(last)` goes through the views whose step is over, and `frame(id)` writes the next frame of one. An allocation refusal leaves the view due for the same frame. A type mismatch advances the step. Only due views check prefix marks. Each drain also checks tenant marks.

`LiveConfig` bounds views, groups, points of a series and of a view, events, windows and what waits in a tail. The maximum window is seven days, the query language limit. In a live engine each per-buffer limit must leave room for at least one 32-bit index per slot in a wasm32 vector, including the extra folded group or incoming event. The point budget across all series can use the full `u32` range. Historical queries can also use the full range for points per series because the store bounds them before evaluation.

Generated Rust and JavaScript use `subscribe_query`, which takes the text of a query and a grant.

The [evaluator](src/evaluator.rt), the [event log](src/log.rt) and the [tally of event counts](src/tally.rt) know nothing of a ring. [`metrics_serve`](../metrics_serve/README.md) feeds them from stored history, so its groups say what a view says.

A sorted list of keyed tags narrows a new series to plans for its exact metric name. The first point checks the full name, grant, scope, labels and signal type. Each ring slot then holds the matching view and member numbers, including excluded overflow and mismatches. A different series generation, changed subscriptions or a rebuild invalidates those numbers. Histogram readers and tails share one cursor-checked point lookup per delta.

Each `absorb` checks for changed tenant marks, including drains with no matching series. A view remembers them across steps longer than the ring window. It still walks the selected prefixes when a frame is due. A shared loss bucket can conservatively flag tenants with colliding hashes. The shared root never supplies a live mark.

An event or series can disappear between storage and delivery. Views skip missing keys and use the eviction's original scope and cursor to decide who missed data. A tail marks that scope, or the tenant if its prefix was pruned. A metric view removes the whole evicted series, so an unseen series changes no result there. Queue overflow still forces recovery with `LATE_OR_LAGGED`.

A separate sorted list routes stored events by keyed kind tag. Views and tails that accept any kind have their own list. Both paths check the full selector. Healthy readers advance past skipped events at the end of each drain. Evictions use the cursor at the start of the drain and reach every affected plan, including plans that never saw the key.

Event views backfill and recover from the ring's list for each selected prefix. An exact view follows one list. Direct and recursive views merge those lists in cursor order, keeping one head per nonempty list. They advance the cursor after each successful event so a retry can resume even if the log trimmed earlier identities.

## Tails

A reader that has everything up to a cursor goes on with a tail. [`metrics_store`](../metrics_store/README.md) uses one after it read the history of a range.

`subscribe_after(ring, now, plan, ring_epoch, after_cursor)` takes a cursor that `HotRing::seal` gave. One of another ring, or that no seal reached, is `Invalid`. `tail_frame(id)` gives a `TailFrame` once `is_due(id)`, which is every second, or every step of the plan if that is shorter. It has the points of each series and the events of the plan as the ring has them, and nothing is aggregated. Its `TailMeta` says which cursors it is of: all after `after` and up to `until`, where the next frame goes on.

Only the cursor says what is new. A sample that comes late is in the next frame whatever its time is, and nothing from before `after_cursor` is. `HotRing::seal` fixes what a frame has, so samples that are folded later get points of their own.

A tail belongs to one reader and is gone after `unsubscribe`. It keeps at most `max_pending` points and events between two frames. What is beyond that is left out, and the frame says `CARDINALITY_SHED`. Each mark of a frame is at its own scope. If changes were lost or memory failed, the tail is read from the ring again, and says `LATE_OR_LAGGED` once at the scope of the plan. An error of `tail_frame` loses nothing, as the next one goes on from the last.

## What a view says

A view depends only on what the ring got, and not on when the view saw it. One that followed every change says the same, bit for bit, as one that is made now. There are two exceptions, and flags for both. If the ring had no room for all points of a window, a view that saw them still counts them, and one that is made now has `CARDINALITY_SHED`. If a view has no room for all groups, those that came first have one, and the rest are in the folded one with `OVERFLOW_FOLDED`. All series of a name are in the same group, and a view that is built again keeps the names that it had.

| | Meaning at a time `T` |
| --- | --- |
| Window `w` | Points in `(T - w, T]`. Those of a peer whose clock is ahead wait until their time comes. |
| Active | The last point is newer than the last `EndOfSeries` and less than `stale` old. Only active series count. A group without any has no row. |
| `rate`, `increase` | The sum of all increases in the window. The ring has taken out resets already. A rate is that sum times 1,000 divided by `w` in milliseconds. |
| `raw`, `delta` | The newest gauge, and for `delta` minus the oldest one in the window. |
| `sum`, `avg` | Exact over any mix of integers and floats, and rounded once before it is divided. A result beyond the finite numbers is a row without a value. |
| `min`, `max` | Over the value of each active series. |
| `count` | Counters and gauges count as series, and histograms as their observations. A name with both adds both. |
| `count_distinct(label)` | Values of the label. All folded ones are one, and a series without the label adds none. |
| `histogram_quantile` | Of the merged buckets. A row without observations has no value. |
| `events(...)` | Each matching event once by `(scope, emitter_id, run_id, seq)`. The ring's events from before the view are in its first frame, and later keyframes have those that the ring still has. |
| `events(...)` with `count` | Events since the last frame. Each is in one step, and those from before the view in none. |

A series whose kind the plan has no meaning for is skipped and counted. If there are no others, `subscribe` and `frame` fail with `TypeMismatch`. So a tenant that sends a gauge under the name of a shared counter can't take the view away from the rest.

Metric group assignments and type checks follow ring membership. A silent series retains its group until ring eviction, even while its row is absent. The `folded` and `mismatched` counts and their flags include those series until then. Event counts keep the folded flag while the folded row exists. The `folded` field counts individual live events or historical batches folded in this step, with a minimum of one while the row remains visible at zero. A historical batch contributes its full event count to the row value.

Quantile views keep a [pool of sparse bucket runs](src/histogram.rt) for the points they may still need to subtract, even after ring eviction. Each point slot reuses its buffers up to twice the incoming run count per sign, bounded by 160. Replacing a wide point with a much narrower one releases the excess. A group grows two sorted buffers per sign as needed, also bounded by 160 runs each, and retains them across scale recovery. When offsets already cover a contiguous interval, only the incoming counts need updating. Otherwise a single pass combines the projected runs, folding observations into the common zero interval. Neither path allocates in proportion to offset distance. The frame uses the checked sketch quantile once per dirty group.

Taking a histogram of a coarser scale out again leaves the buckets of the others too coarse. If a finer scale is sure to fit, the next frame merges the group again from its series. With more than 80 buckets of one sign it may not fit, and only merging tells, so the next keyframe does that. Until then the quantiles have the error of the coarser scale.

### Quality

Every frame has the `DataQuality` of its values.

| Flag | When |
| --- | --- |
| `OVERFLOW_FOLDED` | An active overflow series is among those that count, or the view had no room for a group. |
| `OVERFLOW_EXCLUDED` | Active overflow may have samples of the plan, but doesn't say: a label of `where` is folded, or it is of a prefix above an exact scope. It isn't counted. |
| `CARDINALITY_SHED` | The ring lately refused samples or events at a prefix of the plan, or the view lacks a point that would count now, an event that no frame had, or, for a keyframe, one that the ring still has. Both kinds include drops recorded above the selected scope up to the tenant, since a child might have had no slot yet. The shared root is excluded. |
| `LATE_OR_LAGGED` | The view was built from the ring again since the last frame, because changes were lost or memory failed. |
| `TYPE_MISMATCH_SKIPPED` | Series were skipped for their kind. |


## Frames

A reader calls `Frame::decode` to check the header, text, masks and rows on the borrowed buffer. It copies only a valid frame, then reads the copy in place. All numbers are little-endian. Offsets are from the start of the frame, and columns follow each other in this order without gaps.

| Bytes | Field |
| --- | --- |
| 0 | `ML01` |
| 4 | Kind: 0 for groups, 1 for events |
| 5 | 1 for a keyframe |
| 6 | `DataQuality` bits, and a zero byte |
| 8, 16 | Sequence number and time in Unix milliseconds, `u64` |
| 24 | Rows, named rows, columns, removed rows, strings and bytes of text, `u32` each |
| 48 | Mismatched, folded and excluded series, `u32` each. For event rollups, the middle field counts live events or historical batches folded this step, at least one while the folded row is visible. |
| 60 | Offsets of the numbers, IDs, removed IDs, string ends, masks and text, and the size of the frame, `u32` each |
| 88 | Columns |

| Column | Groups | Events |
| --- | --- | --- |
| Numbers, 8 bytes each | A binary64 value for each row | Cursor, time, emitter, both halves of the run and sequence number of each row |
| IDs, `u32` | The number of each row | First string, labels and fields of each row |
| Removed IDs, `u32` | Rows to forget | |
| String ends, `u32`, padded to 8 bytes | The keys of each named row | Scope, kind, and the key and value of each label and field |
| Masks, `u64` words | A bit for each row that has a value, and then one for each key that is folded | |
| Text, UTF-8 | | |

A keyframe has all rows, and the first frame after a view is built is one. So is every `keyframe_every`th. Other frames have what changed since the one before, which has the sequence number below. A reader forgets the removed rows, then takes the named ones, which come first with their keys, and then the new values of rows that it knows. A folded key has an empty string and its bit, so no text that a peer sends looks like it. A label that a series doesn't have is an empty string without the bit.

## Cost

The [benchmark](../../tests/bench/live.rs) sends one sample per second for each of 10,000 series. Five alternating pairs on one Intel Core Ultra 7 270K Plus P-core with an exclusive Quest gate gave these medians [min, max] at e63088e5. Both executables used the `just bench-live` recipe with `--focused`. Spread apply includes expiry between ticks. The synchronized column measures expiry before the frames of the tick.

| Work | Before (3908f828) | With compact windows |
| --- | --- | --- |
| 20 views, spread apply, ns/sample | 842 [784, 892] | 305 [299, 339] |
| 20 views, synchronized expiry, µs | 3,383 [3,376, 3,860] | 691 [686, 700] |
| 100 views, spread apply, ns/sample | 867 [839, 910] | 304 [301, 328] |
| Frames, 20 spread, µs | 54 [54, 62] | 68 [67, 78] |
| Frames, 20 synchronized, µs | 68 [66, 76] | 72 [72, 73] |
| Frames, 100 spread, µs | 64 [62, 74] | 79 [79, 88] |

The 100-view run adds 80 distinct metrics without traffic. The [per-step measurements](https://github.com/moq-dev/metrics/pull/195) include runs with concurrent work on the machine. Those timings vary more.

For an ordered window no longer than the staleness interval, the oldest point is due before or at the time the series goes silent. Except for extrema, a view can then keep just the two edges, times, length and group in a 32-byte [window](src/member.rt) on x86-64. Each retained point occupies a reusable 40-byte slot in that view’s pool. The departing point carries the next deadline. A delta changes only the endpoints that moved. A current raw float gauge fits in a separate 32-byte record.

Each view keeps its own point limits, admissions and recovery. A chain starts with one current point. Late and future input, ends, joins and per-series pressure restore the ordered ring for that member. Eviction drains the chain in place. Restoring a long history can grow its buffer. The empty ring retains capacity, so a smaller working set can still cost more total memory.

Sums and counts take values out again in constant time. Merged buckets take work bounded by the run limit and scale range. Min and max keep one indexed binary heap per group. A member keeps a handle through value changes, including ties. Removing it recycles the handle. Distinct values, names and the ranks of `topk` are in [skip lists](src/order.rt) whose shape depends on the seed. `std`'s `BTreeMap` isn't used, since in the pinned Rattle nothing says that taking out of it ([kixel-ai/rattle#109](https://github.com/kixel-ai/rattle/issues/109)) and walking it ([#142](https://github.com/kixel-ai/rattle/issues/142)) can't abort without memory. Group lookup uses a keyed hash and compares full names, even for groups folded at the limit. Ordered names still supply keyframes and top-k by key.

The [timing wheel](src/wheel.rt) indexes the first differing hexadecimal digit of a deadline and the clock. Bitmaps skip empty levels and slots. A synchronized batch can drain directly. A coarse slot that may hide earlier deadlines splits into finer slots, down to one millisecond. Cancellation can cause an early wake, but a split moves every remaining deadline down at least one level.

## Proven and tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| No call panics, overflows, indexes out of bounds or has undefined behavior, for any ring, plan or bytes, and each one ends. | **Proven** by Rattle for the MIR of [the `.rt` sources](src), with `#![never_panics]` and `#![total]` on the whole crate and no `#[partial]`. |
| Lack of memory never aborts, and only the listed functions can allocate or free. | **Proven**. [Allows.antt](specs/Allows.antt) has `no_more` for everything, and `fallible_allocations` for each function by its name. |
| A series that a view counts is of a scope under both the grant's prefix and the plan's. | **Proven**. [`Evaluator::admit`](src/evaluator.rt) and [`Tally::add`](src/tally.rt), which are the only ways in, require it of each caller, and `standing` and `place_in` in [route.rt](src/route.rt) ensure it. |
| Views only run plans that were authorized. | By type: `Engine::subscribe` takes an `AuthorizedPlan`, which only `metrics_query` makes. |
| A view agrees with an independent scan on rows, value bits, order, quality flags and counts. | **Tested** in [Rust](../../tests/metrics_live.rs) with an evaluator of its own over random queries and traffic: resets, late and early samples, `EndOfSeries`, silence, evicted series, overflow, mixed kinds and a queue that overflows. No theorem says it. |
| Its values have the same bits as those of a view that is made now. | **Tested** in Rust over the same traffic, and for sums near the limits of binary64. No theorem says it. |
| Warm histogram merges and expiries reuse storage even across widely separated offsets. | **Tested** in Rust by refusing every allocation on those calls and checking quantile bits against the sketch. |
| Leaders and holders of an extremum that fall, end or go silent are replaced at once. | **Tested** in Rust. |
| A tally with pending counts never returns the idle sentinel. | **Proven** by the postconditions of [`has_news` and `idle_until`](src/tally.rt). |
| Loss reaches the affected tenant even before series membership is known. | **Tested** in [Rust](../../tests/metrics_live.rs) against a per-tenant model, with byte pressure, collisions, pruning, delayed frames and lag. |
| Each event comes once, also after lost changes and for an emitter that starts over, and is in one step of a count. | **Tested** in Rust. No theorem says it. |
| A refused allocation leaves `subscribe` and `frame` without effect. In `advance` it costs a view one rebuild, after which it says what it would have said. | **Tested** in Rust by refusing each allocation in turn, once and from then on. No theorem says it. |
| `Frame::decode` takes every frame of the engine and no part of one, and reading what it takes never fails. | **Tested** in Rust with every prefix of frames of each shape, and seeded mutations. That it never panics is proven. |
| A tail has each point and event of its plan after the cursor once, or says at the scope what it may lack, also after a refused allocation. | **Tested** in Rust with random traffic against a scan of the ring, and by refusing each allocation in turn. No theorem says it. |
| Rust and wasm32 answer as Rattle's interpreter does, and make the same of hostile frames and random scripts. | **Tested** on [recorded cases](mir/cases.txt) in Rust and [Node.js](../../tests/metrics_live.mjs), which repeats Rust's answers. |
<!-- /proven -->

The proof ends at the MIR: translations, allocators and JavaScript engines are tested. That the caller's seed is random and secret is an assumption. The crate has no foreign functions, clock, network or storage.
