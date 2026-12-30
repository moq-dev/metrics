# [L] Prove lookups, batch identity, buckets and the rest of rollback for metrics_ring

## Goal

`rattle/metrics_ring` proves that its totals are conserved over the steps of a batch, that its tables stay within their limits and `max_bytes`, and that a refused batch leaves the totals that are there. Prove what its `<!-- proven -->` table still lists as tested:

- **Lookups:** a lookup finds a series, tombstone or emitter if it is in its slab, and walking the lists of a prefix finds all that it counts. So a cumulative snapshot of a stream with a tombstone adds nothing, a fresh stream counts in full exactly if it started after `forgotten_ms` and has no tombstone, and a batch ID that was applied and is still in the 128-ID window of a run that is kept gives `Duplicate`. An ID behind that window gives `Stale`, and one of a displaced run is not covered.
- **Batch identity:** the steps of `Commits` are the batch's own samples, each at most once, and a series that takes a sample has its name, scope and labels, or is the overflow series of a prefix of its scope.
- **Names:** a symbol and a prefix slot keep their text while anything refers to them, so conservation is about names and scopes, not slots.
- **Buckets:** the count of each bucket of Delta histograms is conserved up to scale reduction, over the points that are held and those that went.
- **Rollback:** `Backpressure` also restores `last_histogram`, the points and the events that were not too old, and takes nothing but series that ended or were idle, emitters that were idle, and events past the window.
- **Limits:** `max_tenants` bounds the children of the root, only the root and tenants have reserved floors, and `max_label_values` and `max_deltas` hold.

Non-goals: changing `HotRing`'s public API or runtime layout beyond minor refactors for the proofs, and the order in which sums of floats are rounded.

## Plan

Decided 2026-12-30 (orchestrator, `/quest-run`): split in two. [#79](https://github.com/moq-dev/metrics/pull/79) proved that integer and histogram observation totals are conserved over the steps of a batch, that the tables stay within their limits and `memory_bytes` within `max_bytes`, and that `Backpressure` leaves totals and batch IDs as they were. This quest is part 2, everything below, and closes #16.

- **Lookups:** give `Slab` the invariant that the entries of a bucket are exactly its hash chain, without a cycle, and that the free list and the order of use have the rest, kept by `insert`, `remove`, `touch`, `join` and `part`. Then `find_tagged`, `Slab::first` and `emitter` get an "if nothing is found, nothing is there" clause, and `Takes` in `specs/Story.antt` gets the ring's own watermark and tombstones.
- **Batch identity:** let `link_groups` and `take_point` say which sample of the batch each cursor is at, and carry the list of the taken ones in the `counted` clauses, so that `Step.point` is tied to the batch. `Applies` says it already for one sample.
- **Names:** prove that the references of a symbol are the series and labels that use it, by a sum over all slots as `Counted` has for prefixes.
- **Buckets:** `metrics_sketch` proves only the sum over all buckets. Prove first in that crate that `merge` and `reduce` conserve each bucket of the coarser scale, then model the points of a series as a list and add those counts to `whole` as a second measure of the same `Story`.
- **Rollback:** add `last_histogram` to `restored` and `Alike` through `Op::Snapshot`, then the points through `Op::Popped`.
- Promote each claim in `rattle/metrics_ring/README.md` as it is proven, and keep the Rust tests as the independent check.

## Closes

- [Prove conservation and memory bounds for metrics_ring](https://github.com/moq-dev/metrics/issues/16)

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
