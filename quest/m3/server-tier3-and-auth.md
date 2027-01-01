# [L] Object storage and moq-auth tokens for moq-metrics

## Goal

Finish the native server with the two parts of its plan that it lacks. The program, its durable store, the HTTP/JSON query API, compaction, confinement and the soak are done, as [its README](/rattle/metrics_server/README.md) describes.

- **Tier 3:** blocks go to an S3-compatible bucket and queries read them from there, so history outlives the disk of one collector. The server keeps its blocks in `<data-dir>/blocks` today and refuses `tier3-endpoint` and `tier3-bucket` at the start.
- **Tokens:** a peer proves its scopes with a signed `moq-auth` token, so one token serves the relay and the collector without a line in `auth.json` for each client. The server knows peers by client certificates and by opaque bearer tokens today.

Non-goals: changing the block format, the names of blocks, or how the engine chooses a tier; sharing one bucket between collectors that compact the same tenant; issuing tokens, or taking away certificates and opaque tokens.

## Plan

- **Tier 3 object storage:**
  - **Outbound TLS (`rattle/metrics_server/`):** Use a TLS client of Rattle's std if there is one by then, or else add the client's entry points to `native_ffi/seam.c`, each with its axiom and its limit in `src/foreign.rt`. Check the certificate and the name of the endpoint.
  - **Confinement:** Read the credentials and look up the endpoint before Landlock, and leave exactly one right to connect, to that port. Without Tier 3 the server still gives up all of them. Name the new system calls for the module that connects and for no other in `specs/Allows.antt`.
  - **Requests:** Decide in `rattle/metrics_server_core` without I/O: SigV4, conditional creates, bounded listings, and what to do with each status. Compare with the vectors that AWS publishes and with `rattle/metrics_store/native_ffi/object_store.rs`.
  - **Order of writes:** `Store::publish` stores a block only once the flush file is synced, and the checkpoint moves only after all of its blocks are stored. So a crash repeats an upload and never skips one. No request to the bucket waits under the lock of the store.
  - **Reads:** Fetch footers and pages by range, check the hash of what is cached, and keep the memory of peers bounded when the bucket is slow.
  - **Verification:** Run the program against a local S3-compatible server that fails, stalls, repeats and cuts off. Kill it at each step of a flush and of a compaction, and check that no acknowledged sample is lost or counted twice. Measure a cold query over a day in `just soak`.
- **Tokens of `moq-auth`:**
  - **Claims:** Turn verified claims into a `Principal` in `rattle/metrics_server_core/src/auth.rt`: `subscribe` scopes for queries and `push` scopes for ingest, each as a `Grant`, never one for the other. Use the proven rules of `moq_auth` in `kixel-ai/snek` rather than a second copy of them.
  - **Signatures:** Check them in OpenSSL through one more function of `native_ffi/seam.c`, with its axiom and its limit. The operator names the keys and the algorithm of each. The token chooses neither.
  - **Time and revocation:** Refuse a token before its time, after it, and while the clock is in doubt. `auth.json` can revoke a token by its id, and that ends what it could do within a second, as for the other credentials.
  - **Verification:** Test forged, cut, expired, early and revoked tokens, another key or algorithm, and scopes of another tenant against the program over TLS. Fuzz the parser in the core as Rust and wasm32, and refuse each of its allocations.

## Required

- [Ranged footer and page reads for metrics_store](/quest/m3/store-ranged-block-reads.md) - provides the authenticated ranged footer and page fetch API consumed by Tier 3 S3 reads
- [Fix metrics_server NTP clock-jump wedge, Landlock <6.12 fallback, lock/buffer bounds, and sleep tests](/quest/m3/server-hardening-and-landlock-compat.md) - settles Landlock ABI negotiation, leveled store locking, non-blocking query execution, and aggregate response-buffer bounds before adding outbound S3 TLS and `moq-auth`

## Closes

- [metrics_server: store blocks in S3-compatible object storage](https://github.com/moq-dev/metrics/issues/108)
- [metrics_server: accept verified moq-auth tokens](https://github.com/moq-dev/metrics/issues/109)

## Hosts

- linux - native server binary and Landlock confinement require Linux
- x86_64 - native executable backend targets x86-64 Linux
