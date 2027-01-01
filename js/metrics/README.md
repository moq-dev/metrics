# `@moq/metrics`

`@moq/metrics` is the UI-agnostic TypeScript client for MoQ metrics tracks. It
accepts an `@moq/net` connection or origin reader directly, as well as the same
structural shape in a Node test double.

The package has no JavaScript codec, histogram, or query canonicalizer. The
build emits one `metrics_sdk` module with `snek js --size`, and `src/wasm.ts`
only owns the generated Region handles and copies returned values into ordinary
JavaScript values. Frame bytes are copied once by the facade and can safely be
retained across asynchronous ticks and WASM memory growth.

## Querying

```ts
import { createMetricsClient } from "@moq/metrics";

const client = await createMetricsClient(connection);
for await (const frame of client.query("metrics('cdn/p1/**','egress_bytes') | sum")) {
  console.log(frame.scope, frame.quality, frame.foldedKeys, frame.bytes);
}
```

`MetricFrame.qualityByScope` retains scoped `DataQuality` bits and
`foldedKeys` carries folded row and column positions from the validated ML01
mask. Group frames expose `numbers` and `rowIds`, while event frames expose the
six-column `BigUint64Array` `numbers` and the `eventIds` count columns.
`strings` resolves the UTF-8 dictionary ends to JavaScript strings without a
second decode. Query and frame limits are bounded and fail closed. Query ranges
can request historical groups followed by the live edge, and
`QueryResult.subscribe` provides a small reactive listener API in addition to
async iteration.

Use `destination(scope, name)` to construct a validated destination before
creating an emitter. `Emitter<D>` keeps that destination in its type and calls
the transport only after Rattle has encoded a valid v4 telemetry batch. A
`publish` call can carry one sample or a bounded list of samples with validated
label pairs. The list shares one `runId` and `batchId`, which are checked before
encoding.

The measured `index.wasm` artifact is 88,492 bytes, or 36,255 bytes with
`gzip -9`. On `azure-arm` aarch64 Linux with Node.js 24.22.3, decoding the
156-byte recorded frame took 11.98 microseconds on average over 10,000 calls
after 1,000 warm-up calls.

The repository contract passed in Node.js 24.22.3 and Bun 1.4.5. A headless
Chromium 159.0.8154.107 page also loaded the package through its browser fetch
path and matched the canonical track and histogram answer.

## Build

From the repository development shell, run `npm run build` in this directory.
It first emits `generated/index.{wasm,mjs,d.ts}` from `rattle/metrics_sdk`, then
compiles the declarations and ESM output in `dist/`.
