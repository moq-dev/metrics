# [M] Store a refused tenant's loss marks in its own partition

## Goal

A range query of a tenant says what the ring refused of it, even if the tenant never got a prefix: `CARDINALITY_SHED` for samples and `LATE_OR_LAGGED` for events. Unflushed reads, raw blocks, merges, both rollups, a reopened store and PromQL all say the same. Every other tenant stays exact.

On main the mark of such a refusal is only at the root, which a scoped query rightly ignores ([#159](https://github.com/moq-dev/metrics/issues/159)):

| Write, with `b` in the ring | Query | Right | Main |
| --- | --- | --- | --- |
| The tenant table is full and the gauge `a/new` is refused | `a` | shed | exact |
| `max_series` or the symbol pool is full and the gauge `a/new` is refused | `a` | shed | exact |
| Either one | `b`, or `c`, which never sent anything | exact | exact |
| Right after a flush, `b` is refused a second series and nothing else is stored | `b` | shed | exact, and for good after a restart |

The last row isn't about prefixes, but a fix of the others has to go through the same cut.

Non-goals: live views and tails, which [the live quest](/quest/m3/live-ring-tenant-loss-attribution.md) owns; what the ring refuses; exact counts of losses; samples refused for lack of bytes, which get no mark at any scope today; and blocks that are stored already, whose root marks name nobody.

## Plan

- **Why it happens:**
  - `HotRing::reach` (`rattle/metrics_ring/src/place.rt:181`) ends at the root if the tenant table is full. If the series is refused instead, `release` prunes the unused prefix at once. `hold_mark` (`write.rt:94`) then finds only the root. A prefix that is pruned later hands its marks to the root as well (`tables.rt:418`).
  - `Engine::read` (`rattle/metrics_store/src/engine.rt:638`) looks for the tenant's prefix and builds no block without one. A flush does the same (`flush.rt:81`).
  - A refusal takes no cursor. If nothing else came since the last flush, `make_flush` (`engine.rt:487`) and `read` (`:643`) skip all marks. The flush still covers the log record, so after a restart the mark is gone.
  - A delta mostly folds into the root's overflow, which a query reports as `OVERFLOW_EXCLUDED`. This is about gauges, cumulative series, events, and deltas that the overflow has no room for either.
- ✅ **Store the mark in the refused tenant's own partition.** `MB04` already has marks by scope, takes blocks of only marks, and keeps marks through merges and rollups. Scoped reads and PromQL list that partition anyway, deleting the tenant deletes its marks, and nobody else loads them. No block, log or checkpoint format changes here. Rejected:
  - *Named marks in `%root/`:* PromQL under a tenant's grant skips that partition, they outlive the tenant's deletion, and every scoped read would load the names of all tenants.
  - *Letting a scoped query inherit root marks:* this is the leak of #159.
  - *A new field in [`MB05`](/quest/m3/perf-block-mb05-footer-and-selective-decode.md):* the format has all that is needed.
- ✅ **Collect in `metrics_store::Engine`, which knows the names.** Rejected:
  - *The ring's table of the live quest:* it has seeded tags without names or times, and two tenants can share a bucket.
  - *`Staged::mark`:* `has_unread` would then hold, so each query would flush first. Its provenance is an imported batch, which isn't what a refusal is.

### 1. Give every mark a cursor (`rattle/metrics_ring/src/table.rt`)

- A write that publishes a mark but took no cursor takes one when it is published. So whatever is newer than the last seal has a newer cursor, and the checks in `make_flush` and `read` are right as they are. Aborting takes none.
- This fixes the last row of the table, and refusals at the root.
- A block of only marks needs that cursor as its source. `choose` (`tiers.rt:86`) skips a block without any source, as everything covers it.
- Nothing is at that cursor. Check that live readers, `RangeMeta` and the handoff from history to live allow for the gap, and keep "all at or below the sealed cursor is fixed".
- Rejected: a made-up import digest for each such block, which keeps it from merging with the blocks of the ring, and a seal that takes a cursor each time, which would move it on every read.

### 2. Collect refusals (`rattle/metrics_store/src/engine.rt`, a new `refused.rt`)

- After each `window.apply` in `take`, go through the samples with `Dropped(Cardinality)` and the events with `Dropped` of that frame. The tenant's name comes from the batch, and the prefix that the mark landed on from the trace.
- Keep one entry for each tenant: its name, the bits, the first and last timestamp of what was refused, and the key of the tenant's own prefix if the mark landed at or below that.
- **Times are those of the samples and events,** as for marks of history. They are at most `window_ms` from the clock. Rejected: the clock, by which a range that lacks a sample from ten minutes ago would look exact.
- **The mark of an entry counts if the ring doesn't have it any more.** That is so if the mark landed at the root, or if the prefix key no longer resolves. If another refusal finds a different key, the earlier prefix was pruned and the mark counts from then on, even if the tenant has a prefix again. Otherwise the ring's own mark is more exact, so a sibling in the tenant stays exact as today.
- The entries of an envelope wait in `Append`. `publish` adds them, `abort_append` drops them, and `seal` takes them with the rest of `Taken`.
- Look up the tenant once for each group or event, never for each sample, and without SHA-256. A write without refusals does nothing but compare the drop counts.

### 3. One draft for each tenant (`rattle/metrics_store/src/{flush,engine}.rt`)

- A flush and an unflushed read go through the same code: each tenant with a prefix, and then each entry without one. An entry puts its mark at the tenant's scope if it counts. **Its times always go into the block's range.** The ring's own mark only has the clock, so without them a query around an older refused sample wouldn't meet the block, even with the mark in it.
- If the tenant has a prefix by now, the mark goes into that draft. Never make two blocks with the same cursors in one partition: a stored reader would take the second for a copy (`tiers.rt:116`) and drop its marks, and `Reader::written` refuses two cuts of the ring.
- A scoped read looks up only its own tenant. A root scan takes all entries, so it now names `a` beside the root. The root's marks stay as they are.
- `has_lost` says nothing about a tenant that has only an entry.

### 4. Bounds

- ✅ **Let `footer_charge` bound the entries, and never forget a name.** Each new entry comes from a group or event that was charged with its scope and at least 105 bytes. `needs_flush` asks for a flush at 32 MiB of that, and `admit` refuses at 64 MiB before anything is applied. So the entries can't outgrow what the span was charged, and a full one flushes early. The mark itself fits the reserve for one loss mark with the tenant's name. Update the comment there. Rejected:
  - *A cap that drops names or falls back to the root:* it hides a loss again.
  - *A flush once there are 1,024 entries:* a relay with more tenants than that would flush with each push instead of every `flush_ms`, and write the same small objects many times over.
  - *Refusing the envelope:* it would also refuse its good samples.
- **Object count:** a refused tenant adds one small object to each flush in which it was refused, as a tenant in the ring does, until compaction merges them. Only a sender with the root grant can name many tenants. It can already make one block for each with a single old sample, as history has no limit of tenants either. So this is no new kind of exposure, but refusals can go on for as long as the tenant table is full. It holds 64 at most, and no setting of the store raises that, so the cost has to be fine for good.
- **Measure steady refusal, not one flush:** 64 tenants in the ring and 1,100 refused, each pushing every 10 seconds for an hour with the default settings on a Linux disk, with compaction on. Flushes stay at `flush_ms`, each ends well before the next one, and the number of objects levels off. Record flush time, ingest stalls, objects, and the time of a root query over the hour in the README. If flushes hold up ingest, the answer is the flush outside of the lock with one directory sync for each directory, which [the server pipeline](/quest/m3/perf-server-pipeline-and-sharding.md) already plans, and never fewer marks.

### 5. With the quests around it

- **[#151](https://github.com/moq-dev/metrics/pull/151):** on main, replay uses `HotRing::ingest`, which has no trace. With log v2 reopening places nothing in the ring, and each dropped item has its recorded mark. The fold feeds the same collection from those records: the tenant if the mark was at the root, else the recorded scope. A log with nothing but refusals still makes a flush, whose fresh epoch gets one cursor. Nothing decides again what was refused. If the v2 record lacks whether the mark was at the root, settle that before its format is released.
- **[The write order](/quest/m3/store-write-order.md):** a block of only marks is a raw block, so it gets the `written` span of its flush. Whichever lands second adds it.
- **[Direct ring reads](/quest/m3/perf-store-engine-and-query-path.md)** replace the draft of an unflushed read. They have to take the entries over.

### Verification

- **Extend `a_refusal_at_the_root_is_not_a_tenant_loss`** (`tests/metrics_store/range.rs:1543`): `a` reports its loss, and `b` and the never seen `c` stay exact.
- **A matrix:** refused by `max_tenants`, `max_series` and the symbol pool, for a gauge, a cumulative series, an event, and a delta with the overflow full. Read unflushed, flushed, reopened before and after the flush, merged, and from minutes and hours after raw expired. Ask with a plan, a `RawScan` with a tenant's grant, and PromQL over HTTP with a tenant's credential (`tests/metrics_server.mjs`). The bits are always the same, and events give `LATE_OR_LAGGED`.
- **Only refusals in a cut,** for a tenant with and without a prefix: read twice, flush, reopen. Reading twice seals the same cursor.
- **Admitted later in the same interval:** one block in the partition, with the samples and the mark.
- **Pruned between the drop and the flush:** the tenant's prefix goes, and in a second case it comes back before the flush. A sibling scope of a prefix that stays is still exact.
- **Time:** a gauge from ten minutes ago is refused, once for a tenant without a prefix and once for one with a live series. The range around it sheds in both, unflushed and flushed.
- **Failures:** an aborted append leaves no mark, two frames of one envelope mark only their own tenants, and a crash at each write and a refusal of each allocation never lose the mark of an acknowledged envelope.
- **Bounds:** refuse several thousand tenants in one envelope, and then more until `footer_charge` is half full. Every name has its mark, and the flush comes before the next envelope. Repeat with a failing sink: writes are refused and no mark is lost.
- **Root scans:** `loss_follows_the_selected_branch_up_to_the_tenant` (`:1590`) keeps all marks of the root and now also has `a` with `SHED | LAGGED`. Compact `a` there too.
- **A seeded model check** against a map from tenant to what was refused, over writes, prunes, aborts, flushes, reopens and compaction steps. No loss is missing, and no tenant without one is marked. It has to catch a build that reads the root for a scoped query, one that skips a cut without samples, and one that makes two drafts.
- An ingest benchmark without refusals doesn't change in at least 5 alternating trials.
- Update "Quality" in `rattle/metrics_store/README.md`, which says that such a tenant misses its warning, and the cursor in `rattle/metrics_ring/README.md`. Regenerate and publish MIR and pass `nix develop --command just ci`.

## Waiting

- moq-dev/metrics: [#151](https://github.com/moq-dev/metrics/pull/151) is merged, as replay on main skips the write trace and log v2 must preserve drop attribution across reopen

## Closes

- [metrics_store: scoped range queries miss CARDINALITY_SHED when a tenant is refused before getting a prefix](https://github.com/moq-dev/metrics/issues/176)

## Related

- [Attribute ring losses to their tenant through refusal, eviction and pruning](/quest/m3/live-ring-tenant-loss-attribution.md) - does the same for live views and edits the same README paragraph; whichever lands second adapts
- [Order gauge writes by a durable write ordinal through flush, restart, merge and rollup](/quest/m3/store-write-order.md) - gives each raw block a span of ordinals, and so those of only marks
- [Fix metrics_store hot-path bugs, direct ring reads, batch query eval, and recovery seeding](/quest/m3/perf-store-engine-and-query-path.md) - replaces the draft of an unflushed read
- [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) - takes the flush and its many small objects off the lock
- [fix(metrics_store)!: replay complete log records at their recorded times](https://github.com/moq-dev/metrics/pull/151) - owns log v2, whose drops this reads
- [metrics_ring: preserve tenant attribution when refusing the first write at a full tenant table](https://github.com/moq-dev/metrics/issues/165) - the live half

## Hosts

- linux - Rattle proving, MIR regeneration and the disk measurement require Linux
