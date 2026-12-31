`moq-dev/metrics` is a MoQ-native live and historical metrics and structured-events engine in Rattle via [`snek`](https://github.com/kixel-ai/snek). See [README.md](README.md), [VISION.md](VISION.md), and [quest/README.md](quest/README.md).

# Architecture & Quality

- **Public repository discipline:** Keep this repository generic and standalone. Never mention customers, partners, prospects, or private deployment details (including commits and issues). `moq-dev/moq.pro` may be named only as a downstream consumer when needed.
- **Observability only:** Never couple billing/invoicing guarantees to the metrics pipeline.
- **Rattle-first, zero divergence:** Put all codecs, columnar encoders, sketch/histogram math, ring/cardinality bounds, query/PromQL/alert engines, ingest parsers (`metrics_prom`, `metrics_otlp`), and compaction/storage logic in proven `.rt` crates. Generate Rust (`mir2rs`) and browser WASM (`snek js`) from the same `.rt` cores. Use native `std::os::linux` / `std::fs::logged` / `std::net::dns` for disk and DNS; keep only unavoidable OS/crypto/compression edges (`zstd`/`snappy`, TLS/AEAD, batched UDP, HTTP/S3 sockets) behind small audited `native_ffi` seams and shrink them as Rattle's stdlib absorbs them.
- **Edge-only migration shims:** Keep Prometheus/OTLP/PromQL/Grafana compatibility quarantined in edge adapters. Never weaken native wire, ring, query, or block invariants for legacy quirks.
- **Prune and rewrite boldly:** Pre-1.0, prefer clean rewrites and breaking format upgrades over compat crutches or stacking patches on weak foundations. Delete code, shims, duplicate helpers, and stale quests that your change makes obsolete; file an issue or quest for unrelated dead weight.
- **Two-tier pre-1.0 proof bar; never weaken guarantees:**
  - **Tier A (mandatory on every PR):** Pure/sans-IO crates must use `#![never_panics]`, `#![total]`, fail-closed `("", no_more)` defaults in `specs/Allows.antt` (naming only allocating/dropping paths under `fallible_allocations`, **never** `unrestricted`), authorization/grant/role confinement, codec/format structural bounds, and a `<!-- proven -->` table in each crate's `README.md` stating what MIR proves vs. what tests cover. OS-facing binaries must use `calls_named [...]` syscall allowlists and Landlock.
  - **Tier B (defer to `m4` / post-integration stability):** Multi-thousand-line internal state-machine, conservation, or `std::algebra` PCM proof towers wait until the crate's schema and APIs have survived `metrics_store`/`metrics_server` integration so they do not cement moving pre-1.0 schemas or preempt the vertical slice; back those properties with differential oracles, OOM-injection sweeps, and crash simulations in the interim.
  - Encode invariants in types (`ghost valid`, private validated fields) and write bidirectional contracts (`ensures accepts`, round-trip specs on shared codecs like `metrics_core::varint`) — never weaken specs or allowances to get green.
  - Make invalid math, ranges, and auth unrepresentable past the parse edge (`metrics_core::{Finite, NonNegativeFinite, Scope, Grant, PrincipalRole, TimeRange}`) and propagate degradation explicitly via `DataQuality`; never let `NaN`/`±Inf`, counter resets, or overflow silently poison results.
  - Bound peer memory, cardinality, and CPU (no quadratic scans, linear-time regex NFA, `SeededState` SipHash-1-3, exact Delta prefix-overflow folding, fail-loud cumulative shedding).
  - Back every unproven boundary (`mir2rs`, `snek js`, FFI, allocators, concurrency, durability) with differential oracles, byte-mutation/truncation fuzzing, OOM-injection tests, or deterministic crash/HA simulations.
- **Report Rattle/Snek improvements:** File GitHub issues on `kixel-ai/rattle` (language, compiler, stdlib, prover) and `kixel-ai/snek` (`snek`, `mir2rs`, `mir2llvm`, `snek js`, FFI, packaging) with the `moq-dev/metrics` crate/PR, concrete use-case, and workaround.

# Development

PRs target `main` (PR branches run no CI; the merge queue gates each squashed pick).

- **Docs/quest/workflow edits:** `nix develop .#check --command just check` (skips the Rattle toolchain).
- **Code/Rattle edits:** `nix develop --command just ci` (diff-scoped; pass `--all` after shared infra/pin edits).
- **Fast proof loop (Linux):** `just check-proof <crate> <prefix>`, `just lookup <words>`, `just explain <crate>`.
- **Regenerate & publish MIR (x86-64 or ARM64 Linux):** `nix develop --command quest gate snek prove --write --affected <crate>` and commit all updated `rattle/*/mir/` directories; a maintainer with MIR store access publishes missing packages with `quest gate snek upload` (see [CONTRIBUTING.md](CONTRIBUTING.md)). macOS fetches published MIR and tests Rust and wasm32.

Quests: before any work, run `quest context` and follow it, or read https://github.com/kixel-ai/quest/blob/main/docs/context.md where `quest` is not installed, unless this session already holds its rules.
