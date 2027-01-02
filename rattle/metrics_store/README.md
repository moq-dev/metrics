# Durable tiers

`metrics_store` keeps what the [live window](../metrics_ring/README.md) forgets. It decides what a crash may lose, flushes the window into immutable [blocks](../metrics_block/README.md), takes history that is too old for the window, and names, caches and [compacts](../metrics_compact/README.md) the blocks. The crate does no I/O. The [journal and recovery driver](src/driver.rt), [range cursor](src/fetch.rt) and [compaction loop](src/rewrite.rt) order operations for the [Linux server](../metrics_server/src/store.rt), the [in-memory simulator](../metrics_server_core/src/sim.rt) and [crash tests](../../tests/metrics_store/host.rs). The simulator uses identity compression.

## Two ways to be safe

There is no default. `StoreConfig::new` takes a `DurabilityMode`:

| Mode | A batch counts once | A crash loses |
| --- | --- | --- |
| `DurableFrameLog` | its resolved envelope is in the synced log | Nothing that was acknowledged |
| `HaMicroBlockOnly { ha_confirmed: true }` | the window has it | What came since the last flush, so a second collector has to take the same batches. `false` is refused |

The test adapter reports four possible outcomes for an append.

- `Committed`: it counts.
- `Duplicate`: it counted before.
- `Refused`: nothing of it was written. All checks of its grant, role, repeats, clock and room come before the first byte.
- `Ambiguous`: a write failed, and the record may come back with the log. The sender may only send the very same batch again. Before the log goes on, the driver cuts the record off.

## Appending an envelope

Start with `prepare_or_flush`. It checks authorization and repeats even when the span needs a flush. A returned record is ready to write. On `None`, flush once and call `prepare` once with the same envelope. Only `prepare` determines whether the envelope fits. It applies each fresh frame once, journals the live changes and cumulative coverage, then encodes one [v5 record](src/record.rt) from those results. A refusal undoes the whole envelope. The initial sweep may still remove expired data and advance the collector clock. A flushed, ended series may give up its slot. A flushed point releases its bytes and a folded point pays only for the merged buckets.

In logged mode the host calls `Journal::append`, writes the prepared record and acknowledges the synced length with `appended`. On any error it calls `abort_append`. Only the journal decides whether repair is needed. After acknowledgement, or immediately in memory-only mode, the host calls `commit_append` to publish live deltas, history rows, deduplication and the footer charge. The reader queue drains once per fresh frame with that frame’s marks. Commit makes no placement decisions. The coverage undo buffer keeps its capacity for the next append. If publishing runs out of memory the engine halts. Readers cannot take a new cut or poll a subscription during a pending write.

The store pins unflushed points and events through expiry and pressure. When placement would evict one, `prepare` undoes the envelope, marks the span full and returns `Backpressure`. If publication fails, the host returns `Backpressure` and the sender can retry the same IDs. If the envelope alone would evict its own entries, `Limit` tells the sender to split it. Recovery can still read a log larger than the ring because it builds blocks directly.

## The directory

| File | What it has |
| --- | --- |
| `<first record>.log` | One framed record per accepted envelope, with its sequence number, collector time and resolved contributions |
| `<flush>.flush` | All blocks of one flush and its checkpoint. This file is the commit point |
| `checkpoint` | The checkpoint of the last flush whose blocks are all in the object store |
| `lock` | Keeps a second process out |

Before appending, the host asks `Journal::append` to reserve a segment and mark it torn. Only a successful synced write gets `appended`. Otherwise `repair` gives the last whole length. Truncate to that length, remove an empty segment, then call `repaired`. A failed repair still blocks writes and flushes.

`Journal::next` gives one operation at a time. Supply compressed pages to the engine and call `persisted` only after each successful durable write. A flush seals the window once, compresses the pages, writes the flush file, stores each block under its name if nothing has that name yet, and replaces the checkpoint. Only then does it tell the ring that the span is stored, and removes the log that the flush covers. After an error the next call goes on with the same bytes where the last one stopped, and until then new batches are refused.

The checkpoint records the write order. The [MB04 tags](../metrics_block/README.md) for write spans require a reader that supports them. Existing MB04 blocks remain readable.

Every flush reserves two consecutive write ordinals. The first is the greater of the clock in milliseconds and one past the last reserved ordinal. All live partitions, including refusal-only blocks, take the first. Staged history takes the second because a timestamp that has left the live window stays outside it. Recovery folds the log through the same seal, preserving order within each part. Overflow returns `Limit`. With an intact checkpoint even multiple flushes in one millisecond remain ordered. After loss or restoration of the directory, new writes win over surviving objects only when the clock has advanced past their ordinals. A clock rollback or a restart before it catches up can violate that assumption. Give each replica its own directory and object prefix.

### Records and checkpoints

**Back up the stopped data directory before upgrading.** The writer uses log v5 and checkpoint v4. Recovery reads checkpoints v1–v4 and replays outstanding v3–v5 logs. It rejects newer versions before changing files. Flush outstanding v1 and v2 records with the old writer first. Downgrading after the first new write requires restoring the pre-upgrade backup and loses later writes.

