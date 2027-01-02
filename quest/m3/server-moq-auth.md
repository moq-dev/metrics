# [S] Accept verified moq-auth JWT tokens in moq-metrics

## Goal

Let a peer use one signed `moq-auth` JWT for `moq-relay` and `moq-metrics` without a per-client entry in `auth.json`. Keep opaque bearer tokens and client certificates. Token issuance and Tier 3 storage are separate.

## Waiting

- moq-dev/moq: [Provide fallible, role-separated Rattle claim checks](https://github.com/moq-dev/moq/issues/15234). After the separate dependency update, verify that the pinned API validates token IDs and bounds rooted `subscribe` and `push` prefixes independently against the key under `fallible_allocations`. A publish-only token must grant no push.

## Plan

Decided 2027-01-02 (`Maintainer:`, `/quest-back`):
- ✅ **One prefix per grant:** A principal holds separate optional read and push `metrics_core::Grant`s, each `Root` or one prefix, so a grant never spans several tenants without being `Root`. Refuse a token that names more than one metrics prefix for either verb. Revisit when a real caller needs sibling prefixes in one tenant (rejected: prefix sets in `Grant`, which add proof and isolation surface to every crate; synthetic owners for cross-tenant grants; silently using the first prefix).

- Resume from the [verifier spike](https://github.com/moq-dev/metrics/tree/spike/moq-auth-verifier). Its [last commit](https://github.com/moq-dev/metrics/commit/b66029cdcf909510111968440cdb4df12426882d) isolates compact JWS parsing, the OpenSSL Ed25519 seam, lifetime checks and their tests. Regenerate MIR against the current base.
- Configure trusted keys and a fixed algorithm for each in `auth.json`. Refuse unknown keys, algorithm negotiation, `none`, invalid signatures and missing or malformed required claims. Add the bounded foreign contract and its generated axiom with rationale in `metrics_server.verdict.axioms` when wiring the verifier.
- Reuse the shared `moq_auth` rules. Prove separate query grants from `subscribe` + read-only `mounts` and ingest grants from `push` in `metrics_server_core`. Before constructing `metrics_core::Grant`, normalize `.metrics/<scope>` prefixes in `subscribe` (and `mounts: { ".metrics": ".metrics/<root>" }`, mapping bare `".metrics"` to `Grant::Root` only when explicitly permitted by non-Tenant role rules and rejecting every other forbidden dot-segment fail-closed) into plain `metrics_core::Scope` read grants so the exact same JWT issued for `moq-relay` works identically on HTTPS `/v1/query` + PromQL and direct `Service::Moq` sessions. Preserve `never_panics`, `total`, `no_more` and per-function fallible allocation. Default to Tenant. Only an explicit key binding may grant Relay and writes to `moq.*`. No JWT, even at root, may grant System, admin, `/health` or `.self`.
- Split the single grant and its `may_subscribe`/`may_push` flags in `Principal` into those two grants, so a token may read `acme` but push only `acme/web`. Keep `auth.json` unchanged: its one `scope` fills each allowed verb. Query admission uses the read grant's tenant, and `Envelope::owner` uses the push grant's.
- Ignore `subscribe` prefixes outside `.metrics`, such as media paths, because they grant no metrics reads. After normalizing each verb to absolute scopes, drop those covered by another before counting. Refuse the whole token with a distinct error if more than one remains for a verb.
- Enforce inclusive `nbf` and exclusive `exp` with a confirmed clock. Refuse while the sticky jump latch is set, including after a backward step re-anchors ordinary service. Revoke `jti` through the existing one-second credential checks on connections, readers and partial TLS writes.
- Exercise valid, forged, truncated, expired, premature, wrong-key, wrong-algorithm, revoked and cross-tenant JWTs (including `subscribe: [".metrics/acme"]` and `mounts: { ".metrics": ".metrics/acme" }` tokens verified identically across HTTPS `/v1/query`, PromQL, and direct session claim translation) against the compiled server over TLS. Cover role boundaries, direction of grants, differing read and push prefixes, ignored media prefixes, redundant prefixes, refusal of sibling and cross-tenant prefixes and post-reanchor refusal. Fuzz token and claim parsing across Rust and wasm32 with `fuzz::HeapLimit` and allocation-refusal sweeps. Regenerate and publish affected MIR and run `just ci` on x86-64 Linux.

## Closes

- [metrics_server: accept verified moq-auth tokens](https://github.com/moq-dev/metrics/issues/109)

## Related

- [Mount Service::Moq query tracks on moq-metrics and relay fan-out soak](/quest/m3/moq-query-tracks.md) - reuses this JWT verifier and `.metrics/<scope>` / `mounts` claim normalization on direct `Service::Moq` sessions

## Hosts

- linux - native server binary and MIR regeneration require Linux
- x86_64 - native executable backend targets x86-64 Linux
