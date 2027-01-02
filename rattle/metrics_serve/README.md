# Query tracks

`metrics_serve` answers a MoQ track that names a query. It takes the frames that [`metrics_store`](../metrics_store/README.md) reads, from history on into the live window, and gives timed groups. The crate does no I/O and has no clock. A host brings the transport, the store's reads and the time.

The numbers come from the code of [`metrics_live`](../metrics_live/README.md): its [evaluator](../metrics_live/src/evaluator.rt), [event log](../metrics_live/src/log.rt), [tally of events](../metrics_live/src/tally.rt) and frames. This crate only decides which points they get, at which time, and when a group goes out. So [what a view says](../metrics_live/README.md#what-a-view-says) is the same here, for windows, `prefix(n)`, folded labels, `topk` and quantiles alike. Equal rows of `topk` are told apart by the seed, so two hosts take the same ones only if they have the same.

## Tracks

A `TrackRouter` is for one scope, and knows two kinds of names:

| Track | What it asks for |
| --- | --- |
| `<scope>/.metrics/q/<base64url>` | The [canonical query](../metrics_query/README.md) that the name says |
| `<scope>/.metrics/view/<name>` | The query that the configuration gave that name with `add_preset` |

`resolve_for(path, access)` takes the validated [`ReadGrant`](../metrics_core/README.md) of the one who subscribes, each time. A path of another scope, a grant or role that doesn't allow the scope (including `.self` for `Tenant` and `Relay`), and a name that nobody gave are all `Unauthorized`, so the answer doesn't tell which it was. A preset is checked like the query that it stands for. Nothing is kept of who asked, so any host with the same configuration has the same tracks.

A subscriber gets the path of a preset from `preset_track(scope, name)`. It refuses whatever `add_preset` or `resolve_for` would, such as a name with a `/`.

`Views::subscribe(track, now_ms)` shares the live evaluator by canonical bytes after resolving each subscriber separately. SipHash-1-3 under the host seed locates candidates and an exact comparison decides equality. Unsubscribing the last viewer starts the idle grace. A rejoin continues the open group. The host keeps that group available from frame zero throughout the grace. There is no refresh request.

## Groups

The timescale is 1,000. Each metric or count step ends at `(k + 1) * every_ms - 1`. An epoch has `keyframe_every` whole steps, reduced to fit 30 seconds when possible. For a step longer than 30 seconds the epoch is one step. Raw events use the same epoch grid and batch events with equal millisecond timestamps together. New batches contain only new events. A raw group ends explicitly one millisecond after its last batch.

| Host event | Meaning |
| --- | --- |
| `StartGroup` | Open the group at its first emitted timestamp. Publish the included full ML01 keyframe as frame zero. The predecessor is unknown on a cold start. |
| `AppendFrame` | Append an ML01 delta at the supplied index and timestamp to that group. |
| `EndGroup` | Close implicitly while state persists, or explicitly at the exclusive end of the last active interval. A removal delta can clear the rows before the epoch ends. If they return in the same epoch they continue in that group. |
| `EmptySpan` | A half-open gap in a closed request. Keep this local until the transport can represent it. |

ML01's sequence field now counts frames within the group. `read_header` returns `frame_index` and `frame_ts_ms`. The group key comes from the transport. A reader expecting one payload per group sees only full snapshots if it reads only frame zero. A reader requiring stream-wide continuity sees a sequence reset at each new group.

Never splice deltas from different evaluations or publisher identities. A step already delivered cannot change. A late point can therefore affect the next live frame and an earlier replay frame. If it makes an earlier step active for the first time, even the first-active key can differ. Use `live_boundary()` as the exclusive end of a preceding FETCH so the entire open epoch belongs to one evaluation. While the track is quiet this is the start of the epoch containing its next step. Consume that live group from frame zero.

## How a host uses it

1. Resolve the track with the subscriber's `ReadGrant`. Use `Views::subscribe` and `open_view` for live reads. For historical reads use `FetchCursor::open` with a closed range and `open_source`. Each request has its own cursor and consumes no shared live slot.
2. Complete the store listing and page reads. The store seals a cursor, includes the unflushed ring at that cut, and attaches a live tail only for a subscription. For a durable single writer, a live range wholly inside the unflushed window beyond any possible older block needs no listing. A fresh process accounts for accepted future timestamps. A replicated store must still check its shared listing. Read the preceding window to prime the epoch, including blocks flushed before a restart.
3. Push the store answer, then poll until there is no event. Check `cut_quality()` even if there are no frames. A range-wide mark alone has no timestamp, so it annotates actual frames and prevents gap proofs for that cut. A subscription stops at its opening time before taking the tail, even if reading blocks took several steps.
4. FETCH returns whole intersecting groups. Apply playback bounds after decoding, since a group can begin before the requested start or continue past the end. A cut through an unfinished epoch gives only the completed steps as of the cut and **no EndGroup**. Never cache that prefix as a finished group. No gap extends past the cut.
5. While `wants_frame` holds, push any available tail frame before polling the clock. A wrong store cursor or sequence is refused without changing state. After allocation refusal retry the pending publication unless `is_broken` requires a fresh evaluation.
6. Cancel store readers returned by `expire` after the grace.

Each view holds at most one store-bounded warmup answer. Each eligible observation goes straight into its evaluator step in cursor order, even for a long step. Tail frames with later observations share `max_pending` points, ends and events. A raw batch larger than that budget fails as a whole. No queue of encoded frames accumulates in the publisher.

## Catalog

`CatalogGroup::snapshot` makes one implicitly ended frame from a router and the current ring. The caller supplies the requesting principal's `ReadGrant`. The store refuses reads while an append is tentative. The encoder checks the router before allocation, filters names by both grant and broadcast prefix, and never lists ended series or label values. The distinct metric and event types must fit `max_series` and `live.max_events`. The configured presets already fit `MAX_PRESETS`.

The frame starts with ASCII `MC01`. Each entry has a one-byte tag, a little-endian u16 byte length and UTF-8 text. The end of the frame ends the list. Preset tracks (`view/<name>`, tag 0) come in configuration order, followed by distinct schemas sorted by tag and name. Tag 1 is an event kind. Tags 2–4 are delta integer, float and histogram, 5–7 are their cumulative counterparts, and 8–9 are integer and float gauges.

## Proven and tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| No call panics, overflows, indexes out of bounds or has undefined behavior, for any path, frame, time or bytes, and each one ends. | **Proven** by Rattle for the MIR of [the `.rt` sources](src), with `#![never_panics]` and `#![total]` on the whole crate. |
| Lack of memory never aborts, and only the listed functions can allocate or free. `read_header` isn't one of them. | **Proven**. [Allows.antt](specs/Allows.antt) has `no_more` for everything, and `fallible_allocations` for each function by its name. |
| A track that was resolved has the grant of its subscriber, that grant covers the scope of its query, and non-`System` roles never resolve `.self` or its descendants, for queries and presets alike. | **Proven** as `granted`, `contained` and `non_system` of [`resolve_for`](src/tracks.rt). |
| The track of a preset is its scope, `/.metrics/view/` and its name, and nothing else. | **Proven** as the contract of [`preset_track`](src/tracks.rt). That the name has no `/` and isn't `.` or `..` is **tested**, in Rust and wasm32 against `add_preset` and `resolve_for`. |
| Every series that a view counts is of a scope under both the grant's prefix and the plan's, whatever frame the store gave. | **Proven**. `Evaluator::admit` and `Tally::add` of `metrics_live` require it of each caller, and [`standing_of` and `is_counted`](src/feed.rt) ensure it. |
| So is every event that `event_of` lets through. | **Proven** as `granted` and `selected` of [`event_of`](src/feed.rt). That a view takes its events from nowhere else is plain to see in [`feed_events`](src/view.rt), and no theorem says it. |
| Frame timestamps strictly increase, a known predecessor is smaller than the new key, only frame zero carries the ML01 keyframe bit, and the encoded timestamp and index agree with the event, including the key of frame zero. | **Proven** by `grows`, `first` and `delta` on [`poll`](src/stream.rt) and [`publish`](src/progress.rt). The independent reader is **tested** against the encoder. |
| Every schema scope accepted by the catalog filter lies under both prefixes and excludes system scopes for non-system readers. | **Proven** by [`visible`](../metrics_store/src/schema.rt). The encoding and use of that filter are **tested**. |
| A frame of the store is only taken if it goes on from the cursor of the last, and that cursor never goes back. | **Proven** as `stitched` and `cursors` of [`Progress::accept`](src/progress.rt), and `cursors` of `QueryStream::push`. |
| At the end of each step a reader of the groups has what a live view of the same samples says: names, values and events, and at least its quality flags. | **Tested** in [Rust](../../tests/metrics_serve.rs) with random traffic against a `metrics_live` engine that never saw the store: every aggregate, rates, `prefix(n)`, `topk`, negative and fractional gauges, histograms, resets, late samples, `EndOfSeries`, events and their counts, from flushed and compacted blocks into the live tail. No theorem says it. |
| Raw blocks and their rollups give the same groups. | **Tested** in Rust for minutes against a live engine, and for the sums of hours against those. |
| A reader who starts at any keyframe has the same as one who saw all groups. | **Tested** in Rust. |
| All names of a query share a key and a view, and a view goes after the grace and not before. | **Tested** in Rust and wasm32. |
| A refused allocation changes no router and no pool, and a stream goes on with the same groups or says that it is broken. | **Tested** in Rust by refusing allocations in turn. |
| `read_header` agrees with `Frame::decode` on all that this takes. | **Tested** in Rust with every prefix of a group and seeded mutations. |
| Rust and wasm32 give the same groups, byte for byte. | **Tested** in [Node.js](../../tests/metrics_serve.mjs), which repeats the store, its flushes and compaction, and every stream over them. Both read the same [recorded groups](../../tests/fixtures/metrics_serve_timed_group.hex). |
<!-- /proven -->

The proof ends at the MIR: translations, allocators and JavaScript engines are tested. That the caller's seed is random and secret is an assumption, and so is that the host opened the store's reader for this very stream.

## Checks

`just prove` checks the committed MIR hashes on Linux. `just test-crate metrics_serve metrics_serve --include-tests` runs the tests above. `METRICS_FUZZ_ITERS=300` runs more of the random ones, and `METRICS_RECORD=1` records the fixture again.
