# [M] Prove Delta conservation, no-fake-increase, and memory bounds for metrics_ring

## Goal

Formally prove in Rattle (`.antt` specs and proofs) the core correctness and resource-bound invariants of the reshaped `rattle/metrics_ring::HotRing` across arbitrary call sequences — Delta conservation, zero fake cumulative increases, `Limits` enforcement, and `memory_bytes <= max_bytes` — and update `rattle/metrics_ring/README.md`'s `<!-- proven -->` table.

Non-goals: modifying `HotRing`'s public API or runtime layout beyond minor proof-structuring refactors.

## Plan

- **Compositional PCM ghost state & proof architecture (`rattle/metrics_ring/specs/`, `proofs/`):**
  - Model `Budget` byte shares (`used + left == max_bytes`), Delta mass accounting (`live + evicted == accepted`), and string-pool reference counts with zero-cost **`std::algebra` (`core::algebra::{Algebra, Element}`)** resource algebras so every `charge`/`refund`/`insert`/`evict` verifies locally instead of re-summing all five slabs globally.
  - State and prove partition invariants for the disjoint `exact_series` and `overflow_series` slabs (`std::slot::Slots<T>` hash chains, LRU order, and free list partition the slots), list-model invariants for per-series circular `Ring` buffers, reference-count invariants for the string/symbol pool, and per-prefix `first_child`/`next_sibling`, `first_series`, `first_overflow`, and `first_event` links and counters via **`impl Model` (`ghost facts` / `by_decoding`, `NAME-fields`)**.
  - Keep proving fast and maintainable with built-in stdlib rulesets (`joining`, `growing`, `removing`, `deduplicating`, `zeroing`, `with_maps`, `with_elements`), **`PREFIX-default_tactic`**, cache-isolated **`proofs/Impls.antt`**, hybrid starred clauses (`f-CALL*-rest` / `RestAfterCall`) + `prove!` hints on multi-slab mutations (`ingest`/`evict`), and `{! grind ... !}` → `grind_qf` distillation.
- **Theorem-level safety & conservation properties:**
  - **Delta conservation:** for any metric name, the sum of totals across live integer Delta series (exact + overflow) plus evicted series totals equals the sum of all integer Delta samples that `ingest` reported as stored or folded; for Delta exponential histograms, total observation counts conserve identically across live + evicted series, and per-bucket counts conserve across currently held points plus ghost-tracked evicted/wrapped points up to scale reduction (composing with `metrics_sketch`'s proven mass conservation).
  - **No fake increase:** a cumulative snapshot adds `0` when its `start_ms` is `None` and the series has no prior snapshot, when the series still has an active tombstone, or when its `start_ms` is `Some(t)` with `t <= forgotten_ms` after tombstone displacement (while genuinely new post-`forgotten_ms` streams with `start_ms > forgotten_ms` count in full).
  - **Strict `Limits`, auth containment, transactional dedup, & byte bounds:** series, prefixes, overflow floors/caps, points, events, emitters, and symbol-pool entries remain within `Limits`, `memory_bytes` equals the charged total and never exceeds `max_bytes`, `HotRing::ingest` never stores a sample or event outside `source.grant` / `source.role`, and `IngestOutcome::Unauthorized` / `Backpressure` leave the emitter dedup bitmap unchanged.
- **Verification:**
  - Regenerate MIR hashes on Linux with `quest gate snek prove --write --affected metrics_ring`, verify with `just prove`, pass `just test` (Rust, WasmGC, LLVM wasm32), and update `rattle/metrics_ring/README.md` to promote these claims from tested to proven.

## Required

- [Enforce fail-closed auth, transactional dedup, and typed handles in metrics_ring](/quest/m1/ring-fail-closed-ingest-contract.md) - proves invariants once over the final reshaped and fail-closed `HotRing`

## Closes

- [Prove conservation and memory bounds for metrics_ring](https://github.com/moq-dev/metrics/issues/16)

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
