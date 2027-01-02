# [M] Keep unflushed series and events through expiry and pressure

## Goal

With `keep_unflushed`, which the store always sets, nothing that a write acknowledged leaves the ring before the flushed cursor has passed it. Neither expiry, reclamation nor a lack of slots or bytes can take it. A write that would need its place is refused whole, before it is logged, and succeeds once a flush made room.

This is the last of three PRs that fix [#141](https://github.com/moq-dev/metrics/issues/141), after [#147](https://github.com/moq-dev/metrics/pull/147) (one reversible write) and [#151](https://github.com/moq-dev/metrics/pull/151) (recovery without the ring). It also finishes [#166](https://github.com/moq-dev/metrics/issues/166).

Non-goals: rings without `keep_unflushed`, which go on evicting, limits on cardinality, which still fold or drop with a mark, and the log, checkpoint and block formats.

## Plan

- ✅ **Land after both PRs.** #147 gives a write one place where it can be refused. With #151 a reopened store folds its log straight into a flush, so a pinned ring can't refuse its own recovery. Rejected: landing the guards first, which turns a silent loss into a store that halts or can't reopen.
- ✅ **Guard each removal, and predict nothing.** The commit `70d49b4` on `spike/ring-pin-guards` has the guards and their proofs, but it is from before #147 and tries each record first through `check_capacity`, `EventPlan`, `Admission`, `Baseline` and `Budget.pending`. Port the guards and the tests, and leave those five behind. `Engine::prepare` of #147 already applies the real write and undoes it. Rejected: rebasing the spike as it is, which brings back a second model of placement that can disagree with the first.
- ✅ **Refuse the whole envelope, as `Backpressure(Unflushed)`.** Rejected: dropping the new item with a mark, which loses data that a flush would have made room for, and evicting the old one with a mark, which breaks its acknowledgement.

### 1. Guards (`rattle/metrics_ring/src/{series,event,place,table,error}.rt`)

- An entry is pinned if `keep_unflushed` is set and its cursor is past `flushed`. A series is pinned by its newest point, as cursors only grow within it. A seal alone unpins nothing.
- `Series::pop` and `evict_event` leave a pinned entry alone. Carry over their `retained` postconditions, so that no caller can get around the guard.
- `expire` stops at the first pinned series or event in each of its lists. What waits behind it goes in the first sweep after the flush.
- `reclaim`, `secure` and the guard in `make_way` use the same predicate. It replaces `can_reclaim` of #147, which protects unflushed points only during a write. An ended series that is pinned keeps its slot, and the new one is over a limit as before.
- A sample or event that needs the place of a pinned entry gives `Refusal::Unflushed`, which is never folded or dropped. An event without a prefix, or one larger than the budget, is still dropped with its mark.

### 2. Flush and try once more (`rattle/metrics_store/src/engine.rt`, `rattle/metrics_server/src/store.rt`, the shared driver of [#169](https://github.com/moq-dev/metrics/pull/169))

- `prepare` undoes the write and marks the span as full, so `needs_flush` holds. The host flushes and prepares once more. If the flush fails, the sender gets `Backpressure`, nothing was logged, and no batch ID is used up.
- If nothing unflushed was there before the envelope, it displaces its own entries and no flush helps. That is `Limit`, so the sender splits it instead of retrying forever.
- One scope's pinned bytes never make another scope's flushed entries go, except for the oldest flushed event if every event slot is taken.
- While a sink is down the ring fills to its limits and refuses writes. It doesn't halt, and reads go on.

### 3. Close out #166 and #141

- Check on the merged code that #147 kept the other two boxes of #166: `logged_histograms_use_the_space_released_at_the_collectors_clock` (`tests/metrics_store/append.rs`) for expiry at one clock in admission and placement, and `rebasing_credits_one_snapshot_and_a_real_refusal_remembers_the_time` (`tests/ring.rs`) for the rebase with room for one snapshot and for `forgotten_ms`. Restore whatever is missing here.
- The PR closes both #166 and #141.

### Verification

- **Expiry:** bring over `a_pinned_series_and_event_survive_reclaim_and_expiry` from the spike. An idle series and an aged event stay through a sweep before the flush and go in the sweep after it. Cover an overflow series, a histogram, and a seal without a flush too.
- **Pressure:** bring over `tests/metrics_store/pressure.rs` and the other ring tests of the spike: a full series, event slots across scopes and in one, bytes for points, buckets and events, a gauge, an end marker, a record that displaces itself, and history. Cases that called the trial now call `prepare`.
- **The case of #141:** with five points and nothing flushed, the sixth is refused and all five are there. After a flush it is stored.
- **Failures:** fail the flush file and the publication of a block, crash at each write, and refuse each allocation. Every acknowledged item is stored once, and the ring stays within its budget.
- **A seeded check** in `tests/metrics_store/pair.rs` with tight limits: `unflushed_points` and `unflushed_events` stay 0, and the stored totals are those of the acknowledged writes. It has to fail if the guard of `pop`, `evict_event` or `expire` is taken out.
- Reopen a store whose log holds more than the ring can, which #151 makes possible.
- Update the READMEs of `metrics_ring` and `metrics_store`, regenerate and publish MIR, and pass `nix develop --command just ci`. Delete `spike/ring-pin-guards` once this is merged.

## Waiting

- moq-dev/metrics: [#147](https://github.com/moq-dev/metrics/pull/147) is merged, as the guards refuse through its reversible write
- moq-dev/metrics: [#151](https://github.com/moq-dev/metrics/pull/151) is merged, as a store that replays through a pinned ring may not reopen

## Closes

- [metrics_ring: cover expiry-aware admission, unflushed retention and single-snapshot rebases in #147](https://github.com/moq-dev/metrics/issues/166)

## Related

- [metrics_ring: capacity pressure can evict acknowledged unflushed points](https://github.com/moq-dev/metrics/issues/141) - the pressure half, which this PR closes too
- [fix(metrics_store)!: apply live envelopes reversibly before logging](https://github.com/moq-dev/metrics/pull/147) - first PR of the three
- [fix(metrics_store)!: replay complete log records at their recorded times](https://github.com/moq-dev/metrics/pull/151) - second PR of the three
- [Pack Tier-1 ring memory and eliminate hot-path ingest and wire overhead](/quest/m3/perf-ring-and-wire.md) - replaces the point storage and has to keep these guards
- [Attribute ring losses to their tenant through refusal, eviction and pruning](/quest/m3/live-ring-tenant-loss-attribution.md) - says whose entry an eviction took

## Hosts

- linux - Rattle proving, MIR regeneration, and store simulation suites require Linux
