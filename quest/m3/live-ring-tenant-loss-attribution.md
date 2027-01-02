# [M] Attribute ring losses to their tenant through refusal, eviction and pruning

## Goal

A live view or tail reports `CARDINALITY_SHED` when its own tenant lost something it could have shown, and stays exact when only another tenant did. Two paths lose the tenant today:

| Case | Plan on `b/**` | Right | Main |
| --- | --- | --- | --- |
| [#158](https://github.com/moq-dev/metrics/issues/158): `a/x` stores two events with room for one before a single `advance` | event view and tail | exact | shed |
| [#165](https://github.com/moq-dev/metrics/issues/165): the tenant table is full and `b/new` is refused | metric and event view and tail | shed | exact |
| The same, but `c/new` is refused | all | exact | exact |
| `b` loses something, then its last prefix is pruned before the next frame | all | shed | exact |

Non-goals: which samples and events the ring refuses or evicts, loss marks of stored blocks (a refused tenant without a prefix still has only the root's mark there), and exact counts of losses for each tenant.

## Plan

- **Why it happens:**
  - `IngestDelta::EventStored` has only a key and a cursor (`rattle/metrics_ring/src/delta.rt`). Once the event is gone, `EventView::take` (`rattle/metrics_live/src/events.rt:159`) and `TailView::take_event` (`tail.rt:371`) can't tell whose it was, so every plan sheds. `TailView::take_point` (`tail.rt:346`) does the same for a series that is gone.
  - `HotRing::reach` (`rattle/metrics_ring/src/place.rt:181`) ends at the root if the tenant gets no prefix, so the root has the only mark. `prune` also hands a tenant's marks to the root. `DropPrefixes::next` (`rattle/metrics_live/src/view.rt:264`) rightly ignores the root, which doesn't say whose mark it is.
- ✅ **Make the tenant the unit of attribution.** It is the first segment of a scope, and every grant with a prefix lies within one. The README already lets a drop count for a child up to its tenant. The ring names it by the seeded tag that `SeededState::prefix` gives the first segment, kept on each `Prefix` so nothing is hashed again. Tags never leave the ring: a view asks with its plan's scope. Two tenants with the same 64-bit tag can only cause a false shed, never hide a loss.
- ✅ **Say who lost an entry when it is evicted, not when it is stored.** `SeriesEvicted` and `EventEvicted` get an `Origin { prefix: PrefixKey, tenant: u64 }`, and `SeriesEvicted` also the cursor of its newest point. Both stay smaller than `Point`, so the queue doesn't grow and the path of each sample doesn't change. Rejected:
  - *The origin on `Point` and `EventStored`:* it reads the prefix for each sample to serve a rare case.
  - *An owned scope in the delta:* the queue is a fixed ring of `Copy` items, and each publish would allocate.
  - *Keeping a prefix until its deltas are read:* a slow reader would then decide which tenants the ring has room for.
  - *Ignoring keys that are gone:* it hides real losses.
- ✅ **Keep losses without a tenant prefix in one fixed table of buckets, found by tag.** Rejected:
  - *A list of refused names:* a relay with the root grant can send any number of them.
  - *A table that evicts its oldest entry:* it either forgets a loss or has to flag every tenant once it is full.
  - *A delta for each refusal:* a flood of refusals would overflow the queue and rebuild every view.

### 1. Evicted before delivery (`rattle/metrics_ring/src/{delta,event,table}.rt`, `rattle/metrics_live/src/{events,tail}.rt`)

- Each view remembers the cursor that it had looked up to when `Engine::absorb` began. An evicted entry with a later cursor was never seen. Its eviction is always in the same drain as its `Point` or `EventStored`, unless the queue overflowed.
- An `EventStored` or `Point` whose key is gone is skipped. The eviction then sheds if the entry was never seen and `HotRing::concerns(origin, selector)` holds. That compares the exact scope while the prefix is here, and the tenant after it was pruned. So a busy sibling in the same tenant marks nothing while its prefix lasts.
- A view that is built or recovered starts at the ring's newest cursor, so entries from before it never count as unseen.
- A tail puts the mark at the prefix's scope if that is still here, and otherwise at the tenant's.
- `MetricView` stays as it is. `Evaluator::evict` takes all of an evicted series out, so a view that never saw it says the same. Add a test for that.
- An overflow of the queue still gives every view `LATE_OR_LAGGED`.

### 2. Refused or pruned without a prefix (`rattle/metrics_ring/src/{tables,place,event,write}.rt`, `rattle/metrics_live/src/{view,events,tail}.rt`)

- Add 1,024 buckets, each with a tag, a shared flag, when it was last written, and the same three marks as a prefix: the last sample drop, and the time and number of the last event drop. That is about 48 KB. `HotRing::new` allocates and charges it once, and recording never allocates.
- A drop whose nearest prefix is the root goes to the bucket of its tenant and still marks the root. So do the marks of a tenant prefix that is pruned. Root scans of the store keep reading the root.
- A bucket with another tenant's marks becomes shared and then answers for every tag in it. Reading never expires a bucket. A new tag takes it over alone only if nothing was written to it for `window_ms` by the ring's clock. The age of a mark doesn't count, since a pruned prefix can hand over an old one.
- **Views read their tenant's bucket in every `absorb`, not only when a frame is due.** A step can be longer than `window_ms`, and `note_drops` only runs at its end. The view keeps what it read until its frame. It is one lookup, skipped while the table's write counter stands still. The walk over prefixes stays as it is, as marks there last as long as the prefix.
- **The invariant to prove:** after a drop is recorded for a tag, asking for that tag gives a mark at least as late for the next `window_ms`. A host absorbs after each batch, so each view that exists sees it in time. A view that is made later than that may not, but the ring has no samples from then either. A full table only makes more tenants shed.
- A false shed needs two other tenants in the same bucket: about 0.2% of tenants with 64 refused in one window, and 26% with 1,024. A grant with a prefix only ever has one tag, so only a root grant can cause that.
- A tail puts what it read from the table at the tenant's scope.
- With [#147](https://github.com/moq-dev/metrics/pull/147), a drop holds its marked prefix until the write ends. Keep the tag beside that hold, so an aborted write records nothing and each frame publishes its own. The log doesn't need it: recovery in [#151](https://github.com/moq-dev/metrics/pull/151) places nothing in the ring.

### Verification

- **Evictions** (`tests/metrics_live.rs`): `max_events_per_scope = 1` with raw and counted event views and tails on `a/x`, its sibling `a/y`, and `b/**`. Repeat with the slot reused by `b`, with `a` pruned, with a series evicted before its points are read, and with several advances. Only `a/x` sheds while its prefix is here, and only tenant `a` after.
- **Refusals:** `max_tenants = 1` for metrics and events, with `b/new` refused, `c/new` refused, and both in the same millisecond. Repeat with `max_prefixes` or bytes as the limit, with a prune before the next frame, after the queue overflowed, and for a view made after the refusal.
- **Writes:** an aborted envelope marks nobody, and two frames of one envelope mark only their own tenants.
- **Long steps:** `events('b/**') | count | every 1h` and `increase(1h)` every 30 minutes with a `window_ms` of 15 minutes. Refuse `b/new` in the first minute, and then `c/new` in the same bucket after 20. The frame of `b` sheds. Repeat with a prefix of `b` that is pruned long after its drop.
- **Saturation:** refuse more tenants than there are buckets. Every one of them sheds, and after a quiet `window_ms` the next one has its bucket alone.
- **A seeded model check** against a map from tenant to its losses, over random writes, refusals, sweeps, reads and overflows of the queue. No loss is missing, and every extra shed has a shared bucket or a pruned prefix of the same tenant. It has to catch a build that ignores missing keys, and one that reads the root.
- A root scan of the store keeps its marks (`tests/metrics_store/range.rs`).
- At least 5 alternating trials of `just bench-live` show no change for each sample.
- Update the READMEs of `metrics_ring` and `metrics_live`. In the one of `metrics_store`, keep the limit of stored blocks but drop its link to #165. Regenerate and publish MIR and pass `nix develop --command just ci`.

## Waiting

- moq-dev/metrics: [#147](https://github.com/moq-dev/metrics/pull/147) is merged, as it rewrites how the ring holds, publishes and undoes these marks

## Closes

- [metrics_live: evictions before delta delivery mark unrelated tenants as CARDINALITY_SHED](https://github.com/moq-dev/metrics/issues/158)
- [metrics_ring: preserve tenant attribution when refusing the first write at a full tenant table](https://github.com/moq-dev/metrics/issues/165)

## Related

- [fix(metrics_store)!: apply live envelopes reversibly before logging](https://github.com/moq-dev/metrics/pull/147) - owns the journal that these marks go through
- [Eliminate O(V) fan-out, histogram churn, and wheel pile-up in metrics_live](/quest/m3/perf-live-views.md) - routes deltas by series, so an eviction nobody saw also has to reach the views of its tenant; whichever lands second adapts
- [Pack Tier-1 ring memory and eliminate hot-path ingest and wire overhead](/quest/m3/perf-ring-and-wire.md) - changes the same deltas and their queue
- [Keep unflushed series and events through expiry and pressure](/quest/m3/ring-unflushed-pin-guards.md) - changes when the ring evicts, but not what an eviction says

## Hosts

- linux - Rattle proving, MIR regeneration, and benchmark verification require Linux
