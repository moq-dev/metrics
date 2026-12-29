# [M] Assemble native x86-64 Linux Rattle server binary and HTTP/JSON API

## Goal

Assemble `moq-metrics`: a single static native x86-64 Linux server binary compiled from Rattle via `snek` (`std::os::linux` `epoll`/`timerfd`/disk `fsync` + Landlock confinement + `specs/Allows.antt` `calls_named [...]` syscall allowlists & `all_but runs_out_of_heap` OOM-abort freedom on Rattle allocations, keeping small audited `native_ffi` seams only for TLS/AEAD, batched UDP until `kixel-ai/rattle#10`, HTTP/S3 TLS client, and `zstd`) hosting a transport-agnostic sans-IO `Engine` (3-tier storage + background compaction + live views) and an authenticated HTTP/JSON query API so the server binary ships and soak-tests immediately after `m2` while `m3/ingest-adapters.md`, `m3/kixel-push-ingest.md`, and `m3/moq-query-tracks.md` mount their HTTP and MoQ transports onto it.

Non-goals: gating the server binary on upstream `kixel-net` Rattle porting (`/quest/m3/kixel-push-ingest.md`), PromQL HTTP endpoints (`/quest/m4/promql-compat-and-alerts.md`), or distributed sharding rings (HA runs as a dual-push active/active pair where emitters push to both nodes so each node holds a complete independent copy).

## Plan

Decided 2026-12-28 (afk, /quest-afk):
- ✅ **Fail-closed startup config validation (`DurabilityMode`, monotonic retention, `Limits`), compile-time `AuthorizedPlan` on `/v1/query`, and `DataQuality` in HTTP responses:** Rejecting invalid durability, retention, and cardinality combinations before listening prevents operators from deploying misconfigured collectors, while `AuthorizedPlan` and `DataQuality` ensure HTTP clients/agents cannot bypass scope grants or misread overflow-degraded results as exact (alternatives: warn-and-clamp config at startup; return bare rows without quality flags).

- **Transport-agnostic sans-IO engine & native verified Linux runtime (`rattle/metrics_server/src/main.rt`):**
  - Keep the core `Engine` transport-agnostic (accepting authenticated `(metrics_ring::Source, metrics_wire::Batch)` pushes and returning stitched `metrics_live` / `metrics_store` frame streams for `metrics_query::AuthorizedPlan` + `metrics_core::TimeRange`) so HTTP ingest/query works on day one and `kixel-net` `PUBLISH` + `Service::Moq` tracks mount cleanly onto the same loop without restructuring the server.
  - Follow `rattle/native_relay` and `rattle/native_moq`: single-binary worker loop with explicit config (listen addresses, TLS/mTLS identity, revocation/grant table watcher, local Tier 2 data directory, optional S3/B2 Tier 3 bucket, required `DurabilityMode`, monotonic retention windows, and validated `Limits` + CSPRNG `HashSeed`). Fail closed at startup on any config violation (`RingInitError`, non-monotonic retention, missing `DurabilityMode`, or flush interval `>= hot_window`).
  - Follow `rattle/native_relay` and `rattle/native_moq`: explicit config read via panic-free **`std::env::{try_args, var_bytes}`**, monotonic clocks via **`std::time::Instant::try_now()`**, native DNS via **`std::net::dns::Resolver`** (zero libc `getaddrinfo` FFI), disk micro-block persistence via **`std::os::linux` + `std::fs::logged`**, and post-compaction RSS reclamation via **`std::alloc::release_kept()`**.
  - **Deadlock-free verified multi-threading:** coordinate ingest, concurrent HTTP/MoQ historical queries, shared live views, and background compaction/S3 upload using **`RwLock<T, Leveled>` + `main-lock_limit`** (compile-time deadlock freedom; avoid unleveled `#[partial]` `KeyedMutex`), **`std::sync::promise`** for one-shot shutdown/flush signaling (or `doorbell`-style leveled `Condvar::listen` + linear `Duty` for recurring wakes, since `Condvar::promise` allocates a fresh condvar per call), **`std::thread::{Scope, Scope::defer, join}`** (parallel Tier 2/3 block range scans + guaranteed `SIGTERM` flush before exit), **`core::sync::{SetOnce, TakeOnce, KeyedOnce}`** (lock-free sealed micro-block handoff and lazy indexes), and **`#[repr(align(64))]`** cache-line padding on hot shard/counter structs.
  - Lock down filesystem paths (data dir + cert dir only) with `rattle/lockdown` (Landlock) before accepting any peer packet, enforce a compile-time proven syscall manifest via **`specs/Allows.antt` `calls_named [...]`** (mirroring `native_relay/specs/Allows.antt`), and handle `SIGTERM`/`SIGINT` via `std::signal::Signals` to flush hot rings into sealed Tier 2 micro-blocks cleanly.
  - Document every remaining foreign axiom explicitly in `.verdict.axioms` and `README.md` (`<!-- proven -->` table).
