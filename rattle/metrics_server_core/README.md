# Server core

`metrics_server_core` is all that the [native server](../metrics_server/README.md) decides: its settings, who may do what, whether the clock is right, what a request means, and what the answer is. It does no I/O. Its `Engine` puts a [durable store](../metrics_store/README.md) behind these decisions.

## Requests

HTTP/1.1. The native query API uses JSON both ways. Its errors are `{"error": "<code>"}`.

| Route | Needs | |
| --- | --- | --- |
| `POST /v1/query` | `subscribe` | A question about a range |
| `POST /v1/ingest` | `push` | Native `metrics_wire` v4 frames, optionally bounded `zstd` |
| `GET` or `POST` on [Prometheus read endpoints](../metrics_server/README.md#prometheus-reads) | `subscribe` | URL or form parameters, Prometheus JSON responses |
| `GET /health` | role `system` | The state of the server and its counts |
| `POST /api/v1/write` | `push` | [Prometheus Remote Write 2.0](../metrics_server/README.md#prometheus-remote-write-20), Snappy or native zstd |
| `POST /api/v1/import/prometheus`, `/v1/metrics` | `push` | Nothing is here yet, so the answer is 501 |

Whatever two readers of HTTP could take for different requests is refused: bodies in chunks, two lengths, two hosts, two credentials, or names with odd characters. A request has at most 16 KiB before its body, with the empty line, 128 KiB for query bodies, 1 MiB for a native ingest frame and 8 MiB for Remote Write.

### A question

```json
{"query": "metrics('acme/**', 'frames') | rate(10s) | sum by (region)", "start_ms": 1767225600000, "end_ms": 1767225660000}
```

`query` is in the language of [metrics_query](../metrics_query/README.md). The range has its start but not its end, which is now if it is left out. There is a value at each multiple of the step in the range, at most 10,080 of them.

```json
{
  "track": "acme/.metrics/q/…",
  "start_ms": 1767225600000,
  "end_ms": 1767225660000,
  "every_ms": 10000,
  "resolution_ms": 1,
  "quality": {"exact": false, "flags": ["overflow_folded"], "scopes": [{"scope": "acme/eu", "flags": ["overflow_folded"]}]},
  "metric": "frames",
  "series": [
    {"scope": "acme", "labels": {"region": "eu"}, "kind": "counter", "points": [[1767225600000, 12.5], [1767225610000, null]]},
    {"scope": "acme", "labels": {"region": {"folded": true}}, "kind": "counter", "points": [[1767225600000, 3]]}
  ]
}
```

- `track` is the name of the plan as a [MoQ track](../metrics_serve/README.md). It is the same for everyone who asks the same, and has no range in it. The values follow the same rules as the live track. Numeric sums, averages, counts, minima, maxima, `count_distinct`, `topk` and event counts can slide directly over ordered columns. Plans that need histogram buckets, group folding, delta extrema, overflow classes, tag-collision fallback or wide `topk` tables use the live evaluator and track changes in visible groups.
- `resolution_ms` is the width of the coarsest blocks that were read, and 1 for raw ones and the window. Once the raw blocks are gone, only steps of whole minutes or hours have an answer, and a `rate` or `increase` also needs such a window. All else is refused as `resolution_unavailable`.
- Steps that a rollup could answer have what came before the step, but not what is at that very millisecond. It is in the next step, since a bucket ends right before the next one begins. So an answer is the same before and after its samples are rolled up. All other steps, and the live track, have that millisecond too.
- `quality` says what may be missing or folded, at the scope where it is. Trouble at scopes that the plan doesn't have isn't in it.
- A label that was folded for lack of room is `{"folded": true}`, so no text that a peer sends can look like it. A label that a series doesn't have is `null`.
- Values are the shortest decimals that give the same float again. A step without a value is `null`.
- A plan of events has `events` in place of `series`. Their 64-bit and 128-bit numbers are texts, since many readers of JSON would round them.

## Who may do what

`auth.json` has the SHA-256 of each bearer token or client certificate, so it gives nobody a token:

```json
{
  "credentials": [
    {"name": "acme's dashboard", "token_sha256": "9f86d0…", "scope": "acme", "role": "tenant", "subscribe": true},
    {"name": "relay in eu", "certificate_sha256": "60303a…", "role": "relay", "push": true},
    {"name": "operator", "token_sha256": "fcde2b…", "role": "system"}
  ],
  "revoked": ["2c26b4…"]
}
```

`scope` is the prefix that the credential is for. Only a `system` credential may leave it out for all scopes including `.self`; a `relay` without `scope` covers all non-`.self` scopes. A `tenant` or `relay` scope of `.self` or any descendant invalidates the entire file. Remove such entries before upgrading. Startup rejects an invalid file and a live reload keeps the previous policy. `subscribe` and `push` are false if they aren't there. A digest in `revoked` gets 403 whatever else the file says. The file counts as a whole or not at all. An unknown name in it is an error, and so are `credentials` or `revoked` that aren't lists.

Tokens are opaque. The server doesn't read the claims of a JWT ([issue 109](https://github.com/moq-dev/metrics/issues/109)).

## Admission

[Admission](src/admission.rt) tracks each job from enqueue through delivery. A running job reserves a maximum answer. A draining job holds its actual capacity. Uploads reserve their length directly at header time. Complete, release and dispatch require no new allocation. Each turn starts after the previous winner, even if that tenant went idle. Each transition updates the pool and tenant counters together. Within a tenant, waiting tickets form a suffix in ticket order. Dispatch finds its start by binary search. The native pool looks up the job in a seeded skip list by ticket. See the [server limits](../metrics_server/README.md#threads).

## The clock

The window drops what is too old, so a wrong time could cost everything in it. The server compares `CLOCK_REALTIME`, which can be set, with `CLOCK_BOOTTIME`, which can't and also runs while the host sleeps:

| | Verdict | What happens |
| --- | --- | --- |
| Both went on by the same short time | `Steady` | The window moves on |
| Both went on by the same long time | `Confirmed` | All that was taken is flushed first, and then the window moves on |
| Only the time of day changed | `Unconfirmed` | Freeze retention, pause service and flush at the old believed time |

Meanwhile a push is refused with `ClockJump` before anything of it is written, and HTTP answers 503. Each push and query looks at the clock itself, so none gets in between a wake-up and the next look.

The expected wall time is the last believed wall time plus elapsed boot time. Drift is checked in both directions. After the flush, returning within the drift tolerance resumes service immediately. A new offset must be within one configured maximum step of the old offset. It takes three consecutive bounded observations, spanning two distinct forward boot-time intervals. Each interval must be steady and each observation must agree with the first within the drift tolerance. Repeated timestamps, unstable offsets or a larger step break the sequence.

An unconfirmed reading permanently disables `retention_time` for this engine. Neither recovery nor a later confirmed pause re-enables compaction planning or expiration. Verify the clock before restarting to restore retention.

## The server's own metrics

Every 10 seconds the numbers of `/health` go into the same store as `server.*` at the scope `.self`, with the role `system`. Only `system` credentials can write or read them.

## Proofs

<!-- proven -->
| Claim | How we know |
| --- | --- |
| Nothing in `src` panics, runs forever or has undefined behavior, for any settings, credentials, requests and stored data. No failed allocation aborts. | **Proven** by Rattle for the MIR of [src](src). [Allows.antt](specs/Allows.antt) allows nothing but fallible allocations, for named functions. |
| Only a credential with `subscribe` gets to queries, only one with `push` to ingest, and only the role `system` to `/health`. Only `system` read authorities can authorize plans on `.self` or its descendants. | **Proven** for `authorize`, `Principal::read` and `ReadAuthority::authorize_plan`. That each route asks for the right one is **tested**. |
| The admission checks leave one of several readers and one of several maximum answers free per tenant. Each rotation visits the successor first and wraps at the end. | **Proven** for the arithmetic in `ready`, `share`, `lane_budget` and `turn`. Queue transitions and release on each exit are **tested** against a [flat model](../../tests/metrics_server_core/admission.rs) by exhaustive small-state search and seeded traces. |
| A fresh table was checked less than one second ago by boot time. | **Proven** for `fresh`. |
| A plan has only scopes of its sender's grant, and an answer with values only counts series of both. | **Proven** in [metrics_query](../metrics_query/README.md) for the plan, and in [metrics_serve](../metrics_serve/README.md) for each series that its view counts, and required by [column admission](src/columns.rt) for each series entering the direct fold. That the store gives no event of another scope is **tested**. |
| While the clock is in doubt nothing is admitted, and `resume` needs agreement with the old clock or a candidate after at least three readings with retention frozen. | **Proven** for `admit`, `prepare`, `observe`, `is_steady` and `resume`. That all is stored before is **tested**. |
| Retention requires an open gate and an unfrozen clock. | **Proven** for `retention_time`. The latch stays set across `observe` and `resume`. A two-year wall step and a confirmed two-year pause are **tested** against stored blocks. |
| Default Landlock policy always handles both TCP rights. | **Proven** for `landlock`. ABI masks and opt-in are **tested** for versions 0–7. |
| A successful raw Snappy decode returns at most the caller’s byte limit. | **Proven** by the `bounded` contract on [decode](src/snappy.rt). |
| Snappy byte accuracy, peak allocation, truncation and allocation refusal. | **Tested** with a [libsnappy capture and mutations](../../tests/metrics_server_core/snappy.rs). |
| A request never has more bytes than came, and whoever waits for the rest of one has less than 8 MiB plus 16 KiB of it. | **Proven** for `parse`. |
| Answers are those of a plain list of all samples, over blocks and the window, for each rate, aggregate, grouping and `topk`. | **Tested** in Rust with random samples. No theorem says it. |
| A folded group never merges with one that a peer named `__other__`. | **Tested**. |
| If samples were shed, the answer has `cardinality_shed` at the scope that lost them, and isn't exact. | **Tested**. |
| Settings that are missing, repeated, unknown or contradictory are refused. | **Tested** for each kind. |
| A file of credentials is read whole or not at all. | **Tested** by changing each part of one. |
| A query that runs out of memory gives no answer, and holds no blocks. | **Tested** by refusing each allocation in turn. |
| Steps of minutes and hours have the same values from rollups, after the raw samples are gone. | **Tested**, with counters, events and gauges, whose samples are at the first, second and last millisecond of each bucket. |
| The blocks of every tenant are rolled up and expire, also if it only has events, its name has an escaped slash, or its directory is a digest. | **Tested**. |
| Numbers come back from JSON as the same floats. | **Tested** with random bits. |
| Rust and wasm32 decide and answer the same. | **Tested** in [Node.js](../../tests/metrics_server_core.mjs), which repeats whole conversations and hostile input. |
<!-- /proven -->

The simulator accepts Snappy Remote Write. For Prometheus reads it checks authorization and parameters, then returns 501 for a valid request. Only the native server links the PromQL evaluator.

The proof ends at MIR. `mir2rs`, `snek js` and `rustc` are tested, not proven.

## Checks

`just test-crate metrics_server_core metrics_server_core --include-tests` runs the tests above in Rust and as wasm32. They run the whole server in memory with `sim::Server`, which has the store of `metrics_store`'s own tests.