Both formats use a little-endian 32-bit length, its complement, the payload and a CRC-32C of the payload. The [version decoder](src/format.rt) distinguishes the following layouts.

A log payload starts with the sequence and collector time (two 64-bit integers). In v1 the next 32 bits give a nonempty frame source's length. From v2 onward they are zero and the next byte is the log version. V3 has no owner, including for legacy HTTP requests. V4 is HTTP only and adds a length-prefixed authenticated owner after the version. V5 moves the request flag before the emitter. When set, the flag is followed by the owner and requires a digest and expiry after the emitter count. An empty owner identifies an unrestricted HTTP grant. Internal records clear the flag and omit the owner.

The [record](src/record.rt) stores the resulting emitter runs and batch windows, active emitter count and optional request digest and expiry. A skipped frame takes one byte. Each fresh frame records its sample and event outcomes in input order. A kept or folded point refers to a target defined on first use in this envelope, with kind, overflow class, scope, metric, stamped labels and any latest cumulative snapshot. Point times are distances from the collector time and intervals are distances from the sample. Rows carry resolved increases and resets. Ends name the matched kinds. Drops and folds retain the marked prefix. From v3 onward, a cardinality drop names a group by a dense varint local to its frame. First use defines the marked prefix and, if empty, the refused tenant. Each dropped point carries its own 64-bit timestamp. A dropped event has the same prefix, optional tenant and timestamp without a group ID. Kept events carry their fields and identity. Resolved history follows with its own ranges, imports, marks and rows. Next come the edits to cumulative coverage in application order.

An HTTP write in v4 or v5 that retires owner tables ends with one extra positive 32-bit count after the coverage edits. Replay retires exactly that many tables with expired requests, oldest sender first with ties broken by ascending owner name, excluding the destination. It never reapplies the new configuration to that decision.

[Checkpoints](src/engine.rt) v2–v4 begin with a version byte and four little-endian 64-bit integers, in order `flushed`, `covered`, `sealed_ms` and `written`. The last ordinal handed out is `written`. Recovery takes the greater of it and `sealed_ms`, including for earlier v2 and v3 checkpoints with zero and v1 checkpoints without it. The native deduplication table follows. V3 and v4 then store a 32-bit count of HTTP tables sorted by full owner name. Each has a length-prefixed name and the same table format. Entries preserve insertion order, including ties. V1 and v2 have only the native table. Existing requests in those tables still participate in duplicate checks. Each coverage entry keeps the first and last snapshots and whether the stream ended. Live snapshots at the same timestamp replace one another in log order. A v1 checkpoint lacks `written` and the ended flag. The reader treats those streams as open.

Each v4 checkpoint entry and v5 log edit has another boolean byte after the ended flag. A reset inside the span stops an earlier start time from carrying over to the last total. The endpoints alone cannot tell whether a counter fell and then grew past the first total. For older checkpoints and records the reader keeps explicit starts and assumes a reset is possible.

Neither flag says which snapshot supplied the start. Recovery keeps the start for recognizing a repeated lifetime, but treats it as unconfirmed until a new snapshot supplies its own start. This applies to baselines from blocks as well as checkpoints and logs.

## After a crash

Pass every regular filename to `Recovery::discover` before touching any staging file. Reject non-files and unrecognized names. `Recovery::advance` takes the result of one operation and asks for the next. Only a missing checkpoint means absence. A failed read stops recovery. Discard the recovery, journal and engine together on failure.

1. Restore the newest flush file's checkpoint. Check the sequence and checksum of every complete log record before changing any files. Skip covered records, including v1 and v2. **Flush outstanding v1 or v2 records with the old writer before upgrading.** Recovery refuses uncovered older records before changing files. V1 lacks the placement decisions. V2 lacks the tenant of a refusal at the root and the timestamps of refused items.
2. Decode uncovered v3–v5 records directly into live and history rows in log order. Lengths used for reservations must fit the remaining checked payload. Temporary storage scales with the log and recent flush files. Recovery never applies a batch to the ring or admits its history again.
3. Discard staging files, truncate only a torn final record and finish publishing a previous flush if necessary. Publish all uncovered records as one flush, with a fresh epoch for live blocks and separate history blocks. A crash after writing that flush resumes publication of its exact bytes.
4. Start with no recovered samples or events in the window. Coverage supplies cumulative baselines on demand. When coverage has forgotten streams, recent flush files can seed their baselines, newest first. Each flush seals live blocks before history. Only blocks with ring cursors supply live baselines, even for older flush files that put history first. Retire covered segments only after publication.

The window keeps `window_ms`, 15 minutes if nothing else is said, and a flush has to come more often than that.

The store's clock doesn't go back over a restart, even if the host's does. A clock that is far ahead is refused as `ClockJump` until `advance_clock` is called.

## History

Samples and events that are older than the window go into blocks of their own, which name no cursor of the ring but the digest of `(emitter, run, batch)`. `ingest_historical` is `append` with a flush right after. With a log, the answer stays `Committed` if only that flush fails, and `last_error` says why.

