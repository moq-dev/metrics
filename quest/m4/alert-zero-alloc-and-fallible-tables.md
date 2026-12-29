# [S] Eliminate unrestricted allowances and BTreeMap OOM-abort paths in metrics_alert

## Goal

Eliminate all `unrestricted` allowances and OOM-abort or partial-mutation paths in `rattle/metrics_alert` by replacing its private `BTreeMap` tables with a fallible bounded sorted `Vec` ordered table, flipping `rattle/metrics_alert/specs/Allows.antt` to fail-closed `("", no_more)` with minimal `fallible_allocations`, pruning the copied `specs/Lib.antt`, adding capacity/state-preservation proofs and tests, and aligning `rattle/metrics_alert/README.md`, root `README.md`, and regenerated MIR hashes.

Non-goals: changing `metrics_alert`'s public Rust/WASM API, exported `rattle/metrics_alert/snek.toml` signatures, or deterministic ascending-key output ordering for `DispatchQueue::due()` and `Evaluator::replay_firing()`.

## Plan

- **Root cause on pinned Rattle (`02de178b` / `snek` `cba5d76`):**
  - `rattle/metrics_alert/specs/Allows.antt:8-24` defaults to `("", fallible_allocations)` and grants `unrestricted` to 10 functions (`Evaluator::{tick, tick_owned, tick_one, append_tick, replay_firing, healthy, expire}`, `DispatchQueue::{due, remove}`, and `cases::replay_cases`). Those 10 entries are the exact transitive closure of `BTreeMap::remove` (`eval.rt:387,396,444`, `notify.rt:319`, which genuinely OOM-aborts via `Node::mend`/`Node::refill` infallible `Block::new`/`Vec::with_capacity`/`Vec::append` allocations) and `BTreeMap::iter` (`eval.rt:226`, `notify.rt:292`, whose stackless `Copy` `Entries` iterator is unlisted in `std/specs/Allows.antt` and inherits `("collections", allocations)`).
- **Replace private `BTreeMap` tables with a bounded sorted `Vec` table (`rattle/metrics_alert/src/`):**
  - Replace private `Evaluator::active: BTreeMap<u64, ActiveAlert>` (`eval.rt:146`, `capacity <= MAX_ACTIVE_ALERTS = 4096`) and `DispatchQueue::entries: BTreeMap<u64, RetryEntry>` (`notify.rt:237`) with a small private bounded sorted `Vec<(u64, V)>` ordered table helper.
  - Use `core::slice::binary_search_by_key` (`no_more`) for key lookups, `Vec::try_push` + `core::slice::rotate_right(1)` on the tail slice (`fallible_allocations`, leaving the table unchanged on OOM) for ordered insertion, `Vec::remove` (`no_more` plus `V`'s `Drop`) for removal, and direct slice iteration (`no_more`, preserving deterministic ascending-`u64` key order for `DispatchQueue::due()` and `Evaluator::replay_firing()`).
  - Verify `rattle/metrics_alert/snek.toml` exports remain unchanged (`BTreeMap` does not appear in any public signature).
- **Fix OOM state-preservation bugs (`rattle/metrics_alert/src/eval.rt`):**
  - `Evaluator::tick_owned` / `append_tick` (`eval.rt:191-219`): before resetting `self.shed_count` or mutating any alert state, pre-reserve **both** `self.active` (`self.active.try_reserve(series.len().min(self.capacity.saturating_sub(self.active.len())))`) and `events` (`events.try_reserve(series.len())`, bounded by `MAX_EVALUATED_SERIES = 1024`) so neither table growth nor event emission can fail mid-batch after an earlier sample in the same `tick_owned` call has already committed `Firing` / `notified = true` (preventing lost `Started` pages when a later new series triggers table growth). Using `Vec::push_within_capacity` (`no_more`) in the inner loop keeps `tick_one`, `breaching`, and `append_tick` zero-allocation while keeping `tick_owned` atomic on upfront reservation failure.
  - `Evaluator::breaching` (`eval.rt:327-378`): defensively insert into `self.active` *before* committing mutations to `self.firing_count` and `self.group_*` (`eval.rt:354-356,370`) — computing next firing/group state in locals and committing only after `self.active` insertion succeeds — so `Err(AlertError::Allocation)` leaves counters and group metadata uncorrupted even in isolation.
  - `Evaluator::replay_firing` (`eval.rt:222-258`): pre-reserve `events` (`events.try_reserve(...)`, bounded by eligible firing entries) — or build the output `Vec<AlertEvent>` in a read-only pass before updating `already_announced`, `self.group_last_notification`, `alert.notified`, and `alert.last_notification` — so OOM never marks incidents notified without emitting their replay events.
- **Fail-closed `Allows.antt`, spec cleanup, proofs, tests, and READMEs:**
  - Flip `rattle/metrics_alert/specs/Allows.antt` to fail-closed `("", no_more)` and list only genuinely allocating or heap-freeing paths under `fallible_allocations` (zero `unrestricted`, zero `allocations`, matching `rattle/metrics_core/specs/Allows.antt`).
  - Prune `rattle/metrics_alert/specs/Lib.antt` (currently a 64-line unused copy of `rattle/metrics_core/specs/Lib.antt`) down to `pub mod Allows` (matching `rattle/metrics_ring/specs/Lib.antt`).
  - Add lightweight Rattle proofs/contracts (or clear proven-vs-tested boundaries) and Rust/wasm32 tests covering normal, full-capacity, empty, duplicate-key, expiration, ascending-order `due()`/`replay_firing()`, and single- and multi-sample allocation-failure state preservation (e.g., a batch with tracked series A ready to fire and new breaching series B where table or event allocation fails, verifying A remains `Pending` and emits its `Started` event on retry).
  - Fix `rattle/metrics_alert/README.md` (lines 10–12 still describe a B-tree / `BTreeMap::try_put` table and line 21 falsely claims ceilings are proven under `fallible_allocations`) and update root `README.md:34` (which currently notes `outside the unrestricted evaluation/queue paths`), clearly separating proven MIR/effect/capacity guarantees from Rust/wasm32 tests.
- **MIR regeneration & verification:**
  - On x86-64 or ARM64 Linux, regenerate and publish MIR hashes (`quest gate snek prove --write --affected metrics_alert` and `quest gate snek upload`, documenting the maintainer upload step if MIR store credentials are unavailable) and pass `nix develop --command just ci --all`.

## Related

- [Make metrics_sketch fail-closed with typed errors, bounds, and extrema checks](/quest/m0/sketch-fail-closed-errors-and-bounds.md) - open PR #40 touches `rattle/metrics_core/src/number.rt` which cascades into `metrics_alert` MIR
- [Mount PromQL HTTP endpoints, alert loop, webhook delivery, and alert-test CLI](/quest/m4/promql-compat-and-alerts.md) - mounts `metrics_alert` onto `moq-metrics`

## Closes

- [Remove unrestricted allowances from rattle/metrics_alert/specs/Allows.antt and fix its README](https://github.com/moq-dev/metrics/issues/42)

## Hosts

- linux - Rattle proving and MIR hash regeneration require x86-64 or ARM64 Linux
