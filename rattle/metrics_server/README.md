# Native server

`moq-metrics` is a collector for x86-64 Linux in one static program. It keeps metrics and events in the [live window](../metrics_ring/README.md) and in [blocks on disk](../metrics_store/README.md), and answers questions over HTTPS. Rattle compiles all of it but TLS and zstd.

This crate has the threads, system calls and foreign code. What the server decides is in [metrics_server_core](../metrics_server_core/README.md), which does no I/O.

## Start

```sh
moq-metrics serve --listen '[::]:8443' --data-dir /var/lib/moq-metrics --cert-dir /etc/moq-metrics --durability frame-log
```

It needs Linux 6.12 or newer with Landlock, and doesn't start without. Each setting may also be in the environment, as `MOQ_METRICS_DATA_DIR` for `data-dir`. An argument wins over it.

| Setting | Default | |
| --- | --- | --- |
| `listen` | required | `ADDRESS:PORT`. A name is looked up once |
| `data-dir` | required | Where the log and the blocks are. It is made if it is missing |
| `durability` | required | `frame-log`, or `ha-micro-block` with `ha-confirmed true`. [What each may lose](../metrics_store/README.md#two-ways-to-be-safe) |
| `cert-dir` | required | The directory of the next four |
| `certificate`, `key` | `server.pem`, `server.key` | The server's own, as PEM |
| `client-authority` | `clients.pem` | The roots of client certificates |
| `auth` | `auth.json` | [Who may do what](../metrics_server_core/README.md#who-may-do-what). It is read again every second |
| `require-client-certificate` | `false` | Whether the handshake fails without one |
| `hot-ms`, `raw-ms`, `minute-ms`, `hour-ms` | 15 min, 7 d, 30 d, 400 d | How long the window, raw blocks and both rollups are kept. Each has to be longer than the one before |
| `flush-ms` | 30 s | The longest that samples are only in the log. Less than `hot-ms` |
| `ring-bytes`, `max-series`, `max-series-per-scope`, `max-children-per-prefix`, `max-points-per-series`, `max-events-per-scope`, `max-emitters` | 256 MiB, 65536, 16384, 1024, 4096, 4096, 1024 | The [limits](../metrics_ring/README.md) of the window |
| `cache-bytes` | 256 MiB | What is kept of blocks in memory |
| `compact-every-ms` | 60 s | How often blocks are merged and rolled up |
| `workers` | 2 | Threads for peers, at most 64 |
| `max-clock-step-ms`, `max-clock-drift-ms` | 60 s, 10 s | What is a [jump of the clock](../metrics_server_core/README.md#the-clock) |

A setting that is unknown, repeated, or contradicts another ends the start with status 2 before anything is served. `tier3-endpoint` and `tier3-bucket` are refused as well: this server can't reach object storage yet ([issue 108](https://github.com/moq-dev/metrics/issues/108)), and its blocks stay in `data-dir`.

`SIGTERM` and `SIGINT` stop the peers, store everything in blocks, and end with status 0.

## What it does before it serves anyone

1. It opens the two directories and binds its port.
2. It gives up new privileges, all capabilities, and every right that Landlock knew by Linux 6.12. What is left is to read and write below `data-dir` and to read below `cert-dir`. It can't start a program, connect anywhere, or bind another port.
3. It reads the certificates and credentials, and brings back the store from its last flush and the log.
4. Only then does it listen.

## Threads

- Each worker has its own socket on the port and its own `epoll`. It answers a question itself, so a slow one holds up the other peers of that worker.
- The upkeep looks at the clock ten times a second and flushes when it is time.
- Compaction reads and writes blocks without the lock, and takes it to choose them and to put the new ones in place. It stops between two pages when the server is told to stop. If it can't write a block, it still deletes the old ones.

One lock is around the store. It is held while a batch goes to the log and while a flush runs. The locks for credentials and the cache are never held together with each other.

A peer has 10 seconds for a request and may be silent for 60. There are at most 4096 connections, and all the memory of one is bounded. If the limit of open files (`ulimit -n`, or `LimitNOFILE` of systemd) is too low for that, there are fewer, and the start says how many: 32 descriptors and 8 for each worker are kept for files. 4,144 are enough for all with 2 workers. If none is left for a peer, the server doesn't start.

## Foreign code

[seam.c](native_ffi/seam.c) joins OpenSSL and zstd to the program. It works on memory alone: Rattle's code reads and writes the sockets and files. [metrics_server.verdict.axioms](metrics_server.verdict.axioms) has what the proof takes on trust from each of its functions, and why it holds. Each is trusted to keep to the memory it is given, not to end the process, and to ask Linux only for memory, and OpenSSL also for random bytes, the time and its process number:

| Axioms | What they do |
| --- | --- |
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
| Nothing in `src` panics or has undefined behavior, whatever peers send and disks return. | **Proven** by Rattle for the MIR of [src](src), if the 12 axioms above hold. The loops of the threads don't end by themselves, so they are `#[partial]`. |
| What serves peers, keeps the store and compacts it makes only the system calls that are listed for its module. None of them can run a program, connect, bind a port, or send a signal. | **Proven** for all modules but the start in [main.rt](src/main.rt), beside calls for memory and locks. The lists are in [Allows.antt](specs/Allows.antt). It rests on what the axioms say of OpenSSL and zstd, which a trace of the server's system calls agrees with. |
| No failed allocation aborts. | **Proven** for the functions that [Allows.antt](specs/Allows.antt) gives `fallible_allocations`. A list of system calls doesn't rule it out for the others: they allocate by `try_` calls too, but that is by review. Threads and locks of `std` may abort. |
| No thread waits for a lock that waits for it. | The order of the locks for credentials and the cache is **proven**. That the lock of the store comes first is by review, and the soak and all tests run with it. |
| Nothing starts with settings that contradict each other, or without its certificates, credentials or durability. | **Tested** with the program, for each such setting. |
| A peer without a credential gets 401, and one that asks for another tenant, for what its credential isn't for, or with a revoked token or certificate gets 403. | **Tested** over TLS, with tokens and client certificates. |
| With `require-client-certificate`, no request is read from a peer without a certificate of the authority. | **Tested**, also with one of another authority and with TLS 1.2. |
| No path leads out of the two directories. | **Tested** with symbolic links to files that the same user may read. |
| Requests that come in pieces, many at once, never end, or aren't HTTP or TLS harm nobody else. | **Tested** over sockets. |
| `SIGKILL` loses no sample that a query has shown, and none counts twice. | **Tested** with 8 kills in a row while flushes and compaction run, and once more in the soak. A loss of power isn't tested. |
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

On x86-64 Linux, `just test-crate metrics_server metrics_server --native-only` proves and builds the program, and runs the tests above against it.