Cumulative snapshots become increases on the way in, so blocks and compaction only ever add up. The store knows from when to when each stream is counted. A snapshot from in between adds nothing, an earlier one reaches up to the first, and a later one goes on from the last. The live window goes on from there too. Within an import, `SnapshotTable` reckons increases from neighbors in time, whatever order or batches the snapshots came in. If two give different values for one time, the first stays and the scope is marked.

A start carried forward from an earlier snapshot can identify a repeated lifetime but cannot prove a restart. If the last total has no confirmed start, a newly reported start at or before its timestamp may already have contributed to that total. For a nondecreasing total, both live and historical ingest count only the difference and mark the scope `LATE_OR_LAGGED`. A decrease still signals a reset and adds nothing under the same start. A start after the last timestamp opens a new lifetime.

The writer takes the anchors for every stream in a historical frame before updating coverage. It records end-only streams first, so a closure that no longer fits in coverage advances the durable watermark before the new totals are installed.

If a newer historical histogram outgrows the ring, the store still commits the import. The ring discards the old buckets and remembers the time of the new snapshot. The next live report of that lifetime supplies a baseline and adds zero. Growth since the import may be lost, so the store marks the scope `LATE_OR_LAGGED`. Aborting the write restores the old snapshot and budget.

Live uncertainty reaches current followers on their next frame. The stored warning uses the input batch digest even if it is the only item outside the ring. This lets a range reader or compaction identify its source after a flush or a restart.

The first end closes a cumulative span even when the marker comes in its own import. Further ends count as handled but add no closing row until an accepted snapshot reopens the stream. The first snapshot without a start after an end supplies a new baseline. When the previous start is unknown, an explicit start must be later than the end to identify a new lifetime.

Within a frame the earliest closing time wins. Across frames the first closing end to arrive wins. An earlier marker that arrives later breaks continuity inside the counted span, but cannot move the boundary back because the closed anchor no longer holds the time of the last total. This also applies to ends dropped as late by the live window. An untyped end breaks continuity separately for each matching span that contains it. For example, if an end at 27 arrives before one at 25 in a separate frame, a start at 26 cannot establish a new lifetime after 27.

After the first anchor and through a closing end, later imports add nothing and receive a `LATE_OR_LAGGED` mark. The mark also applies strictly between the anchors after a reset or restart, or when an older store left continuity unknown. An end carries no total and the store keeps no interior snapshots. It cannot distinguish a late contribution from an already counted snapshot repeated under a new batch identity. A recognized batch retry still returns `Duplicate` without adding a mark.

What can't be told is never counted twice:

- `max_coverage_bytes` bounds how many streams are known. A snapshot of a stream that was let go, from before that, is left out and marked `LATE_OR_LAGGED`.
- A store that starts in an empty directory counts each lifetime from its start.
- Of each emitter, the last two runs are known, with the last 128 batches of each. Admission checks each frame against the original runs and the preceding frames of its envelope. A stale batch refuses the entire envelope before logging. `max_emitters` bounds the emitters, and as many again are kept after that. Promoting an emitter frees its own slot in that second table.
- For HTTP writes, `max_emitters` and `max_requests` apply separately to each authenticated top-level prefix, including a single empty owner for unrestricted grants. A full table refuses new digests or protected sender replacements before append. Lookup includes old owners so moving a credential cannot bypass a live retry. A retired table is reusable only after every request and sender has expired. New writes use at most twice `max_push_tenants` owner tables so a whole policy can rotate. Recovery accepts the checkpoint's 32-bit table count within the framed payload (at least 24 bytes per table). Lowering the setting can temporarily leave more tables than this admission budget. Duplicate checks still run before refusing a fresh write that cannot fit.

## Objects

Blocks are `<tenant>/<resolution>/<start>-<end>-<hash>.blk`, with 19 digits for each time, so a listing is in order of time. The tenant is the first segment of the scopes in it. Characters that a file system may not take are escaped, and what no tenant has is in `%root/`. A block is written only if its name is free. If the name is taken, the bytes have to be the same.

The test helper `delete_tenant` removes the objects of a tenant and empties the cache. It doesn't touch the window, the log or the flush files, which have copies of recent blocks for about two windows. Stop the tenant's ingest first, and delete again after that time.

