# [M] Prove Delta conservation, no-fake-increase, and memory bounds for metrics_ring

## Goal

Formally prove in Rattle (`.antt` specs and proofs) the core correctness and resource-bound invariants of the reshaped `rattle/metrics_ring::HotRing` across arbitrary call sequences — Delta conservation, zero fake cumulative increases, `Limits` enforcement, and `memory_bytes <= max_bytes` — and update `rattle/metrics_ring/README.md`'s `<!-- proven -->` table.

Non-goals: modifying `HotRing`'s public API or runtime layout beyond minor proof-structuring refactors.

## Plan

- **Table & ring invariants (`rattle/metrics_ring/specs/`, `proofs/`):**
  - State and prove partition invariants for the disjoint `exact_series` and `overflow_series` slabs (hash chains, LRU order, and free list partition the slots), list-model invariants for per-series circular `Ring` buffers, reference-count invariants for the string/symbol pool, and per-prefix series/overflow/event counters.
- **Theorem-level safety & conservation properties:**
  - **Delta conservation:** for any metric name, the sum of totals across live integer Delta series (exact + overflow) plus evicted totals equals the sum of all Delta samples that `ingest` reported as stored or folded; likewise for exponential histogram bucket counts up to scale reduction (composing with `metrics_sketch`'s proven mass conservation).
  - **No fake increase:** a cumulative snapshot adds `0` when its `start_ms` is `None` and the series has no prior snapshot, or when the series was previously evicted — including after its tombstone was displaced past `forgotten_ms`.
  - **Strict `Limits` & byte bounds:** series, prefixes, overflow caps, points, events, emitters, and symbol-pool entries remain within `Limits`, and `memory_bytes` equals the charged total and never exceeds `max_bytes`.
- **Verification:**
  - Regenerate MIR hashes on Linux (`just prove`), pass `just test` (Rust, WasmGC, LLVM wasm32), and update `rattle/metrics_ring/README.md` to promote these four claims from tested to proven.

## Required

- [Reshape metrics_ring with pooled overflow, string interning, unified histograms, and O(1) live hooks](/quest/m1/ring-reshape-and-live-hooks.md) - proves invariants over the simplified 2-slab, string-interned `HotRing`

## Closes

- [Prove conservation and memory bounds for metrics_ring](https://github.com/moq-dev/metrics/issues/16)

## Hosts

- linux - Rattle proving requires x86-64 or ARM64 Linux
