# Native server

`moq-metrics` is a collector for x86-64 Linux in one static program. It keeps metrics and events in the [live window](../metrics_ring/README.md) and in [blocks on disk](../metrics_store/README.md), and answers questions over HTTPS. Rattle compiles all of it except TLS, zstd and the Landlock version probe.

This crate has the threads, system calls and foreign code. What the server decides is in [metrics_server_core](../metrics_server_core/README.md), which does no I/O.

## Start

```sh
moq-metrics serve --listen '[::]:8443' --data-dir /var/lib/moq-metrics --cert-dir /etc/moq-metrics --durability frame-log
```

The default requires Landlock ABI 4 or later (Linux 6.7+). The ABI reported by the kernel decides what is available. Each setting may also be in the environment, as `MOQ_METRICS_DATA_DIR` for `data-dir`. An argument wins over it.

| Setting | Default | |
| --- | --- | --- |
| `allow-unconfined-net` | `false` | Allow ABI 1–3 without TCP protection. Landlock itself is always required |
| `listen` | required | `ADDRESS:PORT`. A name is looked up once |
| `data-dir` | required | Where the log and the blocks are. It is made if it is missing |
| `durability` | required | `frame-log`, or `ha-micro-block` with `ha-confirmed true`. [What each may lose](../metrics_store/README.md#two-ways-to-be-safe) |
| `cert-dir` | required | The directory of the next four |
| `certificate`, `key` | `server.pem`, `server.key` | The server's own, as PEM |
| `client-authority` | `clients.pem` | The roots of client certificates |
| `auth` | `auth.json` | [Who may do what](../metrics_server_core/README.md#who-may-do-what). See [credential reload](#credential-reload) |
| `require-client-certificate` | `false` | Whether the handshake fails without one |
| `hot-ms`, `raw-ms`, `minute-ms`, `hour-ms` | 15 min, 7 d, 30 d, 400 d | How long the window, raw blocks and both rollups are kept. Each has to be longer than the one before |
| `flush-ms` | 30 s | The longest that samples are only in the log. Less than `hot-ms` |
| `ring-bytes`, `max-series`, `max-series-per-scope`, `max-children-per-prefix`, `max-points-per-series`, `max-events-per-scope`, `max-emitters` | 256 MiB, 65536, 16384, 1024, 4096, 4096, 1024 | The [limits](../metrics_ring/README.md) of the window. Each push namespace gets `max-emitters` sender slots. |
| `max-push-tenants` | 64 | Distinct active [push namespaces](#threads). Set a positive integer. The ring reserves `(2 × max-push-tenants + 1) × max-emitters` slots for an active policy, a retiring policy and internal writes. Check that this fits `ring-bytes` before upgrading. |
| `cache-bytes` | 256 MiB | What is kept of blocks in memory |
| `compact-every-ms` | 60 s | How often blocks are merged and rolled up |
| `workers` | 2 | Threads for peers, at most 64 |
| `max-clock-step-ms`, `max-clock-drift-ms` | 60 s, 10 s | What is a [jump of the clock](../metrics_server_core/README.md#the-clock) |

A setting that is unknown, repeated, or contradicts another ends the start with status 2 before anything is served. `tier3-endpoint` and `tier3-bucket` are refused as well: this server can't reach object storage yet ([issue 108](https://github.com/moq-dev/metrics/issues/108)), and its blocks stay in `data-dir`.

`SIGTERM` and `SIGINT` close peer connections (including outstanding queries), store everything in blocks, and end with status 0.

## Prometheus Remote Write 2.0

Send `POST /api/v1/write` over HTTPS with a credential that has `push`. For Prometheus 3.x, start with `--enable-feature=st-storage,metadata-wal-records` to send counter starts and types. Add this to `prometheus.yml` and put the bearer token in the named file.

```yaml
remote_write:
  - url: https://metrics.example.org/api/v1/write
    protobuf_message: io.prometheus.write.v2.Request
    authorization:
      credentials_file: /etc/prometheus/metrics-token
    queue_config:
      retry_on_http_429: true
```

A prefix credential supplies the default scope. Use the `moq_scope` label for a descendant or to specify a scope with unrestricted credentials. The server checks every series against the grant and role, including samples the [parser](../metrics_prom/README.md) drops. An unauthorized scope or reserved name refuses the request with 403. An untyped float becomes a gauge. A counter without a start establishes a baseline and contributes only subsequent increases.

Send `X-Prometheus-Remote-Write-Version: 2.0.0`, `Content-Type: application/x-protobuf;proto=io.prometheus.write.v2.Request` and `Content-Encoding: snappy` (raw block) or `zstd`. Use `Content-Length`. Remote Write 1.0, other versions and unsupported media or encodings receive 415. The compressed and decoded bodies each have an 8 MiB ceiling. The parser gets eight native batches of up to 1,024 samples each and a combined 16 MiB expanded text budget. The standard 2,000-sample send size fits the [container metrics example](../../tests/metrics_server/remote-write.mjs). A body, parser budget or envelope that cannot fit receives 413. Prometheus discards 413 responses. Reduce `queue_config.max_samples_per_send` for unusually large labels or histograms before sending them.

All batches share one [namespace reservation and retry identity](#threads). A retry with the same credential, optional `X-Moq-Emitter-Id` and decoded protobuf within the retry window counts once, even across a compression change or a frame-log restart.

- Full success returns 204. The three `X-Prometheus-Remote-Write-*-Written` headers count accepted samples, native histograms and exemplars separately. Ending an already absent series succeeds. A gauge NaN, such as an idle summary quantile, means no value. It counts as an accepted sample and in `X-Moq-No-Value-Samples`, without creating a numeric point.
- An invalid value, unsupported exemplar, permanent series limit or other permanent sample error returns 400. The server commits all valid samples together, reports their written counts and lists the reasons for rejected inputs in JSON `drops`. Prometheus discards the failed inputs. Leave `send_exemplars` disabled. A malformed request or a scope violation rejects the entire send.
- Byte pressure takes precedence over permanent errors. The server rolls back the whole envelope, including historical samples and quality marks, and returns 429 with zero written. When the store has resolved individual samples, `drops.rolled_back` counts otherwise valid samples. Retry 429 and 5xx responses with backoff, using the same body.
- A retry in the same process returns the original counts while the request ledger holds them. After a restart, the log and checkpoint preserve request identity but lack the original breakdown. A recognized retry then reports zero new writes and returns 204, or 400 with any permanent errors still evident in the protobuf.

When a send stores samples, native query quality and PromQL warnings also report parser losses for the affected scopes. Each flag covers the first through last dropped sample of that kind in the request. Invalid timestamps, times before raw retention and times beyond the ring’s allowed clock skew use collector time. A query includes its lookback window. After raw retention, compaction combines loss intervals that touch the same minute buckets. After minute retention, it does the same by hour. At most 1,024 scopes can report losses per request. A send containing only parser errors returns the drop counts without creating a log record or block.

## Prometheus reads

Use the server's HTTPS origin as the Prometheus data source in Grafana. Give it a bearer token or client certificate with [`subscribe`](../metrics_server_core/README.md#who-may-do-what). Each route accepts GET with URL parameters or POST with URL-encoded form data. Encode a literal plus as `%2B`.

| Path | Parameters |
| --- | --- |
| `/api/v1/query` | `query` and optional `time` (default now) |
| `/api/v1/query_range` | `query`, `start`, `end`, `step` |
| `/api/v1/series` | One or more `match[]` selectors |
| `/api/v1/metadata` | Metric types with optional `metric`, `limit` and `limit_per_metric`. The store has no help or unit strings, so both are empty. |
| `/api/v1/labels` | Optional `match[]` selectors |
| `/api/v1/label/<name>/values` | Optional `match[]` selectors. Use `__name__` for metric names |

Times are Unix seconds or RFC 3339 timestamps, rounded to the nearest millisecond. The last step counts when it lands on `end`. Steps and query durations accept decimal seconds rounded to milliseconds or descending integer units from `y` (365 days), `w`, `d`, `h`, `m`, `s` and `ms`, such as `1m30s`. Instant and range queries accept `stats` without emitting optional statistics. An explicit `timeout` covers queueing and evaluation up to the 10-second request ceiling. Expiry returns HTTP 503 with error type `timeout`. A blocked system call may finish later. Metadata accepts optional `start` and `end`, defaulting to the raw retention horizon and now. Repeated selectors form a union. Other parameters may appear only once. A positive `limit` asks for a prefix of the result series or strings, with a warning if any were omitted. Zero requests all results within the server limits.

```sh
curl -G -H "Authorization: Bearer $TOKEN" "$ORIGIN/api/v1/query" \
  --data-urlencode 'query=sum by (region) (rate(frames[5m]))'
```

The [PromQL evaluator](../metrics_promql/README.md) reads raw samples in the credential's scope and its descendants, excluding `.self` for non-`system` credentials. Each exact series carries its scope as `moq_scope`, the label used by [Prometheus ingest](../metrics_prom/README.md#scopes). Matching that label never expands the grant; for `relay` credentials, an exact `moq_scope` matcher naming `.self` or a descendant returns HTTP 403 while regex, negative, and unrestricted queries silently omit `.self` (including its metadata, `.self`-scoped loss marks, and expiry gaps; anonymous root loss marks that name no scope remain visible to unrestricted relays). Series with a conflicting stored label and series with folded labels are excluded with an `overflow_excluded` warning. Check `warnings` on successes, including empty results, for quality flags such as `cardinality_shed`.

Instant selectors look back five minutes by default. Set `lookback_delta` up to seven days to change this for either query endpoint. The store keeps counter increases. The evaluator sums them from the beginning of the read, restarting at resets, so a bare counter can differ from the emitter's lifetime total. For delta counters, `increase` counts the first interval when it starts inside the window, including at the left edge. In that case `rate` divides the measured increase by the window in seconds, without extrapolating beyond the observed intervals. Cumulative counters and older data without interval starts need two samples. Native representations with the same projected labels form a single timeline within each family (gauge, counter or histogram). At a timestamp collision the first kind in block order wins and the response warns with `type_mismatch_skipped`. Histogram samples hold interval observations. Use `rate` or `increase` for panels over a window. A range that needs expired raw history fails with HTTP 422 and `resolution_unavailable`, including when the requested lookback crosses that boundary. Metadata requests such as `/api/v1/labels` and `/api/v1/series` without `start` use the raw retention cutoff. After a backward clock correction this default can include a recorded loss and return 422. Supply a narrower intact range with `start` and `end` to list its metadata.

The two readers and their [byte limits](#threads) also cover Prometheus. A request has at most 128 KiB of target and body combined, 16 KiB per expression, 32 metadata selectors, 10,080 steps, 16,384 input series and 4,194,304 raw points. The store charges a minimum of 64 bytes per item against its 256 MiB gather budget, plus names, labels and histogram runs. Conversion can hold that snapshot alongside up to 256 MiB of evaluator input, with a separate 64 MiB allowance for ordering one identity. Live intermediate vectors, window caches and the output matrix have separate 64 MiB budgets per reader. Aggregates pay for the rows they emit. Metadata counts distinct series without collecting their samples. It reads chunk headers and checks pages for gaps when neither endpoint is in the requested range. Each query has a shared [matcher and evaluation work limit](../metrics_promql/README.md#bounds). A response has at most 1,024 distinct series or strings and 64 MiB of JSON. Exceeding a server evaluation limit refuses the whole request with HTTP 422, even when the caller supplies a smaller result limit. Errors include `status`, `errorType` and `error`.

On Linux, after the native suite builds the server, run `nix develop --command quest gate node tests/metrics_server/large-promql.mjs` to replay 2.6 million SDK samples and check two simultaneous HTTPS queries over 240 steps. This sets a 1 GiB ring to retain the full hour plus warmup. It reports the process high-water mark including the store, readers and replies.

## What it does before it serves anyone

1. It opens the two directories and binds its port.
2. It gives up new privileges and all capabilities. It probes Landlock and restricts every supported right through ABI 6. The only grants are for reading and listing below `cert-dir` and maintaining files below `data-dir`.
3. It reads the certificates and credentials, and brings back the store from its last flush and the log.
4. Only then does it listen.

| Landlock ABI | Guarantees after binding |
| --- | --- |
| Unavailable or disabled | Startup fails, even with the opt-in |
| 1–3 (Linux 5.13–6.6) | Requires `--allow-unconfined-net true`. File access and execution are restricted. Cross-directory reparenting is denied even on ABI 1. File truncation is restricted from ABI 3. Landlock cannot restrict TCP bind or connect |
| 4 (Linux 6.7) | Also denies new TCP binds and connects on every port |
| 5 (Linux 6.10) | Also restricts device ioctls |
| 6+ (Linux 6.12+) | Also scopes outgoing signals and abstract Unix socket connections to the Landlock domain |

The server warns about missing protections at startup. It refuses Tier 3 settings on every ABI. The opt-in provides no single-port network confinement.

## The clock

A long pause confirmed by both clocks causes a flush before the server advances time. If the clocks disagree by more than `max-clock-drift-ms` (10 seconds), the server pauses ingest and range queries (`ClockJump` and HTTP 503) and flushes pending samples at the old time. It can resume when the old offset returns or after [three consistent readings](../metrics_server_core/README.md#the-clock) within `max-clock-step-ms` (60 seconds) of the old offset. A larger correction in either direction keeps service paused. For backward corrections the ring, history staging and retention cutoffs keep their previous high-water time until the clock catches up.

**Any unconfirmed jump freezes retention until restart**, even when service resumes. Compaction stops planning and deleting blocks. The `retention_frozen` field in `/health` stays true even after the service status returns to `ok`. Check the host clock independently before restarting, and watch free space while expiration is suspended. A restart trusts the host's current time for retention. A future checkpoint keeps its ingestion watermark without moving the new process's query cutoff.

## Local storage

The [store journal](../metrics_store/src/driver.rt) chooses the segment, orders flush writes and drives recovery. The [server](src/store.rt) performs those requests with the [Linux backend](src/disk.rt). It holds the writer across a request and releases the mutex before I/O or compression.

**Flush any outstanding v1 or v2 frame logs with the old server and back up the stopped data directory before upgrading.** The [store](../metrics_store/README.md#records-and-checkpoints) writes log v5 and checkpoint v4. It reads checkpoints v1–v4, skips covered v1–v5 logs and publishes outstanding v3–v5 records as a single flush before serving requests. It refuses newer versions and outstanding v1 or v2 records without changing files. After the first v5 log or v4 checkpoint write, downgrading requires restoring the pre-upgrade backup and loses later writes.

On a cache miss the [range cursor](../metrics_store/src/fetch.rt) asks for a 64 KiB suffix, a missing footer prefix if needed and the selected page ranges. The server uses `openat` with `O_NOFOLLOW`, `lseek` and `read` on one descriptor for the length and bytes. Short exact reads fail. The [compactor](src/compaction.rt) samples the engine under the writer before listing a tenant. It releases the writer for reads, compression and verification, then rechecks the clock and all reader pins under the writer before unlinking.

Use a filesystem that supports hard links and directory `fsync`. The operator’s `data-dir` path may contain symlinks. The server syncs each parent on that path and refuses symlinks when opening store directories below it. Each log segment open syncs its directory before the first append. Later appends reuse the descriptor until rotation or a failed write or sync. Every append waits for `fdatasync` in frame-log mode.

Flush files and checkpoints replace their previous names with `renameat`. Immutable blocks use `linkat` in the same directory after syncing an exclusively created staging file. If another publisher wins, only identical bytes count as success. The server syncs existing and new parent entries, including the directory after removing a staging name, expired block or retired segment. Recovery and queries accept raw and zstd pages. The writer continues to use zstd.

Each partition, including `%root`, keeps `blocks/<tenant>/expired` even after its last block goes. The server preallocates 8192 bytes before publishing the first block. On upgrade it creates missing files before serving and reports the total space needed on failure. Some older gaps can be inferred from incomplete rollups. See the [upgrade limitations](../metrics_store/README.md#which-tier-answers). Each 4096-byte slot contains an `EXP1` header, a little-endian generation, three counted lists of millisecond spans, zero padding and CRC-32C. The newest valid slot wins. If both fail, restore the file from backup or remove it to give up its history. A downgrade that deletes blocks without recording them also loses that protection.

Retention overwrites the older slot and waits for `fsync` before unlinking. A crash in between can leave a recorded interval whose blocks are still present. A failed write or sync stops deletion. Expiry on a full volume assumes that overwriting allocated blocks requires no free space. Copy-on-write filesystems such as Btrfs and ZFS may require fresh blocks. Free space manually if the volume cannot commit the record.

[Directory operations](src/sys.rt) use descriptor-relative Linux calls under [the syscall allowlists](specs/Allows.antt) and Landlock. A `std::fs::logged` stream needs a standard-library file. It cannot adopt this descriptor and preserve the open flags, directory barriers and lock. The pinned standard library lacks [confined directory and hard-link operations](https://github.com/kixel-ai/rattle/issues/245). [Hosted syscall parity](https://github.com/kixel-ai/snek/issues/938) is tracked separately.

## Credential reload

**Before upgrading**, remove any `tenant` or `relay` credential whose scope is `.self` or one of its descendants, and switch any client reading `.self` metrics to a `system` credential. Check the number of distinct push namespaces against the [ingest limits](#threads). Any violation invalidates the whole file. Startup refuses it and a live reload keeps the previous policy, including any credentials you meant to revoke. Unrestricted `relay` reads omit `.self` (including its metadata, `.self`-scoped loss marks and retention gaps; anonymous root loss marks that name no scope remain visible to unrestricted relays), and explicit `.self` selectors return HTTP 403 on both native and Prometheus query routes.

Replace `auth.json` atomically with a regular file. The server opens the file in nonblocking mode and checks the open descriptor, so a FIFO is rejected without waiting for a writer. A dedicated thread waits 500 ms between checks, independently of the store writer. On a valid change, standard error reports `read auth.json again in … us, checks … ms apart`. The first number includes reading, parsing, publishing and waking workers. The second measures the time between the starts of consecutive checks. Even a whitespace edit invalidates **all** outstanding authorizations, including those of unaffected peers.

Before a response starts, invalidation returns HTTP 503 (`credentials_changed`) and closes the connection. Once delivery starts, the worker cuts it short. Discard an incomplete response and retry with current credentials. The kernel can still deliver bytes it already accepted. A blocked reader can finish later, but its result is discarded. Idle connections authenticate again on each request.

Workers check the table at admission and before every authorized socket write. The check expires after one second on `CLOCK_BOOTTIME`, counting from before opening the file and including suspend. If a read stalls, fails or runs out of memory, or the thread gets too little CPU, **even an operator's `/health` returns HTTP 503 with `{"error":"credentials_stale"}`** once the table expires. This replaces the usual health report. Prometheus endpoints use the same code in their error envelope.

- On a read error the server logs `can't use auth.json` with the error number and a warning that credentials expire. It logs again when the error changes. Restore read access. The next successful check restores service automatically and logs `can use auth.json again`. A blocked or unscheduled thread cannot log the stall itself. Check file I/O and CPU scheduling if the 503 appears without a warning. Linux can still block regular file I/O, which can delay shutdown until the filesystem responds.
- A readable but malformed edit logs `malformed, keeping the last valid policy` and keeps that policy in force. A revocation in that edit has no effect. Correct the file and check for the reload message.

## Threads

- Each socket worker owns its listener, `epoll` and TLS sessions. It answers health checks from a snapshot of the last completed store operation. A slow disk read leaves the worker free to serve peers. Check that `now_ms` advances to monitor writer progress. A stuck writer can leave the last status at `ok`.
- Two readers handle native range queries, PromQL and metadata. A reader takes a cut of the ring and lists blocks with the writer, then returns the writer before reading pages and evaluating the query. Each detached listing has its own monotonic pin, independent of the TLS session. Expiration protects all pinned hashes alongside live stream leases. Other tenants can still reclaim blocks.
- A separate ingest worker serializes pushes in round-robin order across authenticated namespaces. It shares the store writer with upkeep.
- Upkeep checks the clock ten times a second and flushes when due. A single writer serializes log changes, flushes and block retirement. Threads wait for it outside the mutex.
- Compaction reads and writes blocks separately. It checks for shutdown between pages. With a trusted clock, it can still expire old blocks when writing a new one fails.

Queries and uploads share a tenant identity across tokens, client certificates, emitter IDs and narrower grants. It is the first segment of the authenticated prefix, respecting escaped slashes. All unrestricted grants use a single separate identity.

The query pool visits tenants in round-robin order and runs each tenant's oldest eligible job. One tenant can use one of the two readers, 192 MiB of the answer budget and 511 of the 512 tickets. The last reader and one maximum answer remain available to a neighbour even before it arrives. Additional panels queue while a reader is busy.

The shared JSON budget is 256 MiB, equal to the default block cache. A reader reserves 64 MiB before evaluation, then charges only the allocated body capacity until it drains or is discarded. At most 512 jobs can await processing and delivery, bounding request body copies to another 64 MiB at 128 KiB per request. A full queue or insufficient room in the tenant's own retained-answer allowance for one evaluation gives HTTP 503 (`query_busy`). A job can wait for global answer space without holding any itself. Each connection also has bounded request and TLS buffers. OpenSSL's BIO pair holds one [maximum TLS 1.3 record](https://www.rfc-editor.org/rfc/rfc8446#section-5.2) per direction (16,645 bytes each). The worker drains ciphertext in 16 KiB chunks before sealing more. The JSON budget excludes query working memory, TLS, request buffers and small HTTP headers, errors and health responses.

Native ingest at `POST /v1/ingest` requires `push` permission. Send one metrics_wire v4 frame as `application/x-moq-metrics-v4` or `application/octet-stream`, with identity or `zstd` content encoding. The frame must fit in 1 MiB both before and after decompression. Include a stable `X-Moq-Emitter-Id` for Delta series. Use a distinct ID for each sender sharing a credential.

The credential file admits up to `max-push-tenants` distinct push namespaces. Revoked credentials consume no share and unrestricted writers count together. Changing the setting requires a restart. At startup and on reload, an over-limit policy reports the actual count and the configured limit. A rejected reload keeps the entire previous policy, including credentials the edit would have revoked.

Each namespace gets the following allowances.

- Up to 16 MiB across 528 incoming bodies and 512 queued, running or draining pushes. A partial upload reserves its declared length. Disconnect or completion returns the space. An exhausted allowance returns HTTP 503 (`ingest_busy`).
- Up to 65,536 distinct requests in 900 seconds, about 72.8 pushes per second sustained. At ten pushes per second this leaves 56,536 burst slots. Retry state grows on demand.
- Up to `max-emitters` active senders (1,024 by default). The store protects each watermark for the hot window plus the allowed future skew. Internal writes have a separate allowance.

The [allocator benchmarks](../../tests/metrics_store/bench.rs) on 64-bit Linux measured these costs per namespace. Retry costs average ten namespaces with one active sender each. Each allocated digest slot includes room for the original written counts and storage drop reasons, even for native requests. Peak includes spare capacity, checkpoint construction and flush scratch above the idle engine. Series, connections and uploads have separate budgets.

| Load | Live bytes | Peak bytes |
| --- | ---: | ---: |
| Idle, 2 × 1,024 preallocated sender slots | 335,872 | 335,872 |
| Steady, 9,000 digests at ten requests/s | 3,691,052 | 4,555,452 |
| Burst, 65,536 digests | 14,793,260 | 21,085,116 |

At 64 namespaces the sender shares cost 20.5 MiB, about 8% of the 256 MiB ring. The whole idle ring charges 78,382,496 bytes, up from 60,231,328 at ten namespaces. At 128 it charges 100,779,424 bytes, including more root prefixes and their overflow series. The default is the largest power of two that keeps the sender shares below a tenth of the ring. The root prefix allowance grows for larger policies within the configured child and series limits. At the default, declared upload lengths can total 1 GiB across all connections. The server allocates bodies and jobs as they arrive. The shared connection limit still applies.

A full request or sender table returns HTTP 429 on new writes needing a slot. Two retry tables per configured namespace allow one full policy replacement with all outgoing senders still protected. Further rotations can fill the remaining tables. Lowering the setting preserves all checkpoint and log tables for duplicate checks. New writes wait for enough old digests and sender protections to expire, then reclaim only the oldest eligible tables needed to fit. A retry of a committed native request returns HTTP 200 with `duplicate: true` and zero counts. A 413 `envelope_too_large` means the write cannot fit even after a flush. Split it into smaller batches before resending.

A peer has 10 seconds to send its request or make progress receiving an answer and may be idle for 60 seconds. Time spent queued or executing a query does not count against the peer. Once delivered to the worker, a range answer must also drain within 10 seconds plus a share of the 60-second idle interval proportional to its size (70 seconds for 64 MiB). There are at most 4096 connections, and all the memory of one is bounded. If the limit of open files (`ulimit -n`, or `LimitNOFILE` of systemd) is too low for that, there are fewer, and the start says how many: 32 descriptors and 8 for each worker are kept for files. 4,144 are enough for all with 2 workers. If none is left for a peer, the server doesn't start.

## Foreign code

[seam.c](native_ffi/seam.c) joins OpenSSL and zstd to the program and asks Linux for its Landlock ABI. The pinned Rattle wrapper accepts only flags zero. Rattle reads and writes the sockets and files. [metrics_server.verdict.axioms](metrics_server.verdict.axioms) has what the proof takes on trust from each of its functions, and why it holds. Each must stay within the memory it receives and leave the process running. Alongside memory and locks, OpenSSL needs random bytes, the time and its process number. The probe makes only the version syscall.

| Axioms | What they do |
| --- | --- |
| `landlock_version` | Queries the kernel with `LANDLOCK_CREATE_RULESET_VERSION`, returning zero on error |
| `configure` | Takes the certificate, key and roots |
| `open`, `close` | Start and end a session |
| `feed`, `drain` | Take what the peer sent, and give what goes to it |
| `read`, `write`, `finish` | Open and seal data |
| `peer` | Gives the SHA-256 of a client certificate that was verified |
| `bound`, `compress`, `decompress` | zstd |

TLS is version 1.3 only. A new certificate needs a restart.

## Proofs

<!-- proven -->
| Claim | How we know |
| --- | --- |
| Nothing in `src` panics or has undefined behavior, whatever peers send and disks return. | **Proven** by Rattle for the MIR of [src](src), if the 13 axioms above hold. The loops of the threads don't end by themselves, so they are `#[partial]`. |
| What serves peers, keeps the store and compacts it makes only the system calls that are listed for its module. None of them can run a program, connect, bind a port, or send a signal. | **Proven** for all modules but the start in [main.rt](src/main.rt), beside calls for memory and locks. The lists are in [Allows.antt](specs/Allows.antt). It relies on the foreign contracts. |
| No failed allocation aborts. | **Proven** for the functions that [Allows.antt](specs/Allows.antt) gives `fallible_allocations`. A list of system calls doesn't rule it out for the others: they allocate by `try_` calls too, but that is by review. Threads and locks of `std` may abort. |
| Leveled mutex acquisition has no cycle. | **Proven** with the store at level 1 and credentials, queue and cache at level 0. Condition-variable wakeups and writer handoff are checked by review and tests. |
| Nothing starts with settings that contradict each other, or without its certificates, credentials or durability. | **Tested** with the program, for each such setting. |
| A Grafana-style sequence of metadata, instant and range requests observes only the subscriber’s data, including classic and native histogram quantiles. | **Tested** over TLS on the ring and again after restart in [promql.mjs](../../tests/metrics_server/promql.mjs). |
| A stalled block read leaves other tenants and health checks responsive. Slow peers keep their reservations. | **Tested** with a FIFO, a single socket worker and paused TLS readers. |
| A peer without a credential gets 401, and one that asks for another tenant, for what its credential isn't for, or with a revoked token or certificate gets 403. | **Tested** over TLS, with tokens and client certificates. |
| Revocation cuts off queued and running queries within one second and interrupts a response already draining. | **Tested** over TLS with both readers blocked on a FIFO, a missing credentials file, shutdown with a FIFO in its place and paused native and PromQL range responses. Scheduling latency and kernel delivery are outside the proof. |
| With `require-client-certificate`, no request is read from a peer without a certificate of the authority. | **Tested**, also with one of another authority and with TLS 1.2. |
| No path leads out of the two directories. | **Tested** with symbolic links to files that the same user may read. |
| Requests that come in pieces, many at once, never end, or aren't HTTP or TLS harm nobody else. | **Tested** over sockets. |
| `SIGKILL` loses no sample that a query has shown, and none counts twice. | **Tested** with 8 kills in a row while flushes and compaction run, and once more in the soak. A loss of power isn't tested. |
| The log survives close and reopen, a single competing writer creates each immutable key, and cursors and prefix deletion respect tenant boundaries. | **Tested** by [a separate Linux entry point](../../tests/metrics_server/objects.rt) under the production Landlock policy. |
| Segment reopen, staging cleanup, immutable publication and retirement sync the directory that owns each name. Raw MB04 pages work with or without a cached block. | **Tested** on Linux with [traced syscalls, injected faults and HTTPS queries](../../tests/metrics_server/storage.mjs). Power loss and filesystem behavior below the syscall boundary are outside these checks. |
| A start removes only files that the server itself left half written. If the log has a file of somebody else, it removes none from the log. | **Tested** with names that are nearly the same. |
| Peers that say nothing leave descriptors for the store, and old blocks go even if no new one can be written. | **Tested** with `ulimit`, and with a directory that can't be written. |
| A record that was cut off is dropped, and any other damage stops the start and changes no file. | **Tested** with the program. |
| After `SIGTERM` everything is in blocks, and the answers are the same after a restart. | **Tested**. |
| After a pause of the process, all from before is stored before anything new counts. | **Tested** with `SIGSTOP`. A time of day that nothing confirms is only tested in [metrics_server_core](../metrics_server_core/README.md), as setting the clock needs root. |
| Two collectors of the same samples give the same answers under the same track, and one goes on without the other. | **Tested** with `SIGKILL` of the first. |
| An answer over the window, blocks and merged blocks is what the load has sent. | **Tested** by reckoning it again in JavaScript. |
<!-- /proven -->

The proof ends at MIR. It covers neither Rattle's x86-64 backend, nor musl, OpenSSL, zstd, `seam.c` and the linker, nor the kernel. On ARM64 the proofs are checked too, but the program isn't built.

## Soak

`just soak` runs the program for 5 minutes with 10,000 series that have 10 samples a second each. They go through the engine as batches of a peer would, with a synced log. At the same time a client asks three questions a second over HTTPS and checks each answer against the load, one reader follows a live plan, and blocks are flushed and merged every 5 seconds. After three fifths of the time the program is killed and started again. The window is 2 minutes, and the ring may have 4 GiB.

| 300 s on an AMD Ryzen 9 9950X with 32 threads, Linux 7.3, XFS and NVMe. Other work kept the load average near 33 | |
| --- | --- |
| Samples | 30,680,560, at 100,000 a second. No tick was skipped and none was refused |
| A tick, over the last 123 s | p50 31 ms, p99 185 ms, the longest 526 ms |
| Answers over HTTPS | 882, all right and exact. p50 226 ms, p99 1,361 ms, the longest 2,113 ms |
| Flushes and compactions | 60 and 98 |
| From the start after `SIGKILL` until it serves | 1.6 s. None of the last 108 ticks that a query had shown was gone |
| Memory of the process | p50 877 MiB, at most 1,594 MiB |
| The window | 1,330 MiB for 120 s, which is 116 bytes a sample |
| Blocks on disk | 13 MiB, which is 0.44 bytes a sample, with the rollups of a minute |

The samples are regular, so real ones take more room in blocks.

A tick is all 10,000 samples of one moment, from when they are offered until the log is synced. That includes the wait for a flush. The load is in the same process, so memory and processor time include it.

## Checks

On x86-64 Linux, `just test-crate metrics_server metrics_server` proves and builds the program, and runs the tests above against it. The merge queue runs the same on its x86-64 runner.
