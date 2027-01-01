# [S] Enforce decoder heap-amplification ceilings in tests/common

## Goal

Convert the prose rule against untrusted-length `try_reserve_exact` memory amplification into a mechanical guard in `tests/common/{alloc,fuzz}.rs`, failing CI automatically if any mutated or truncated hostile input allocates memory disproportionate to its byte length across parser and decoder crate suites.

Non-goals: capping legitimate large-batch decoding beyond a generous multiplier, or changing Rattle allocator semantics.

## Plan

- **Track peak allocation metrics in `tests/common/alloc.rs`:**
  - Build on `alloc::peak`, which gives the most bytes that a call held at once. Add a thread-local `MAX_ALLOC` beside its `PEAK` (largest single allocation layout size requested during a call), zeroing/restoring cleanly around each measured call.
  - Expose `alloc::bounded(max_live: usize, max_single: usize, run: impl FnOnce() -> T) -> T` (or a ratio-based helper `alloc::bounded_for_input(input_len, multiplier, slack, run)`) that fails loudly with input length, peak live bytes, and largest single allocation when exceeded — even when the call returns `Err(...)` and frees everything before returning (which `leaks_nothing` alone misses).
- **Wire the amplification guard into parser/decoder fuzz loops:**
  - Add `fuzz::bounded_cases` (or wrap decoder calls inside `fuzz::cases`) across `tests/metrics_wire.rs`, `tests/metrics_block.rs`, `tests/metrics_prom.rs`, `tests/metrics_otlp.rs`, `tests/metrics_query.rs`, `tests/metrics_promql.rs`, `tests/metrics_store.rs`, and `tests/metrics_serve.rs` (when present) using documented per-codec byte ceilings grounded in each format's worst-case valid expansion plus fixed overhead. `frame_answer` in `tests/metrics_wire.rs` already holds every wire frame to `MEMORY_PER_BYTE`: move that check onto the shared helper instead of adding a second wire ceiling.
  - Add a negative-control unit test in `tests/common/` (or a crate suite) proving `alloc::bounded` catches a synthetic truncated-input `Vec::try_reserve_exact` spike that frees on error.
- **Verification:**
  - Run `nix develop --command just ci` (touches `tests/common/**`, exercising every crate suite across Rust and wasm32) and a deeper `METRICS_FUZZ_ITERS=20000` sweep on wire/block/prom/otlp suites.
