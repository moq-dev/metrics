# [S] Expose tenant deletion, live TLS certificate reload, and HA prefix failover verification

## Goal

Close the three remaining operational readiness gaps between `moq-metrics` and `VISION.md`: expose instant per-tenant deletion (`DELETE /v1/tenants/<tenant>` and `moq-metrics delete-tenant`), reload TLS server/CA certificates live without restarting the server, and verify dual-push HA collectors sharing one Tier 3 bucket under isolated `tier3-prefix` namespaces end to end.

Non-goals: multi-node coordination clusters, automated ACME certificate issuance, or changing `metrics_store::delete_tenant`'s two-window ring/log retention semantics.

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Add a dedicated operational readiness quest in `m3` after Tier 3 S3:** `VISION.md` commits to instant tenant deletion and zero-downtime single-binary HA pairs with isolated Tier 3 replica prefixes, and `rattle/metrics_server/README.md` (`"A new certificate needs a restart"`) currently requires a full server restart to rotate TLS certificates. Wiring `delete_tenant`, live TLS cert reload, and HA prefix failover verification right after Tier 3 S3 makes `moq-metrics` genuinely production-operable.

- **Tenant deletion surface & compaction fencing (`rattle/metrics_server_core/src/{auth,http}.rt`, `rattle/metrics_server/src/{main,serve,store,compaction}.rt`):**
  - Add `Action::Admin` confined strictly to `PrincipalRole::System` (proven in `auth.rt`, never grantable via JWTs), mount `DELETE /v1/tenants/<tenant>` validating `<tenant>` as a single canonical scope segment (refusing traversal, wildcards, or `.self`), and add `moq-metrics delete-tenant --data-dir ... --tenant ...` (plus Tier 3 flags) for offline/CLI operator use.
  - **Fence in-flight compaction and pending uploads against resurrection:** track a per-tenant deletion generation under the store lock; on delete, advance the tenant's generation, drop any cached `Compactor` and cancel/drop pending Tier 3 uploads for that tenant, and make `compaction::step` check the generation under the store lock before publishing any merged/rolled-up block (discarding stale outputs instead of writing them back after deletion).
  - Invoke the unified store driver's `delete_tenant` to purge this replica's Tier 2 local blocks, per-tenant `<tenant>/expired` span file and Tier 3 `<tier3-prefix>/%expired/<tenant>` copy (once [Remember what retention expired so a backward restart never answers it as empty](/quest/m3/store-expired-spans.md) lands; whichever quest lands second adds the expired-span cleanup), Tier 3 S3 objects under `<tier3-prefix>/<tenant>/`, and cached entries; document and return in JSON that deletion is **per-replica** (in a dual-push HA pair, operators send `DELETE` to each replica) along with deleted object count and whether active hot-ring/log data still requires a follow-up sweep after `2 * hot_ms` once ingest is revoked.
- **Live TLS certificate hot-reload (`rattle/metrics_server/src/{upkeep,main,foreign}.rt`, `native_ffi/seam.c`):**
  - Watch `certificate`, `key`, and `client-authority` inside `cert-dir` on `SIGHUP` and periodically with confined `Directory` reads after Landlock. Follow `upkeep::reload` in keeping file I/O off the store tick. Keep TLS reads independent of the one-second credential deadline.
  - Validate the new PEM bundle atomically via `metrics_tls_configure` (which already swaps `SSL_CTX` under lock while open sessions hold their existing reference); keep the previous `SSL_CTX` untouched and report the reload error on `/health` if any file is half-written or mismatched.
  - Update `rattle/metrics_server/README.md` (replacing `"A new certificate needs a restart"`) to document zero-downtime certificate rotation.
- **HA dual-push `tier3-prefix` failover verification (`tests/metrics_server.{rs,mjs}`):**
  - Run two compiled `moq-metrics` instances in `HaMicroBlockOnly { ha_confirmed: true }` mode backed by one local S3-compatible bucket using distinct `--tier3-prefix replica-a` and `--tier3-prefix replica-b` settings, pushing identical streams to both.
  - Verify isolated object prefixes (zero key collisions or double-counting), kill `replica-a` mid-load and verify `replica-b` serves exact continuous answers, restart `replica-a` from its own prefix, and exercise per-replica `DELETE /v1/tenants/<tenant>` (confirming deleting on `replica-a` leaves `replica-b`'s copy intact until deleted on `replica-b` too, and deleting on both purges only the target tenant while sibling tenants stay intact).
- **Verification:**
  - Add integration tests for `DELETE /v1/tenants/<tenant>` authorization (only `PrincipalRole::System`, rejecting `Tenant`/`Relay` and JWTs with `403` and invalid tenant segments with `400`), mid-compaction-merge delete race (verifying an in-flight merge for the deleted tenant is discarded and never resurrects history), live TLS leaf/CA rotation without dropping active HTTPS connections (including invalid-PEM reload leaving the active cert intact), and dual-push HA `tier3-prefix` isolation.
  - Regenerate and publish MIR for `metrics_server_core` and `metrics_server`; pass `nix develop --command just ci` on x86-64 Linux.

## Required

- [Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation](/quest/m3/server-tier3-s3.md) - provides Tier 3 S3 storage and `tier3-prefix` configuration tested by tenant deletion and HA failover

## Related

- [Remember what retention expired so a backward restart never answers it as empty](/quest/m3/store-expired-spans.md) - removes per-tenant `<tenant>/expired` files on explicit tenant deletion

## Hosts

- linux - native server binary, Landlock, and TLS rotation tests run on Linux
- x86_64 - native executable backend targets x86-64 Linux
