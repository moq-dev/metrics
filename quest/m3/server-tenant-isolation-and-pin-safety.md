# [S] Add per-tenant query and ingest admission fairness, unified .self role checks, and monotonic block pins

## Goal

Close the multi-tenant isolation, `.self` role-enforcement, and internal concurrency bugs uncovered while auditing `#126` and `#143` in `rattle/metrics_server_core` and `rattle/metrics_server`:
- Prevent a single authenticated tenant with slow connections or cold reads from saturating the global response budget or reader slots and 503-starving unrelated tenants (`rattle/metrics_server/src/jobs.rt`, `rattle/metrics_server_core/`).
- Isolate ingest body reservations, queued jobs, durable request digests and emitter slots by tenant. A tenant at its limit must receive a refusal while another tenant can still commit. Retrying a committed write must never count it twice.
- Enforce one proven `(Grant, PrincipalRole)` `.self` read-authorization policy across `AuthTable::parse`, native `POST /v1/query`, and Prometheus `/api/v1/*` (`rattle/metrics_server_core/src/auth.rt`, `rattle/metrics_server/src/{store,promql}.rt`).
- Decouple block `Pin` identity from TLS `session: u64` via monotonic `pin_id: u64` in `Held::open`, and fix worker-loop transient OOM termination (`serve.rt:312,322`) and stale `detached_readers` reporting (`upkeep.rt:89`).

Non-goals: multi-core off-lock flush/WAL decoupling, `READERS` core scaling, or atomic `totals.queries` (all owned by [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md)), or PromQL query semantics/Grafana parameters.

## Plan

Decided 2027-01-02 (`Orchestrator:`, `/quest-plan` advice from `claude-opus-5-6` on server admission fairness & `.self` role unification):
- ✅ **Put per-tenant query admission fairness in a pure sans-IO state machine in `metrics_server_core`:** Rather than hardcoding `READERS = 2` heuristics inside `metrics_server/src/jobs.rt`, model tenant-keyed round-robin queuing and unconditional per-tenant ceilings (`per_tenant_readers = (readers - 1).max(1)` when `readers > 1` and `per_tenant_budget = (budget - MAX_ANSWER).max(MAX_ANSWER)` when `budget > MAX_ANSWER`) as a proven sans-IO state machine in `metrics_server_core` parameterized by configured reader count and budget. Reserving the last reader slot and last `MAX_ANSWER` reservation unconditionally prevents tenant A from grabbing every slot before tenant B arrives (leaving a single-tenant `READERS = 2` server with 1 active reader until `m3/perf-server-pipeline-and-sharding.md` scales `--readers` with cores) and composes cleanly with core-scaled streaming readers (rejected: global FIFO `BUDGET`/`READERS` allowing 4 slow connections from one tenant to 503-starve all other tenants for 70 s; conditional caps that only trigger after a second tenant arrives and is already blocked behind slow reads).
- ✅ **Unify `.self` read authorization into one proven `PrincipalRole::allows_read(scope)` authority consumed by both `/v1/query` and `/api/v1/*`:** `AuthTable::parse` currently permits `role: "tenant", scope: ".self"`, and `Store::answer` (`/v1/query`) passes `grant` without `role`, letting a misconfigured tenant read `.self` despite `rattle/metrics_server/README.md`. Rejecting `.self` for non-`System` roles at `AuthTable::parse` (matching `metrics_otlp::Principal::new`) and requiring both `/v1/query` and `/api/v1/*` to take a single role-checked read authority makes route drift unrepresentable (rejected: duplicating ad-hoc `role == PrincipalRole::Tenant` checks per route).
  - **Maintainer confirmation note (trust boundary):** Blocking `PrincipalRole::Tenant` from `.self` at parse and on `/v1/query` is an existing-contract bug fix. Restricting `PrincipalRole::Relay` from reading `.self` (excluding `.self` from unscoped `Grant::Root` relay reads and returning `403` when a relay selector explicitly names `.self`, matching `/health`, `.self` writes, and `m3/server-moq-auth.md`) tightens a trust boundary and should be confirmed by the maintainer before landing the PR; release notes must also call out that rejecting previously accepted `.self` entries in `auth.json` would keep the prior policy on live reload if an operator still has such an entry.

