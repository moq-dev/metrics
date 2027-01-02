# Contributing

## Development

Install [Nix with flakes](https://nixos.org/download/) and [Quest](https://github.com/kixel-ai/quest/blob/main/SETUP.md).
The flake lock pins the Quest shell, `snek`, and the Rattle/LLVM tools.

Before pushing, run the checks affected by your changes. `just ci` and `just check` gate each task internally via `quest test` (Quest allocates CPU and memory per task) — do not wrap them in `quest gate` or nest `nix develop`.

```sh
nix develop --command just ci
```

For quest links, formatting, and workflow linting, run `nix develop .#check --command just check`. This shell skips the Rattle toolchain.

Supported gate platforms are `linux/x86_64`, `linux/aarch64`, and `macos/aarch64`. Inside `nix develop`, run individual checks with `just`:

| Command | What it checks |
| --- | --- |
| `just check` | Quest links (`quest check`), proof policy and repository rules (`tests/crates.mjs`), Rust/Nix/TOML/shell formatting, and GitHub workflow linting (`actionlint`, `zizmor`). Run `quest fmt` to format files. |
| `just prove` | On `linux/x86_64` or `linux/aarch64`, prove every Rattle crate and verify its MIR matches the committed hashes (`snek prove --check`). |
| `just test` | Fetch matching MIR and run the Rust (`mir2rs`) and wasm32 (`snek js`) contract tests for all translated crates on Linux or Apple silicon macOS. |
| `just ci` | Check quest links and run gate checks affected by the diff. Pass `--all` for every gate check on this host, including public MIR availability (`snek upload --check`), or `--no-cache` to rerun cached tasks. |

### Offline SDK tests

Nix prepares the SDK dependencies from `js/metrics/package-lock.json`, and Quest fetches the committed MIR and pinned external sources in the `sdk-mir` setup step. For a standalone run, enter `nix develop` and run `snek fetch --sources metrics_sdk` once per MIR revision before going offline. Then run `quest gate just test-crate metrics_sdk metrics_sdk`. The bundle test needs only loopback. Each run builds under `.tmp/crates/metrics_sdk/` and removes its directory on exit.

After a lockfile change, update `npmDepsHash` in `flake.nix` with the hash from `nix develop .#check --command prefetch-npm-deps js/metrics/package-lock.json`. The check shell works even when the old hash no longer matches.

### Hostile inputs and refused allocations

The harness in [`tests/common/`](tests/common) refuses each allocation of a call in turn, mutates golden inputs, and records Rust's answers in `parity.bin` beside the crate's `rs/` directory for wasm32 to match. The gate runs few mutations. Run more after changing a parser or the harness, or repeat one failing case by its seed. For the SDK, set `METRICS_FUZZ_SEED` on the standalone command above because the temporary binary is removed on exit.

```sh
METRICS_FUZZ_ITERS=50000 nix develop --command quest gate just test-crate metrics_wire metrics_wire --include-tests
METRICS_FUZZ_SEED=1234 .tmp/crates/metrics_wire/rs/test hostile_frames
```

## Proving and MIR hashes

For a quick trial on Linux, use a function prefix from Rattle's diagnostics. The trial skips callees and proves nothing. These examples try `metrics_core`, search the pinned library for a lemma, and explain which steps ran or came from cache.

```sh
just check-proof metrics_core scope-valid_text  # snek check metrics_core --only scope-valid_text
just lookup length append
just explain metrics_core
```

For each interpreted function, mark one inexpensive input in `mir/cases.txt` with a trailing ` miri` after its answer. The proof and upload checks require this marker.

After changing a Rattle crate, regenerate its MIR hashes on `linux/x86_64` or `linux/aarch64`:

```sh
nix develop --command quest gate snek prove --write --affected <crate>
```

Commit every updated `rattle/*/mir/` folder (hashes and any recorded interpreter answers in `mir/cases.txt`), including dependent crates re-proved by `--affected` (for example, `metrics_ring` when `metrics_wire` or `metrics_sketch` changes). Keep generated code and build artifacts in `.tmp/`, except the browser build of `metrics_sdk`: when it changes, run `nix develop --command just generate-sdk` and commit `js/metrics/generated/`.

A maintainer with [MIR store access](https://github.com/kixel-ai/snek/blob/main/docs/proving.md#in-another-repository) publishes missing packages to `https://mir.moq.dev` with `nix develop --command snek upload` (a light network upload; no `quest gate` needed) using the `SNEK_R2_ENDPOINT`, `SNEK_R2_BUCKET`, `SNEK_R2_ACCESS_KEY_ID`, and `SNEK_R2_SECRET_ACCESS_KEY` environment variables before the full gate runs. Anyone can fetch published MIR; fetching verifies that the MIR matches the committed sources without running the prover locally.

## Commits and PRs

PRs target `main` and land as squash commits, so the PR title becomes the commit subject.

- Use conventional-commit PR titles (`feat: ...`, `fix: ...`, `chore: ...`, `docs: ...`).
- Never commit compiled binaries or build output, except `js/metrics/generated/`.
- Keep PR bodies short and structured:
  - **Problem**: why this change is needed.
  - **Approach**: what changed and what is proven vs. tested.
  - **Impact**: any public API, wire format, or storage block format change.
  - **Alternatives**: notable alternatives considered.
  - **Follow-ups**: linked issues or quests.

## Landing

PR branches run no CI. The merge queue checks each squashed pick and runs `nix develop .#check --command just ci --fail-fast` on ARM64 Linux against the combined diff of a protected candidate, using the reusable workflow on `main`. The x86-64 Linux job runs tasks tagged `x86_64` in `quest.toml`, including the native server and the SDK. The SDK runs on both architectures. Landing requires both jobs.
