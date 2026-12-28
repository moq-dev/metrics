`moq-dev/metrics` is a MoQ-native live and historical metrics and structured-events engine, written in Rattle via `snek` (`kixel-ai/rattle2`). See [README.md](README.md), [VISION.md](VISION.md), and [quest/README.md](quest/README.md).

# Required

- **Public repository discipline:** Keep this repository completely generic and standalone. Never mention customers, partners, prospects, or private deployment details (including in commit messages and issues). `moq-dev/moq.pro` may be named only as a downstream consumer when needed.
- **Rattle-first:** All protocol codecs, compression, histogram/sketch math, hot-ring/cardinality bounds, incremental query evaluation, and block/compaction logic live in native `.rt` crates proven via `snek`. Keep OS/network/storage edges (TLS/AEAD, batched UDP, disk fsync, HTTP/OTLP/PRW, S3/B2) behind small, audited `native_ffi` seams (and platform shims where needed) until Rattle's stdlib absorbs them.
- **State what is proven vs tested:** Rattle proves properties about its MIR (memory safety, `#![never_panics]`, bounds, round-trips, OOM-abort freedom under `specs/Allows.antt`). Foreign axioms, `mir2rs`/`mir2llvm` codegen, network I/O, and storage durability are tested — document both explicitly in each crate's README.
- **Bound peer resources by design:** Every series map, label dictionary, ring buffer, active query, and event batch must enforce hard memory/cardinality ceilings with proven per-prefix overflow handling (exact folding for Delta streams, fail-loud shedding with diagnostic counters for uncapped cumulative streams) and seeded hashing (`SeededState`) so hostile or high-cardinality inputs can never OOM or hash-flood the engine.
- **Fail loud on invalid math/inputs:** Handle `NaN`, `±Inf`, and timestamp/counter boundary violations explicitly at ingestion (`MaybeNan<f64>`, explicit `Option<start_ms>` reset semantics, and explicit end-of-series markers); never let `NaN` silently poison gauges or histograms.
- **Observability only:** Never couple billing/invoicing guarantees to the metrics pipeline.
- **Zero Rust↔JS divergence:** Generate Rust crates (`mir2rs`) and browser bindings (wasm32) from the same `.rt` cores. Keep the implementation in Rattle.
- **Report Rattle/Snek improvements:** File GitHub issues for any improvements you want in the Rattle language, compiler, stdlib, or prover on `kixel-ai/rattle`, and for `snek`, translation (`mir2rs`, `mir2llvm`, `snek js`), FFI, or packaging improvements on `kixel-ai/rattle2` (include the `moq-dev/metrics` crate/PR, concrete use-case, and any workaround).

# Development

PRs target `main`. Run `quest check` on quest edits and `nix develop --command quest gate just ci` before pushing.
After a Rattle change, regenerate the MIR hashes on x86-64 or ARM64 Linux. A maintainer with MIR store access publishes the package as described in [CONTRIBUTING.md](CONTRIBUTING.md).
macOS fetches the matching MIR and tests the generated Rust and WebAssembly.

Quests: before any work, run `quest context` and follow it, or read https://github.com/kixel-ai/quest/blob/main/docs/context.md where `quest` is not installed, unless this session already holds its rules.
