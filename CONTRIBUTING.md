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

# Landing

Pull requests run no CI on self-hosted runners; the merge queue runs `just ci` on each merge candidate before landing to `main`.
Run `just ci` locally (or on a Linux proving host for `.rt` changes) before marking a PR ready.
