# [M] Preserve first-active MoQ Group Keys across late data cuts

## Goal

Keep the first emitted step of each epoch as its Group Key even when a point first becomes visible after a later step has gone out. A live reader, a fresh SUBSCRIBE after restart, and a FETCH must agree on the Group boundary without splitting an open Group, mixing evaluations or depending on relay cache state.

## Plan

Maintainer: Keep the deterministic step grid, one Group per active epoch, frame zero at the first active step, no refresh splits, and one evaluation and publisher identity per Group.

The remaining conflict is observable in [the late-first-sample test](../../tests/metrics_serve.rs). Within one epoch, a one-second grid has no data at 999 ms. A sample at 1500 ms makes 1999 ms the first active step, so the live Group opens at 1999. At 2999 ms a sample timestamped 500 ms arrives. FETCH and a cold restart now see an active step at 999 ms. A publisher cannot retroactively rename the Group that readers already received. The seed-driven model in the same suite checks each publication against exactly the samples available at that cut.

- Define which data cut can safely finalize a sparse first step. Preserve enough information across restarts to distinguish these arrivals if the cut depends on arrival order. A timestamp-sorted set of samples alone cannot do that.
- Prove or independently model the resulting equality under late samples, mid-epoch flushes, compaction, restarts and arbitrary joins. Keep the [query track](../../rattle/metrics_serve/README.md) handoff on whole epochs until the first active step is final. Never splice deltas across evaluations.
- Regenerate and publish affected MIR and run `nix develop --command just ci`.

## Related

- [Mount MoQ query tracks](/quest/m3/moq-query-tracks.md)
- [Align the query client](/quest/m3/sdk-moq-client-alignment.md)

## Hosts

- linux - Rattle proving, MIR regeneration, and full suite execution require Linux