- **1. Pure per-tenant admission & response-budget fairness (`rattle/metrics_server_core/`, `rattle/metrics_server/src/{jobs,serve}.rt`):**
  - Implement a proven sans-IO `Admission` / fair-queue state machine in `metrics_server_core` keyed by tenant/principal identity:
    - Round-robin dispatch across waiting tenants so one tenant's backlog cannot head-of-line block other tenants.
    - Enforce unconditional per-tenant ceilings (`per_tenant_readers = (readers - 1).max(1)` when `readers > 1` and `per_tenant_budget = (budget - MAX_ANSWER).max(MAX_ANSWER)` when `budget > MAX_ANSWER`) so one tenant can never occupy the last reader slot or last `MAX_ANSWER` reservation even before a second tenant arrives: hitting the per-tenant **reader cap** keeps extra jobs queued for round-robin dispatch (never returning `503` to a lone tenant's multi-panel dashboard), while exceeding the per-tenant **outstanding-request queue or retained-byte budget** returns `503 query_busy` only to the saturating tenant so other tenants' queries continue to succeed immediately.
  - Wire `jobs::Pool` in `rattle/metrics_server/src/jobs.rt` to this pure admission controller cleanly without assuming `READERS = 2`.

- **1a. Per-tenant ingest admission and retry capacity (`rattle/metrics_server/src/{jobs,serve}.rt`, `rattle/metrics_store/src/dedup.rt`)**
  - Reserve a share of each resource for every admitted tenant. Charge by authenticated tenant across credentials and emitter IDs. Keep the store as the sole authority for durable retries. A new write over tenant A's share must fail without consuming its request digest or batch ID. Tenant B must still commit while A is saturated.
  - **Body reservation.** Hold A's share with partial uploads. Assert that A's next request is refused at the head and B can upload and commit a maximum-size frame while A's sockets remain open. Verify release on disconnect and completion.
  - **Queue.** Fill A's share behind a running ingest. Refuse A's next enqueue, admit B and dispatch it on the next fair turn without draining A's backlog or waiting for a peer timeout.
  - **Request table.** Fill A's share with distinct, unexpired digests. Refuse A's next new request and commit B's before any digest expires. Repeat after checkpoint recovery. Reclaim only expired entries.
  - **Emitter slots.** Fill A's share with distinct emitters. Refuse A's next emitter and commit B's first write from a new emitter without evicting a still-protected A watermark.
  - Give each resource a separate test. In each test retry an already committed A request, then retry the refused A write after capacity returns. Read back the data to verify exactly one copy of each A write and B's write. Exercise the controller with allocation refusal and wasm32 parity and verify the HTTP responses over TLS.
  - **Sizing proposal.** Start with 10 tenants at 10 pushes per second each, matching one frame per tenant per 100 ms tick in the [soak workload](/tests/metrics_server/soak.mjs). The 900-second horizon requires 9,000 digests per tenant and 90,000 in total before bursts. Today's 65,536 shared slots fall short. With the current [two indexes](/rattle/metrics_store/src/dedup.rt), each occupied digest uses two 112-byte arena slots in the generated 64-bit layout (80-byte node, option tag, free link and alignment). That is 20,160,000 bytes of occupied slots and 2,160,000 checkpoint payload bytes (16-byte digest and 8-byte expiry per entry). Measure peak allocation including spare capacity, tenant metadata, checkpoint framing and scratch space, and cost any burst allowance before choosing defaults.

- **2. Unified `.self` & `PrincipalRole` read authority (`rattle/metrics_core`, `rattle/metrics_server_core/src/auth.rt`, `rattle/metrics_server/src/{store,promql}.rt`):**
  - Add proven `PrincipalRole::allows_read(scope)` alongside `allows_write`, and have `Principal` construct one typed read authority required by both `Store::answer` (`/v1/query`) and `promql::Reader` (`/api/v1/*`).
  - Reject `.self` scopes for non-`System` roles during `AuthTable::parse` (`auth.rt:166-175`), and for `Grant::Root` non-`System` credentials exclude the `.self` partition from unscoped reads while returning `403` if a selector explicitly targets `.self` (confirming the `Relay` trust-boundary half with the maintainer).
- **3. Monotonic block `pin_id` & worker/upkeep fixes (`rattle/metrics_server/src/{store,promql,serve,upkeep}.rt`):**
  - Allocate a monotonic `pin_id: u64` inside `Held::open` (returning an explicit unpin handle rather than keying `held.pins` by TLS `session: u64` at `store.rt:84,269,785`), so future concurrent non-TLS `promql::Reader` callers (such as `m4/server-alerting-and-cli.md`'s alert loop) can never collide and unpin each other's active blocks mid-read.
  - Fix `serve.rt:312,322`: handle transient `again.try_push` allocation failure gracefully (draining/closing the single connection or deferring to the next epoll turn) instead of returning `Err(NO_MEMORY)` and terminating the entire worker thread (`exit(1)`).
  - Fix `upkeep.rt:89`: read `held.pins.len()` directly while holding `held` instead of calling `shared.store.health().0.detached_readers` (removing the redundant lock acquisition and stale value).
- **4. Verification:**
  - Add unit tests for the pure `metrics_server_core` fair-admission state machine (including OOM refusal and wasm32 parity) and end-to-end TLS integration tests: a lone tenant sending several concurrent small queries succeeds without `503` (queuing cleanly at its reader cap); tenant A saturating slow 32–64 MiB range responses gets `503 query_busy` while tenant B's queries succeed concurrently; `auth.json` rejects `role: "tenant", scope: ".self"` and `/v1/query` + `/api/v1/*` enforce identical `.self` confinement; concurrent readers sharing no TLS session ID hold independent `pin_id`s across compaction expiry.
  - Regenerate and publish MIR across affected crates; pass `nix develop --command just ci` on x86-64 Linux.

## Related

- [Accept verified moq-auth JWTs on moq-metrics](/quest/m3/server-moq-auth.md) - modifies `metrics_server/src/{serve,jobs}.rt` and auth reload
- [Decouple moq-metrics flush/WAL/readers and scale across tenant-routed core shards](/quest/m3/perf-server-pipeline-and-sharding.md) - scales `jobs::Pool` readers and moves `totals.queries` to atomics
- [Mount live alert loop, HA webhook/SMTP delivery, and alert-test CLI on moq-metrics](/quest/m4/server-alerting-and-cli.md) - introduces concurrent non-TLS `promql::Reader` callers relying on monotonic `pin_id`

## Hosts

- linux - Rattle proving, Landlock confinement, and native TLS tests require Linux
- x86_64 - native `moq-metrics` executable backend targets x86-64 Linux