- **Clock-jump recovery:**
  - On `ClockJump` from ingest or sweep, pause admission and verify the leap against the trusted OS clock independently of peer timestamps. Flush pending data before calling `HotRing::advance_clock` once and resuming. Until then, return HTTP `503` or a pre-append push refusal. Test suspend/resume and an unconfirmed jump.
- **Authenticated HTTP/JSON API for CLI and agents:**
  - Every HTTP route requires an authenticated identity (mTLS client cert or verified `moq-auth` bearer token) constructing a typed `metrics_core::Grant` and `PrincipalRole`; unauthenticated or out-of-scope requests fail closed (`401`/`403`). Derive each route’s grant only from scopes authorized for that action. Require `subscribe` for queries including PromQL and `push` for ingest.
  - `POST /v1/query` — authorize the query into an `AuthorizedPlan` against the caller's `Grant`, execute the half-open `TimeRange` query, and return compact JSON/columnar response carrying explicit scoped `DataQuality` completeness metadata and distinct encoding for out-of-band `GroupValue::Folded` group keys (e.g. `{"folded": true}`, never colliding with literal `"__other__"`, alongside the deterministic stateless MoQ track path `<scope>/.metrics/q/<canonical-b64url>` if the caller wants to upgrade to a live subscription — zero server-side registration state).
  - `GET /health` and self-metrics (the server emits its own operational metrics into its own local ring under `.self/` using `PrincipalRole::System`).
  - Do **not** invent a separate public binary HTTP ingest endpoint here; external HTTP ingest mounts via `/quest/m3/ingest-adapters.md` (PRW2 / OTLP / text import) and native push mounts via `/quest/m3/kixel-push-ingest.md`, while the soak harness drives `Engine` directly.
- **Verification:**
  - Prove `#![never_panics]` and confinement on the native Rattle loop (modulo documented foreign axioms).
  - Integration-test HTTP auth enforcement (unauthenticated 401, cross-tenant scope 403, read-only ingest and write-only query 403, revoked cert rejection) and dual-push HA failover (killing node A while node B serves identical totals with stateless track paths).
  - Soak-test the compiled binary on x86-64 Linux under sustained 100k samples/sec direct-`Engine` ingest + concurrent live queries + background compaction + `SIGKILL` crash/recovery, recording memory RSS, bytes/sample, and p99 tick latency (live MoQ transport soak runs when `/quest/m3/kixel-push-ingest.md` and `/quest/m3/moq-query-tracks.md` mount onto this binary).

## Required

- [Unified 3-tier range query reader and live handoff (metrics_store)](/quest/m2/three-tier-range-reader.md) - 3-tier storage and stitched query backend

## Related

- [kixel-net PUBLISH ingest listener and emitter in native Rattle](/quest/m3/kixel-push-ingest.md) - plugs native `PUBLISH` ingest onto this server once upstream `moq-dev/moq#14679` lands
- [Mount Service::Moq query tracks on moq-metrics and relay fan-out soak](/quest/m3/moq-query-tracks.md) - plugs timed MoQ query tracks onto this server
- [Mount PRW 2.0, text import, and OTLP/HTTP ingest routes on moq-metrics](/quest/m3/ingest-adapters.md) - mounts optional PRW2 / OTLP / text import HTTP routes on this binary
- [Mount PromQL HTTP endpoints, alert loop, webhook delivery, and alert-test CLI](/quest/m4/promql-compat-and-alerts.md) - adds PromQL routes and alert evaluation to this binary

## Hosts

- linux - native Rattle binary and Landlock confinement require Linux
- x86_64 - Rattle's native executable backend targets x86-64 Linux
