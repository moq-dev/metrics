# Commits

PRs into `main` land as squash commits, so the PR title becomes the commit subject.

- Use conventional-commit subjects (`feat: ...`, `fix: ...`, `chore: ...`, `docs: ...`).
- Never commit compiled binaries or build output.

# PRs

Keep the body short and structured, not narrated. Include:

- **Problem**: why this change is needed.
- **Approach**: what changed and what is proven vs tested.
- **Impact**: any public API, wire format, or storage block format change.
- **Alternatives**: notable alternatives considered.
- **Follow-ups**: linked issues or quests.

# Development

Install [Nix with flakes](https://nixos.org/download/) and [Quest](https://github.com/kixel-ai/quest/blob/main/SETUP.md).
Run `nix develop --command quest gate just ci` before pushing. The lock file pins Quest's shell and the Rattle tools.
Inside `nix develop`, use these commands for individual checks.

| Command | What it checks |
| --- | --- |
| `just check` | Quest links, Rust, Nix, TOML and shell formatting, and workflow linting. Use `quest fmt` to format files. |
| `just prove` | On x86-64 or ARM64 Linux, prove the Rattle crates and compare their MIR with the committed hashes. |
| `just test` | Fetch matching MIR and run the [smoke tests](rattle/metrics_smoke/README.md) in Rust and Node.js on Linux or Apple silicon macOS. |
| `just ci` | Run the full gate for this host, including a public MIR availability check. Pass `--no-cache` to rerun Quest tasks. |

After changing a translated crate, run `quest gate snek prove --write --affected metrics_smoke` on Linux, substituting the crate you changed.
Commit the hashes in `mir/`. Keep generated code and binaries in `.tmp/`.
A maintainer with [MIR store access](https://github.com/kixel-ai/rattle2/blob/main/docs/proving.md#in-another-repository) runs `quest gate snek upload` to publish missing packages by hash before the full gate. Anyone can fetch them. Fetching checks that the MIR matches the sources and proves nothing locally.

# Landing

PR branches run no CI. The merge queue runs `just ci --fail-fast` on a protected candidate using the reusable workflow from `main`.
