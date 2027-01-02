# [M] Store and read blocks in S3-compatible Tier 3 object storage with replica prefix isolation

## Goal

Wire S3-compatible Tier 3 object storage (S3/B2/R2) into `moq-metrics` on top of the unified Rattle store driver so history outlives local collector disks, queries fetch cold footers and pages via authenticated `MB05` ranged GETs, and dual-push HA pairs can share one bucket safely using isolated `tier3-prefix` namespaces without ever double-counting distinct `ring_epoch` copies.

Non-goals: changing the `MB05` block format or block naming rules, sharing one prefix between collectors that compact the same tenant, `moq-auth` JWT verification (tracked in [Accept verified moq-auth JWT tokens in moq-metrics](/quest/m3/server-moq-auth.md)), or tenant deletion / TLS certificate hot-reload (tracked in [Expose tenant deletion, live TLS certificate reload, and HA prefix failover verification](/quest/m3/server-ops-tenant-delete-and-tls-reload.md)).

## Plan

Decided 2027-01-01 (maintainer, `/quest-plan`):
- ✅ **Split Tier 3 S3 from `moq-auth` and build on the unified Rattle store driver:** Sequencing `m3/store-linux-logged-fs.md` ahead of Tier 3 S3 lets S3 plug directly into one unified Rattle driver state machine instead of implementing S3 orchestration on `metrics_server/src/{store,compaction}.rt` and immediately rewriting it (rejected: keeping `store-linux-logged-fs` in `m4` after S3; bundling `#108` and `#109` in one `[L]` quest).
- ✅ **Include `tier3-prefix` in Tier 3 configuration:** `VISION.md` specifies dual-push HA pairs writing to isolated buckets or replica prefixes; adding validated `tier3-prefix` alongside `tier3-endpoint` and `tier3-bucket` now prevents HA deployments from needing separate buckets per collector.

- **Configuration, DNS refresh, & Landlock confinement (`rattle/metrics_server_core/src/config.rt`, `rattle/metrics_server/src/{main,confine}.rt`):**
  - Enable `tier3-endpoint`, `tier3-bucket`, and optional validated `tier3-prefix` (strict path-segment hygiene, preventing cross-prefix traversal or sibling-prefix collisions) plus credentials loaded before Landlock.
  - Open the system DNS `Resolver` before confinement and grant Landlock outbound TCP connect right (`LANDLOCK_ACCESS_NET_CONNECT_TCP`) strictly to the endpoint port (plus DNS if re-resolving via configured resolver; still granting zero outbound connect rights when Tier 3 is unconfigured). Keep all returned endpoint addresses and rotate/re-resolve periodically or on connect failure so S3 endpoint IP rotation never wedges the server until restart. Name outbound connect syscalls exclusively on the transport module in `specs/Allows.antt`.
- **Outbound TLS seam (`rattle/metrics_server/`):**
  - Use Rattle stdlib TLS if available by then; otherwise add bounded outbound TLS client entry points to `native_ffi/seam.c` with explicit axioms and limits in `src/foreign.rt` and `metrics_server.verdict.axioms`, verifying peer certificate chain and endpoint hostname (and structured so `m4/server-alerting-and-cli.md` can reuse the same outbound TLS client seam).
- **Sans-IO S3 protocol & SigV4 (`rattle/metrics_server_core/`):**
  - Implement sans-IO AWS SigV4 request signing, conditional creates (`If-None-Match: *` / idempotent put-if-absent), bounded `ListObjectsV2` listings scoped to `<tier3-prefix>/` (supporting both per-tenant prefix queries `<tier3-prefix>/<tenant>/` and bounded delimiter-based tenant enumeration below `<tier3-prefix>/` for `Objects::tenants()` compaction discovery and empty-prefix root queries), bounded `Range` suffix/byte-range requests (`200`/`206`/`416` with strict `Content-Range` parsing and `ETag`/`total_len` validation), and status classification in `rattle/metrics_server_core`, verified against official AWS SigV4 test vectors.
- **Tier 2 local-first durability + decoupled Tier 3 upload queue & migration (`rattle/metrics_server/`):**
  - Tier 3 **supplements** local Tier 2 (`<data-dir>/blocks`), matching `VISION.md`'s 3-tier model: on flush, `Store::publish` commits the flushed blocks durably to local Tier 2 first and advances `checkpoint` so `Engine::admit` never stalls (`Backpressure`) during an S3 outage, while recording those blocks in a bounded durable Tier 3 upload queue flushed asynchronously in the background without holding the store lock.
  - Local Tier 2 blocks become eligible for local disk eviction/pruning only after confirmed uploaded to S3 (or retention expiry), and on startup when Tier 3 is first enabled over an existing `<data-dir>/blocks`, pre-existing local blocks not yet uploaded are automatically enqueued for upload under `<tier3-prefix>/` while queries immediately read the union of local Tier 2 and remote Tier 3 objects (deduplicated by block key).
  - Fetch cold footers and wanted pages from Tier 3 by `MB05` ranged GETs, verify cryptographic hashes before decompressing or caching, and bound peer memory when object storage stalls.
- **Verification:**
  - Test the compiled `moq-metrics` binary against a local S3-compatible server that injects failures, stalls, outages (verifying local ingest continues uninterrupted while S3 is down and drains the durable upload queue once S3 returns), duplicate writes, and mid-transfer disconnects; test enabling Tier 3 over a pre-populated `<data-dir>/blocks` directory (verifying old local blocks remain queryable immediately and upload cleanly); test cold restart with an empty `<data-dir>` against a populated bucket (verifying delimiter tenant discovery for compaction and root queries); and `SIGKILL` at each step of flush, upload, and compaction confirming zero lost or double-counted acknowledged samples.
  - Measure a cold-cache query over a day of blocks in `just soak`.
  - Regenerate and publish MIR for `metrics_server_core` and `metrics_server`; pass `nix develop --command just ci` on x86-64 Linux.

## Required

- [Unify metrics_store driver and Linux persistence in Rattle, retiring native_ffi Rust driver](/quest/m3/store-linux-logged-fs.md) - provides the single unified Rattle store driver (including ranged reads and settled server locking/Landlock) that Tier 3 S3 plugs into
- [Upgrade blocks to MB05 with compressed delta footers and selective chunk decoding](/quest/m3/perf-block-mb05-footer-and-selective-decode.md) - lands compressed delta footers and chunk offset tables before immutable objects are written to Tier 3 S3 so S3 never accumulates `MB04` format debt

## Closes

- [metrics_server: store blocks in S3-compatible object storage](https://github.com/moq-dev/metrics/issues/108)

## Related

- [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) - keeps cold compressed-page caching scoped to Tier 3 remote reads while local Tier 2 uses `Arc<Index>` footer caching + `pread`
- [Remember what retention expired so a backward restart never answers it as empty](/quest/m3/store-expired-spans.md) - whichever lands second keeps the expired spans below `tier3-prefix` too
- [Expose tenant deletion, live TLS certificate reload, and HA prefix failover verification](/quest/m3/server-ops-tenant-delete-and-tls-reload.md) - adds `delete_tenant` over Tier 3 objects and end-to-end HA `tier3-prefix` failover tests
- [Mount live alert loop, HA webhook/SMTP delivery, and alert-test CLI on moq-metrics](/quest/m4/server-alerting-and-cli.md) - reuses the outbound TLS client and Landlock TCP egress seam

## Hosts

- linux - native server binary and Landlock confinement require Linux
- x86_64 - native executable backend targets x86-64 Linux
