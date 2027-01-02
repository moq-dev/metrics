# [S] Accept verified moq-auth JWT tokens in moq-metrics

## Goal

Let a peer use one signed `moq-auth` JWT for `moq-relay` and `moq-metrics` without a per-client entry in `auth.json`. Keep opaque bearer tokens and client certificates. Token issuance and Tier 3 storage are separate.

## Waiting

- moq-dev/moq: [Provide fallible, role-separated Rattle claim checks](https://github.com/moq-dev/moq/issues/15234). After the separate dependency update, verify that the pinned API validates token IDs and bounds rooted `subscribe` and `push` prefixes independently against the key under `fallible_allocations`. A publish-only token must grant no push.

## Plan

- Resume from the [verifier spike](https://github.com/moq-dev/metrics/tree/spike/moq-auth-verifier). Its [last commit](https://github.com/moq-dev/metrics/commit/b66029cdcf909510111968440cdb4df12426882d) isolates compact JWS parsing, the OpenSSL Ed25519 seam, lifetime checks and their tests. Regenerate MIR against the current base.
- Configure trusted keys and a fixed algorithm for each in `auth.json`. Refuse unknown keys, algorithm negotiation, `none`, invalid signatures and missing or malformed required claims. Add the bounded foreign contract and its generated axiom with rationale in `metrics_server.verdict.axioms` when wiring the verifier.
- Reuse the shared `moq_auth` rules. Prove separate query grants from `subscribe` and ingest grants from `push` in `metrics_server_core`. Preserve `never_panics`, `total`, `no_more` and per-function fallible allocation. Default to Tenant. Only an explicit key binding may grant Relay and writes to `moq.*`. No JWT, even at root, may grant System, admin, `/health` or `.self`.
- Enforce inclusive `nbf` and exclusive `exp` with a confirmed clock. Refuse while the sticky jump latch is set, including after a backward step re-anchors ordinary service. Revoke `jti` through the existing one-second credential checks on connections, readers and partial TLS writes.
- Exercise valid, forged, truncated, expired, premature, wrong-key, wrong-algorithm, revoked and cross-tenant JWTs against the compiled server over TLS. Cover role boundaries, direction of grants and post-reanchor refusal. Fuzz token and claim parsing across Rust and wasm32 with `fuzz::HeapLimit` and allocation-refusal sweeps. Regenerate and publish affected MIR and run `just ci` on x86-64 Linux.

## Closes

- [metrics_server: accept verified moq-auth tokens](https://github.com/moq-dev/metrics/issues/109)

## Related

- [Mount Service::Moq query tracks on moq-metrics and relay fan-out soak](/quest/m3/moq-query-tracks.md) - shares token grants across relay and collector sessions

## Hosts

- linux - native server binary and MIR regeneration require Linux
- x86_64 - native executable backend targets x86-64 Linux