`compact` merges and rolls up the blocks of one tenant and deletes what was replaced or is too old. A block that a [reader](#range-reads) holds stays until the last one is through. `stranded` blocks are worth an alarm.

`BlockCache` charges the retained capacity of the key, block bytes and decoded index. This budget excludes slot storage and temporary allocations. It evicts the least recently used blocks before admitting a replacement. Page reads borrow the cached directory. A query takes its own copy so eviction can proceed while the query runs. `check_block` says whether the bytes of an object are those that its name promises, for a host that reads objects itself.

## Range reads

A reader gets every sample and event of a range once, whichever tier has it, and a live range goes on into the window without a gap. The host offers keys to the engine and executes its reads. The test adapter groups those steps into the calls below.

| Call | What it gives |
| --- | --- |
| `query(plan, range, config, now)` | One `RangeFrame` with all up to now. The plan is an `AuthorizedPlan` |
| `scan_raw_series(scan, range, config, now)` | The same for a `RawScan`, which PromQL and root operators use |
| `subscribe(plan, range, config, now)` | A `StreamId` for a live range |
| `next_frame(id, now)` | History first, and then what came since, about once a second. Nothing if none is due |
| `unsubscribe(id)` | Ends it |

`config` is the `CompactConfig` that `compact` has. A `RangeFrame` has points and not results: the increases of counters and histograms, gauges, events and event counts, each by its series. `series_id` is the same for a series in every frame of a stream. The caller evaluates `rate`, `sum` and the like, so for a full first window it has to ask from one window earlier.

The reader seals the ring even for a historical query, so its cursor always identifies the cut. If the unflushed timestamps and marks cannot overlap the range, it builds no ring block. Otherwise it copies only candidate series and events into the snapshot. A durable flush still takes the entire cut.

A reader gives the unflushed cut the next available ordinal without consuming it. [Gauge order](../metrics_compact/README.md#what-counts-once) then holds through publication, restart and compaction. Ordered columns remember each change of ordinal while a later overlap can still force a merge. Each tenant and the root rank their own legacy blocks.

For label equality the reader starts from the shortest posting. It also checks overflow and folded headers that can affect quality, including those above the selected scope. The reader verifies the scope, metric, kind and all predicates before requesting a page. This assumes complete postings from the block writer, as described by [metrics_block](../metrics_block/README.md).

### Which tier answers

The coarsest tier that fits is read, and what it doesn't have yet comes from finer blocks and the window. A tier fits if its width divides the step, the window and both ends of the range, and if it still keeps the start of the range. `RetentionHorizons` gives the normal cutoff from the clock and the retention windows. The [expiry record](src/expiry.rt) also rules out each tier that lost data in the range, even across a backward clock correction. An all-scope read checks every partition. A scoped read checks its tenant and reports `LATE_OR_LAGGED` if the shared root it consults for overflow has a loss at the chosen tier.

Each partition keeps up to 64 disjoint half-open spans per tier. For each block being deleted, check its tier and each coarser tier. Record its time span only where the surviving blocks of that tier and finer tiers lack a source. A merge or repeated flush loses nothing. When a list fills, bridge the smallest gap, which can conservatively refuse an intact interval. A coarser rollup crossing a recorded loss cannot establish another gap outside that loss. Live checks end at the query clock. History still includes samples ahead of that clock through the cursor cut.

Older writers deleted blocks without a record. When raw or minutes lose sources, the store checks for coarser rollups that already lacked those sources before this deletion. It skips rollups overlapping an earlier recorded loss. For raw, it uses the minutes to locate the gap when raw and minutes together still cover an hour. For each remaining incomplete rollup starting before the deletion-time cutoff, it records only the part before that cutoff. A rollup starting at or after the cutoff keeps its normal provenance check unless a new span overlaps it, in which case the store records the whole rollup.

This cannot reconstruct every pre-upgrade gap that only an earlier clock or a longer retention window would reveal. A wide merged minute block can make a held raw block inside its span unavailable at raw resolution while coarser tiers still answer. An old rollup spanning a clock jump can also cause an intact interval to be refused if its first recorded loss happens on the future clock.

- Some questions need each sample: events as they are, `delta`, and scans for `Raw`, `Delta` or `Irate`. Only raw blocks and the window answer those.
- A gauge that was rolled up counts as the last sample of its bucket, at the time of that.
- If no tier fits, the answer is `ResolutionUnavailable`. It is never a coarser one than was asked for.

### Each sample once

Only provenance says what is in a block, and its times don't. A raw block may be a merge of many flushes, each of which has a rollup of its own. So the reader also takes in the rollups over the whole span of each raw block, even where they are outside of the range, and skips a block if what it has is replaced or covered. This holds while blocks and all that they were merged from are there together, as after a compaction that was cut off.

Events are told apart by `(scope, emitter_id, run_id, seq)`. A count adds the numbers of rollups to the events of raw blocks and the window. It reads the raw events that a rollup counted as well, so one of those that comes again isn't counted again. There are two limits:

- A rollup only has a number. If a sender repeats an event in another batch after the window let go of the first one, and both were rolled up apart, a count has both. Events as they are have it once.
- A block that shares only some of its sources with others can't be taken apart. It is left out, and the frame has `LATE_OR_LAGGED`. Compaction reports such a block as `stranded`, and a store never makes one.

### From history to live

One seal of the window cuts between the two. History covers cursors through the seal and later frames cover the cursors after it. A cursor for a marks-only envelope has no sample or event. So a sample that comes late is in the next frame. `RangeMeta` has the span of cursors of each frame, and `handoff_ms`, which is one past the latest time so far and never falls.

A live frame may have events that history had already, if a sender repeats them after a restart. The reader remembers those of the last window and leaves them out. Samples that are too old when admitted go straight to blocks. A sample admitted inside the window may remain in the ring after it ages out until its cursor is flushed, while live views and range readers still apply their query horizon. After the flush, the sample is in the block and may remain in the ring until a later append drops it. Ask again to see it.

### Quality

Each mark of a frame is at its own scope, and what is wrong at a scope that has nothing to do with the selected ones isn't in it. What was folded above the selected scopes is `OVERFLOW_EXCLUDED` if it may have samples of the plan. A series whose kind the plan has no meaning for is skipped with `TYPE_MISMATCH_SKIPPED`, and `TypeMismatch` is the answer if there are no others.

A refused sample that exceeded a cardinality limit contributes `CARDINALITY_SHED`. A refused event contributes `LATE_OR_LAGGED`. Range reads and flushes use the same [partition selection](src/flush.rt). While the tenant's prefix survives, the ring's more specific mark keeps siblings exact. If that prefix disappears or the mark landed at the root, the [store](src/refused.rt) marks the tenant itself, even if it gained a prefix later. Refused item timestamps extend the partition's range. As with other block marks, a warning covers the whole block and gives no count.

A tenant with only refusals gets one raw block in its own partition. The footer charge for each group or event covers a scope and at least 105 bytes of metadata, bounding the number and total name length of pending entries. They share the usual 32 MiB flush threshold and 64 MiB admission bound. Only an unrestricted root scan sees anonymous root marks alongside named marks. Older blocks retain only the attribution they already had. Live views and tails also consult the ring’s tenant loss table. Sample refusals for lack of bytes stay live-only. The reader still checks root overflow series for a matching name and labels before reporting an exclusion.

A `RawScan` has every series by itself, with its folded labels and its overflow class. Its [`ReadGrant`](../metrics_core/README.md) is checked when it is made. Without a selector it covers every scope allowed by that authority and root overflow, which only a root grant may see; non-`System` unrestricted scans exclude the `.self` partition (series, quality marks, pending flushes and expiry records).

### What a reader holds

Once its plan is made, a registered stream holds each block that it still has to read, and `compact` deletes none of those. It lets go when history is taken, when any step fails, and when it is cancelled. There are at most 256 readers. The reader allows up to 256 MiB for decoded footers (including spare capacity, nested allocations and page directories) and copies of pending blocks together. It also limits the answer to 256 MiB. Exceeding either budget gives `Limit`, so even a small answer can require a narrower time range.

A host can also call `Engine::range_reader` for a detached one-shot query. It borrows the authorized plan and leaves the engine after the ring cut. The host must serialize the cut and listing with flush publication, limit concurrency itself, and protect all `listed()` hashes until the last read, including on error. Detached readers are outside the 256 registered streams and `Engine::leased()`. The native server adds their hashes to the lease set before expiration.

A reader needs staged history sealed into blocks. Once the flush file is complete in memory, reads can proceed even if writing the file or publishing a block fails. The reader holds the overlapping blocks of its partitions and ignores matching names in the object listing. Check `pending_page` before fetching each requested page. If present, decode those bytes with the requested codec and supply the result as usual. Listing and reading older objects still require a working read path.

### Complete series in bounded batches

A detached `Engine::scan_reader` for `RawOperator::Raw` can deliver an answer larger than the gather budget. Keep the original cut and every listed block leased for both passes.

1. Call `restrict` for the query-wide series and point limits and `measure_batches(bytes)` before planning. Supply the requested pages as usual. This pass charges selected points, ends, histogram runs and names. Only names, quality marks and page positions survive.
2. Call `order_batches(scope_key)` with the projected scope label. Batches follow metric and sorted projected label order. All native kinds of one identity stay together. A single identity that exceeds the available budget fails the query.
3. While `begin_batch()` returns true, supply its requested pages and consume `take_batch()`. Release that frame before starting the next batch. A shared page can be read again. Within a frame the caller still sorts and coalesces kinds. The first frame includes the scan's quality marks even for an empty result. Union quality across all frames.
4. Carry work, partial groups and output limits across batches. Fold each series in order at every step to preserve floating-point results. Publish only after the entire scan succeeds. Drop the reader and discard every partial result on any error.

### Reading an immutable object

A host must get the key from a trusted listing. An [MB04 block](../metrics_block/README.md) binds its directory to that name and every stored page to the directory. The hash does not authenticate the writer. There is no conversion from pre-release MB03. A reader, recovery of a flush file or a compactor encountering that format returns `Corrupt` and leaves the old data in place. Check the format before diagnosing disk damage.

Before listing a tenant for compaction, capture `Engine::compact_before()` under the writer lock. Pass that same exclusive bound to every `Compactor::add`, `add_tail` or `add_cached` for the listing. It is the pending flush’s first ordinal, or the next available ordinal when idle. A raw span ending at or above that bound waits for a later pass, so a listing that saw only part of a flush cannot compact it. Legacy blocks always participate.

1. Create a `Fetch::tail(key)` and drive `request` and `accept` until no request remains. The first request asks for the last 64 KiB. Every response gives bytes and the total length of the same immutable object. A suffix returns exactly the smaller of its request and the object length. An exact request for `(offset, len)` must return all of `[offset, offset + len)`. Zero bytes at EOF is valid. Overflow, a start past EOF, a short response or a change of total length is an error.
2. The cursor calls `tail_bytes(key, suffix, total)` to check the magic, key hash and footer length before allocating or fetching more. If needed, it fetches only the missing prefix and concatenates. The 64 MiB limit on the encoded footer is the block codec's single-page limit, one quarter of the default compaction input budget. The 40-byte trailer is separate.
3. Give the tail and total to `Engine::add_block_tail`, the detached `RangeReader::add_block_tail` or `Compactor::add_tail`. These authenticate the directory and check its layout, resolution and time range. A zero stored length makes the directory corrupt before any page request. A full probe also checks the leading magic and every page. A suffix alone cannot detect damage to a page it doesn't read.
4. After planning, `wants_page` and `Compactor::wants` give a `PageSpan` with the object length, page number, offset, stored and raw lengths, codec and digest. Readers can look ahead in the same object with `page_at`. Use `page_range` to combine consecutive pages up to 64 MiB. `wants_whole` chooses the whole object up to that limit when all pages are wanted or the requested bytes reach half the object, so a dense selection costs at most twice its payload. Before decompression call `PageSpan::check` on each exact slice or verify the entire object against its name. Supply exactly the advertised raw length.

The [memory](src/cold.rt) and [Linux](../metrics_server/src/disk.rt) backends list a tenant or the root in lexical order, strictly after the optional cursor. A read takes a `ByteRange` and gives a `RangeResponse`. Missing keys are distinct from I/O failures. A conditional put returns true only for the creator. On false the publisher compares the existing bytes and reports a conflict on mismatch. A delete reports whether a key was present. HTTP version pinning belongs to the S3 transport.

`Fetch::pages` selects a dense or sparse request. Reuse it while `covers` holds, then replace it. `stored` checks the selected slice against its page digest. `Rewrite::next` advances a compaction job through planning, reads, compression and publication. It asks for one range at a time on cache misses. Only call `published` after the conditional write succeeds. A failed or interrupted job leaves its sources intact until retention has enough verified coverage to remove them.

`BlockCache::insert_tail` can retain just the decoded directory. A directory hit can plan a query, but `get` and `stored` require the bytes. Compaction retains a directory per input across planning steps and reads primary merge inputs once per step within the job budget. For additional overlapping raw blocks and oversized singleton inputs, `Compactor::page_range` combines consecutive wanted event pages up to 64 MiB and selects individual series pages as needed. The driver releases each range before fetching the next. Before deleting, call `Compactor::to_verify(now_ms, leased)` and supply each listed whole object to `verify_block`. Only replacements of actual candidates, surviving blocks sharing sources with an expiring (unreplaced) block and a newer block of its tier when needed require checking. If there are no candidates, verification needs no reads. `expired(now_ms, leased, engine)` prepares an `Expiry` using the current listing, clock and leases. While excluding new readers, persist and sync the slot requested by `write()` if any. Then `recorded(engine)` installs it and returns the indices to unlink. Abort on any error. At startup load the records with `Engine::load_expired` before opening readers. It refuses the whole decision if any supporting body is still unchecked. This also protects the inputs of a damaged replacement after an interrupted run.

Writers reserve space before logging. The estimate counts repeated strings, labels, postings, headers and page digests even if the builder can share them. A single atomic envelope can use at most half the cap. Once the pending charge reaches half, the driver seals before the next append. The press checks a serialized upper bound and the final trailer. The writer measures the reopened directory against the 256 MiB query budget. Both encoded and decoded directories must also fit the configured compaction byte budget. Compaction splits an oversized job at input boundaries, deferring an indivisible input or pair so other jobs and retention can proceed without splitting provenance. A deferred raw block separates two runs in [write order](../metrics_compact/README.md#what-counts-once), even if their sizes would let them merge.

### Refusal measurements

On shared x86-64 Linux (Intel Core Ultra 7 270K Plus), the [ingest benchmark](../../tests/metrics_store/bench.rs) without refusals took 340 ns/sample (335–363) on main after #183 and 336 ns/sample (333–347) here. These are medians and ranges of 15 alternating pairs using the same optimized Rust harness pinned to one CPU.

For sustained refusals, a single system writer sent one gauge per tenant every ten simulated seconds for an hour. The default logged store kept 64 tenants and refused 1,100. The [test driver](../../tests/metrics_store/host.rs) used a 256 MiB cache and an in-memory listing, with actual log and block writes, file and directory syncs and object reads on XFS on a TEAM TM8FPW001T NVMe SSD. It ran default compaction synchronously each minute. This run preceded #183, #185 and the addition of a one-byte group ID to these single-point refusal records.

All 120 flushes occurred at the 30-second interval. Each published 1,165 blocks including the root. The table gives wall times as median (minimum–maximum).

| Operation | Time |
| --- | --- |
| Flush, during which the writer could not ingest | 2.37 s (1.85–18.39) |
| Slowest individual append in each interval, excluding flush and compaction | 8.57 ms (4.28–244.70) |
| Compaction across all partitions | 6.70 s (1.88–149.80) |
| Unrestricted raw scan of the hour, five runs | 50.23 ms (47.69–1,334.05) |

Objects accumulated until the hour closed. After compaction at 15, 30 and 45 minutes there were 25,630, 40,775 and 55,920. At the hour boundary compaction reduced 79,220 objects to 10,485. The first scan took 1,334 ms. All five returned 64 series and 1,101 quality scopes including the root.

The driver serialized flush and compaction, which together exceeded 30 seconds four times, reaching 151.92 seconds at the hourly rollup. The server runs compaction separately. These timings measure storage work and synchronous writer stalls. HTTP queue latency was outside the test. Moving publication outside the writer lock and batching directory syncs would reduce the time ingest waits without losing names.

### Cold read measurements

The [benchmark](../../tests/metrics_store/ranged.rs) merged eight raw blocks into one with 1,024 series, two labels per series and 128 seeded counter samples per series, using zstd level 3. Each of 11 iterations started with no decoded directory or pages. Timings cover the in-memory request, copying, decoding the directory and verifying the fetched bytes on a shared x86-64 Linux host. They exclude network time, decompression and query evaluation. Times are median µs (minimum–maximum).

| Target items | Pages | Block bytes | Footer bytes | Page hashes | Full GET | 64 KiB suffix + one page | 64 KiB suffix + adjacent quarter |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 64 | 1,024 | 632,633 | 85,029 | 32,768 B | 3,014 (2,945–3,065) | 552 (543–559) | 1,193 (1,179–1,207) |
| 1,024 | 128 | 519,129 | 51,877 | 4,096 B | 2,411 (2,386–5,471) | 399 (395–401) | 894 (888–915) |
| 4,096 | 32 | 504,952 | 48,356 | 1,024 B | 2,299 (2,284–2,364) | 429 (424–437) | 865 (861–871) |
| 8,192 | 16 | 501,904 | 47,764 | 512 B | 2,313 (2,273–2,391) | 475 (472–482) | 835 (831–839) |
| 16,384 | 8 | 500,848 | 47,460 | 256 B | 2,373 (2,276–2,421) | 613 (608–619) | 857 (853–863) |

Chunks stay whole, so a target of 64 still read 128 samples per page. At the new 8,192 default, page hashes cost 1.07% of the footer and 0.10% of the block. Doubling the target again saved 1,056 bytes in the object but raised a sparse read from 93,911 to 122,204 bytes.

| At 8,192 items | Requests | Transferred bytes | Median µs (min–max) |
| --- | ---: | ---: | ---: |
| Whole | 1 | 501,904 | 2,313 (2,273–2,391) |
| 4 KiB suffix, rest of directory, one page | 3 | 76,179 | 485 (478–507) |
| 16 KiB suffix, rest of directory, one page | 3 | 76,179 | 478 (472–494) |
| 64 KiB suffix, one page | 2 | 93,911 | 475 (472–482) |
| 64 KiB suffix, four adjacent pages | 2 | 179,060 | 835 (831–839) |

The 64 KiB probe trades 17,732 extra bytes here for one fewer request. The smaller probes needed a second directory read at every target. A 64 KiB probe needed that only at 64 items. A small object takes one request if the complete probe remains cached until its pages are consumed. With insufficient cache space or after eviction, page reads can require another request.

To repeat with optimized bindings, run from the repository root.

```bash
nix develop --command quest gate bash -ec '
out=.tmp/ranges
mkdir -p "$out"
for crate in metrics_store metrics_wire metrics_block; do
  snek fetch "$crate"
  snek rs emit "$crate" --out "$out/$crate"
  rustc --edition=2024 -Copt-level=3 --crate-type=lib --crate-name "$crate" "$out/$crate/lib.rs" --out-dir "$out"
done
rustc --edition=2024 -Copt-level=3 --test tests/metrics_store.rs --extern "metrics_store=$out/libmetrics_store.rlib" --extern "metrics_wire=$out/libmetrics_wire.rlib" --extern "metrics_block=$out/libmetrics_block.rlib" -o "$out/test"
"$out/test" --ignored --nocapture ranged::measure_cold_reads
'
```

## Proofs

<!-- proven -->
| Claim | How we know |
| --- | --- |
| Nothing in `src` panics, runs forever or has undefined behavior, for any frames, files, blocks and calls. No failed allocation aborts. | **Proven** by Rattle for the MIR of [src](src). [Allows.antt](specs/Allows.antt) allows nothing but fallible allocations, for named functions. |
| Each acknowledged batch counts exactly once, whichever write fails or crashes, also if the restart fails or the outage is longer than the window. | **Tested** in both modes with a failure at each write of a script, whether nothing, a part or all of it got through, and with a crash at each write of the recovery after it. `HaMicroBlockOnly` senders start over. |
| Two collectors of the same batches each have exactly what they acknowledged, whether one of them fails or both do. With a log that is all of it. Without one, each crash loses less than `flush_ms` of batches, and never one from before a batch that it kept. | **Tested** in both modes with injected failures during directory listings, file reads, queries and compactions, random crashes of both at any write, with clocks that leap, and counters that restart at their first sample. Answers, live frames and the blocks themselves are held against a list of the batches. The simulation covers samples that age out before the next flush. |
| A killed process loses no batch that it acknowledged. | **Tested** with `SIGKILL` and real files. A loss of power isn't tested. |
| A flush that is tried again writes the same blocks, and the log goes last. | **Tested** with a failure at each write of a flush. |
| A restart preserves resolved contributions and duplicate protection. | **Tested** by [randomized comparisons](../../tests/metrics_store/recovery.rs) of live and recovered blocks, crashes at every recovery write, repaired-checksum mutations, version fixtures and allocation refusals. |
| Damage to a log, a flush file or a checkpoint is refused, and changes no file. | **Tested** by flipping each single bit of them. |
| Backfills respect resets hidden between the endpoints of a counted span. For continuous counters, totals survive reordering, splitting an import, flushes and rollups. [Closing ends](#history) can depend on arrival order across frames. | **Tested** with random histories against a plain sum, through compaction and with [backfills before and after restart](../../tests/metrics_store/recovery.rs). |
| An import that runs out of memory changes nothing, and costs nothing for other series. | **Tested** by refusing each allocation in turn, and by counting them. |
| An engine that runs out of memory refuses the batch, or halts until the log is replayed. | **Tested** by refusing each allocation in turn. |
| Nothing outside of a source's grant and role is written, also after a replay. | **Tested.** The checks themselves are proven in [metrics_core](../metrics_core/README.md). |
| A block and its marks have the scopes of one tenant only. | **Tested**. |
| Sparse reads authenticate the directory and every fetched page, and a corrupt replacement cannot retire intact sources. | **Tested** in [ranged.rs](../../tests/metrics_store/ranged.rs) with damaged objects, bounded probes, failed reads in both durability modes, cache misses and interrupted compaction. |
| Inserting a span or bridging a gap preserves all previously covered instants. A slot accepted for writing decodes to identical spans and generation. | **Proven** by the [insertion contracts and equality check](src/expiry.rt) with the [loop invariant](proofs/Invariants.antt). The writer checks the actual decoder before issuing a write. Slot selection, torn writes, tier boundaries and clock corrections are **tested** in [Rust](../../tests/metrics_store/range.rs) and the [compiled server](../../tests/metrics_server/objects.sh). |
| The cache's charged byte count stays within budget. | **Proven** by the `BlockCache` invariant in [cold.rt](src/cold.rt) and its [eviction loop](proofs/Invariants.antt). The charges and eviction order are **tested** against a list, including refused allocations. |
| A reader gets what a plain list of all that was sent has, or `ResolutionUnavailable` exactly if no tier that fits keeps the range. | **Tested** in Rust with random traffic, late samples, history, flushes, compactions, restarts, compactions that were cut off, and deleted blocks that came back. No theorem says it. |
| A live range has each sample and event once, from hour rollups through minutes, raw blocks and the window to live frames, also if it comes late, at the same millisecond, or from a run after a restart. | **Tested** in Rust against the same list. No theorem says it. |
| No scan passes its grant, and only the root grant scans without a selector. | **Tested**. The grant checks themselves are proven in [metrics_core](../metrics_core/README.md), and what a plan selects in [metrics_live](../metrics_live/README.md). |
| `Ask::part_of` returns a nonzero mark for the empty scope only for a root grant without a selector. | **Proven** by the `root` postcondition in [ask.rt](src/ask.rt). Attribution across the ring, flush, restart, merge and rollups is **tested** against a [seeded tenant model and refusal matrix](../../tests/metrics_store/refused.rs). |
| What is wrong at one scope is said there and at no other, by the window, raw blocks, rollups and live frames alike. | **Tested** against a full header scan on seeded blocks, including pages skipped, folded and excluded overflow, and mismatched kinds. A separate test imports conflicting historical snapshots alongside unrelated scopes. |
| Compaction deletes no block that a reader holds, and a reader that ended holds none. | That compaction leaves held blocks alone is **proven** in [metrics_compact](../metrics_compact/README.md). That a reader holds what it reads, and lets go after success, cancellation and a failure at each read, is **tested** in Rust. |
| A reader without memory ends and holds nothing, and a live frame that couldn't be made comes with the next try. | **Tested** in Rust by refusing each allocation of each step in turn. |
| Rust and wasm32 give the same frames. | **Tested** in [Node.js](../../tests/metrics_store.mjs), which repeats Rust's answers over blocks, the window and live frames. |
<!-- /proven -->

The proof ends at MIR. The [Linux harness](../../tests/metrics_server/objects.rt) exercises the same descriptor-relative operations and Landlock policy as the server. The [syscall closure](../metrics_server/specs/Allows.antt) includes directory listing, seek and read, locking, append, truncate, hard-link publication, rename, unlink and sync. Confined `std::fs::logged` streams cannot yet implement this descriptor lifecycle. See [rattle#245](https://github.com/kixel-ai/rattle/issues/245) and [snek#938](https://github.com/kixel-ai/snek/issues/938). The Rust adapter exercises generated MIR against [fault-injecting memory](../../tests/metrics_store/world.rs) and the [Rattle page codec](../metrics_block/src/zstd.rt). Translation, codec interoperability and power-loss behavior below the syscall boundary remain outside the proof.

## Checks

`just prove` checks the committed MIR hashes on Linux. `just test-crate metrics_store metrics_store --include-tests` runs the memory tests in Rust, and the deterministic cases and recorded readers as wasm32. Run `just test-crate metrics_server metrics_server` on x86-64 Linux for the confined disk harness, syscall traces, SIGKILL and restart. `METRICS_FUZZ_ITERS=300` runs more of the random ones.
