`moq-dev/metrics` is a MoQ-native live and historical metrics and structured-events engine in Rattle via [`snek`](https://github.com/kixel-ai/snek).

# Rules

- **Public, standalone repo:** Never name customers, partners, prospects, or private deployment details (including in commits and issues); `moq-dev/moq.pro` may be named only as a downstream consumer.
- **Rattle-first, zero divergence:** Keep all core logic in proven `.rt` crates under `rattle/` (generating Rust via `mir2rs` and WASM via `snek js`; see [rattle/AGENTS.md](rattle/AGENTS.md)). Restrict `native_ffi` to unavoidable OS, crypto, compression, and network seams.
- **Edge-only compatibility:** Quarantine Prometheus/OTLP/PromQL/Grafana quirks in edge adapters; never weaken native wire, ring, query, or block invariants.

# Development

PRs target `main` (PR branches run no CI; the merge queue gates each squashed pick). `just ci` and `just check` gate tasks internally via `quest test` — never wrap them in `quest gate` or nest `nix develop`.

- **Docs/quest/workflow edits:** `nix develop .#check --command just check`
- **Code/Rattle edits:** `nix develop --command just ci` (diff-scoped; pass `--all` after shared infra/pin edits)
- **Regenerate & publish MIR (Linux):** `nix develop --command quest gate snek prove --write --affected <crate>`, commit all updated `rattle/*/mir/`, and publish missing packages with `nix develop --command snek upload` (ungated; see [CONTRIBUTING.md](CONTRIBUTING.md) for `SNEK_R2_*` env vars). macOS fetches published MIR and tests Rust and wasm32.

Quests: before any work, run `quest context` and follow it, or read https://github.com/kixel-ai/quest/blob/main/docs/context.md where `quest` is not installed, unless this session already holds its rules.
