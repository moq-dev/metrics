# [S] Keep the store and ring clocks together after a backward wall-clock step

## Goal

Keep `metrics_store` admission, replay, history staging and flush marks on the same nondecreasing clock as the ring. Otherwise a delayed reading after `Engine::advance_clock` can leave an acknowledged sample outside both the live window and history.

## Plan

- In `rattle/metrics_store/src/engine.rt`, update `self.now_ms = self.now_ms.max(now_ms)` inside `Engine::advance_clock` and advance the ring to that time.
- Use the effective time `self.now_ms.max(now_ms)` consistently in `Engine::admit` and `Engine::take`, including request expiry, capacity, ring checks, sweep and history classification. Keep charging only fresh batches.
- Exercise a forward advance followed by an earlier host reading in `tests/metrics_store.rs`. Append a Delta sample between the two live-window cutoffs and flush at the earlier reading. Verify the sample is stored exactly once, the flush mark follows the advanced clock, and a new drop at the flush millisecond still counts. Check request expiry after a backward step.
- Regenerate and publish affected MIR and pass `nix develop --command just ci`.

## Waiting

- moq-dev/metrics: [Server clock recovery](https://github.com/moq-dev/metrics/pull/126) owns these remaining changes. Retire this quest with that work once the regression passes.

## Hosts

- linux - Rattle proving and MIR regeneration require x86-64 or ARM64 Linux
