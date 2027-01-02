# [S] Accept verified moq-auth JWT tokens in moq-metrics

## Goal

Let `moq-metrics` authenticate peers with signed `moq-auth` JWT tokens alongside existing client certificates and opaque bearer tokens so one token serves both `moq-relay` and `moq-metrics` without maintaining a per-client entry in `auth.json`.

Non-goals: issuing tokens, removing client certificates or opaque bearer tokens, or implementing Tier 3 S3 object storage (tracked in [Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation](/quest/m3/server-tier3-s3.md)).

## Plan

The pinned [`moq_auth`](https://github.com/kixel-ai/snek/blob/d365086ff6a24bdb2ec04ad92686643d0d7663aa/rattle/moq_auth/src/claims.rt) lacks `push` and uses infallible allocation. Keep JWT access disabled until the shared rules cover both requirements. The compact Ed25519 envelope, OpenSSL verifier, lifetime predicate and live credential invalidation can be tested independently. When wiring the first verifier call, add its generated axiom and rationale to the native verdict.

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Split `moq-auth` out of `server-tier3-and-auth` (`[L]`):** `moq-auth` JWT verification only touches `rattle/metrics_server_core/src/auth.rt` and one OpenSSL signature-verification entry point in `rattle/metrics_server/native_ffi/seam.c`, with zero dependency on `MB04` ranged reads or unified store drivers; splitting it unlocks unified relay/collector tokens immediately after server hardening (rejected: keeping `#109` blocked behind the 4-quest storage/ranged-read chain).

- **Claims & authorization mapping (`rattle/metrics_server_core/src/auth.rt`):**
  - Parse and map verified `moq-auth` claims into a typed `Principal`: `subscribe` scopes become query `Grant`s and `push` scopes become ingest `Grant`s, strictly separated so one never authorizes the other.
  - Fix JWT principals to `PrincipalRole::Tenant` by default, allowing `PrincipalRole::Relay` only when explicitly bound on the operator's trusted verification key configuration—and **never** granting `PrincipalRole::System` from a JWT claim or root-scoped grant (keeping `/health`, `.self`, and `Action::Admin` strictly off-limits to JWTs).
  - Reuse the proven claim rules of `moq_auth` in `kixel-ai/snek` (rather than maintaining a second copy), preserving `#![never_panics]`, `#![total]`, `("", no_more)` / function-level `fallible_allocations`, and `Action` permission confinement proofs.
- **Signature verification (`rattle/metrics_server/native_ffi/seam.c`, `src/foreign.rt`):**
  - Verify JWT signatures in OpenSSL through one bounded function in `native_ffi/seam.c` with its explicit axiom and memory/syscall limit in `src/foreign.rt` and `metrics_server.verdict.axioms`.
  - Operator configuration names trusted verification keys and each key's fixed algorithm; the token header chooses neither key source nor algorithm (`alg=none` and algorithm confusion rejected fail-closed).
- **Clock checks & live revocation:**
  - Refuse tokens before `nbf`, after `exp`, whenever `metrics_server_core::clock` is `Gate::Unconfirmed`, **or while the sticky unconfirmed-jump latch is set**—so a backward wall-clock step that re-anchors ingest/queries after three steady readings can never resurrect expired JWTs until an operator confirms the clock or restarts.
  - Extend `auth.json` revocation support so revoking a token ID (`jti`) terminates its access within one second, matching opaque tokens and client certificates.
- **Verification:**
  - Test forged, truncated, expired, not-yet-valid, wrong-key, wrong-algorithm, revoked, cross-tenant, and backward-clock-step (post-reanchor latched state refusing expired JWTs) tokens over TLS against the compiled `moq-metrics` binary, plus verify JWTs cannot invoke `/health` or write `moq.*` unless key-bound as `Relay`.
  - Fuzz the token/claim parser in `tests/metrics_server_core.{rs,mjs}` across Rust and wasm32, including allocation-refusal sweeps verifying zero leaks and fail-closed behavior.
  - Regenerate and publish MIR for `metrics_server_core` and `metrics_server`; pass `nix develop --command just ci` on x86-64 Linux.

## Closes

- [metrics_server: accept verified moq-auth tokens](https://github.com/moq-dev/metrics/issues/109)

## Related

- [Fallible Rattle claim checks for each role](https://github.com/moq-dev/moq/issues/15234) - the collector needs separate `push` and `subscribe` ceilings without allocation aborts
- [Mount Service::Moq query tracks on moq-metrics and relay fan-out soak](/quest/m3/moq-query-tracks.md) - shares `moq-auth` token grants across relay and collector sessions

## Hosts

- linux - native server binary and MIR regeneration require Linux
- x86_64 - native executable backend targets x86-64 Linux
