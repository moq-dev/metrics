# Query tracks

`metrics_serve` answers a MoQ track that names a query. It takes the frames that [`metrics_store`](../metrics_store/README.md) reads, from history on into the live window, and gives timed groups. The crate does no I/O and has no clock. A host brings the transport, the store's reads and the time.

The numbers come from the code of [`metrics_live`](../metrics_live/README.md): its [evaluator](../metrics_live/src/evaluator.rt), [event log](../metrics_live/src/log.rt), [tally of events](../metrics_live/src/tally.rt) and frames. This crate only decides which points they get, at which time, and when a group goes out. So [what a view says](../metrics_live/README.md#what-a-view-says) is the same here, for windows, `prefix(n)`, folded labels, `topk` and quantiles alike. Equal rows of `topk` are told apart by the seed, so two hosts take the same ones only if they have the same.

## Tracks

A `TrackRouter` handles the hidden broadcast `.metrics/<scope>` for one scope. The separate root lets a relay mount read access without claiming the media broadcast at `<scope>`. The router resolves two kinds of tracks.

| Track | What it asks for |
| --- | --- |
| `q/<base64url>` | The [canonical query](../metrics_query/README.md) that the name says |
| `view/<name>` | The query that the configuration gave that name with `add_preset` |

`resolve_for(broadcast, track, access)` takes the validated [`ReadGrant`](../metrics_core/README.md) of the one who subscribes, each time. A path of another scope, a grant or role that doesn't allow the scope (including `.self` for `Tenant` and `Relay`), and a name that nobody gave are all `Unauthorized`, so the answer doesn't tell which it was. A preset is checked like the query that it stands for. Nothing is kept of who asked, so any host with the same configuration has the same tracks.

A subscriber gets the broadcast and track of a preset from `preset_track(scope, name)`. It rejects a name with a `/` and a scope that exceeds the broadcast limits. The name `catalog` is reserved for discovery and does not resolve to a query.

`Views` shares the streams. Live subscribers of the same canonical bytes have one view, whichever name they used. It is found by a SipHash-1-3 key under the host's seed, and then by comparing the bytes. Closed ranges are shared until the first group is out. A view without subscribers works out nothing, and `expire` ends it after `idle_grace_ms`. Whoever comes back before that gets a keyframe with the next step. `ServeConfig` bounds the views, and the series, groups, points and events of each.

## Groups

A group is an [`ML01` frame](../metrics_live/README.md#frames) as it is, with nothing around it. The track has `TIMESCALE` 1,000, and the time of a group is the one in its frame, in Unix milliseconds. `read_header` gives the time, sequence number, `DataQuality` and whether it is a keyframe, without reading the rows. `metrics_live::Frame` reads those.

- Each step of the plan has at most one group, but for raw events. For history that is the last millisecond of the step, where the store puts what it rolled up, so raw blocks, minutes and hours give the same rows at the same times. After that it is the time of the host's tick.
- The time and the sequence number grow with every group, also from history to live, and also if the clock goes back.
- A step in which nothing changes has no group. Long gaps cost nothing.
- As long as there are rows, there is a keyframe in every `keyframe_every` steps, with all that a new reader has to know, even if nothing changed. The first group after there were no rows is one too. The groups between have only what changed.
- Raw events that are too many for one group go into more of them, each with a time of its own, so history lacks none. The live tail has the bound of a live view, and says `CARDINALITY_SHED` beyond it.
- A count of events starts with the range. Every other window is full from the first step, since the store is asked for that much more.

What the store says is wrong or missing at the selected scopes stays in the quality of all groups that it can still matter to, and for a step after that.

## How a host uses it

1. `subscribe` a resolved track with a range. If the view is new, `open_view` opens the reader of the store.
2. Read history through that reader, as `metrics_store` says, and `push` the frame.
3. `poll` until nothing comes. History comes as fast as the host asks.
4. While `wants_frame` holds, `push` what the store's `poll` has, and then `poll` again. A step goes without what comes after it.
5. After `unsubscribe`, ask `expire` at `next_expiry_ms`, and cancel the readers of the views that it gives.

`push` takes only the frame that goes on where the last one ended. Any other is `Invalid` and changes nothing. If memory is short, `poll` either can be called again or the stream `is_broken`, and then the host opens it anew.

## Proven and tested

<!-- proven -->
| Claim | How we know |
| --- | --- |
| No call panics, overflows, indexes out of bounds or has undefined behavior, for any path, frame, time or bytes, and each one ends. | **Proven** by Rattle for the MIR of [the `.rt` sources](src), with `#![never_panics]` and `#![total]` on the whole crate. |
| Lack of memory never aborts, and only the listed functions can allocate or free. `read_header` isn't one of them. | **Proven**. [Allows.antt](specs/Allows.antt) has `no_more` for everything, and `fallible_allocations` for each function by its name. |
| A track that was resolved has the grant of its subscriber, that grant covers the scope of its query, and non-`System` roles never resolve `.self` or its descendants, for queries and presets alike. | **Proven** as `granted`, `contained` and `non_system` of [`resolve_for`](src/tracks.rt). |
| A preset has exactly the broadcast `.metrics/<scope>` and track `view/<name>`, within both wire limits. | **Proven** as the contract of [`preset_track`](src/tracks.rt). That the name has no `/` and isn't `.` or `..` is **tested**, in Rust and wasm32 against `add_preset` and `resolve_for`. |
| Every series that a view counts is of a scope under both the grant's prefix and the plan's, whatever frame the store gave. | **Proven**. `Evaluator::admit` and `Tally::add` of `metrics_live` require it of each caller, and [`standing_of` and `is_counted`](src/feed.rt) ensure it. |
| So is every event that `event_of` lets through. | **Proven** as `granted` and `selected` of [`event_of`](src/feed.rt). That a view takes its events from nowhere else is plain to see in [`feed_events`](src/view.rt), and no theorem says it. |
| Each group that `poll` gives is later than all before it, over history, the handoff and the live tail, whatever the clock says. | **Proven** as `grows` and `strictly` of [`QueryStream::poll`](src/stream.rt) for the time that the stream notes. That the frame has that time in it is **tested**. |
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
