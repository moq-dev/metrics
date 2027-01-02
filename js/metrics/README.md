# `@moq/metrics`

`@moq/metrics` is the UI-agnostic TypeScript client for MoQ metrics tracks. It
accepts an `@moq/net` connection or origin reader directly, as well as the same
structural shape in a Node test double.

The package has no JavaScript codec, histogram, query canonicalizer, or
validation of scopes and names. The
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

On a gap, the client skips deltas until the next keyframe. That keyframe has
`resynced: true`, as does any keyframe whose sequence jumps forward or back,
including a server restart at zero. A restart at exactly the next sequence
would require a wire epoch to detect. Aborting a query preserves the signal's
reason. After `unsubscribe()`, await the subscription's `closed` promise to
observe cleanup errors without receiving more callbacks.

`client.preset(scope, name)` reads a preset of the server's configuration. A
scope or name that the server could have no preset for, such as `../q/foo`,
fails before anything is asked of the transport.

## Encoding

```ts
const requests = client.emitter(await client.destination("cdn/p1", "requests"));
await requests.publish(transport, {
  runId,
  batchId,
  labels: [{ key: "region", value: "eu" }],
  samples: [
    { kind: "counter", timestampMs, windowMs: 1000n, value: 9n, labels: [{ key: "code", value: "200" }] },
    { kind: "event", timestampMs, seq: 1n, fields: [{ key: "outcome", value: "failed" }] },
  ],
});
```

`client.destination(scope, name)` checks both in Rattle and rejects with a
`MetricsSdkError` if either is invalid. `Emitter<D>` keeps that destination in
its type and calls the transport only after Rattle has encoded a valid v4
telemetry batch. Pass `runId` and `batchId` once on the batch. Both `encode`
and `publish` also accept a single sample with the IDs at the top level.
The `counter`, `gauge`, `histogram`, `event` and `end` helpers encode one such
sample and supply its `kind`, as in
`await requests.end({ runId, batchId, timestampMs })`.

Validation failures, including empty batches, IDs inside `samples`, out-of-range
integers and non-finite values, throw `MetricsSdkError`. Its `code` describes
the failure. For generated binding errors, `cause` holds the original exception.
Query limits throw the `MetricsLimitError` subclass with code `Limit`.

| `kind` | `value` |
| --- | --- |
| `counter` | What was added in `windowMs`, or else the total since `startMs` |
| `gauge` | The current value |
| `histogram` | What `client.histogram(values)` gives, of `windowMs` or since `startMs` |
| `end` | None. It ends each series that has these labels |
| `event` | None. It has a `seq` and `fields`, and the name of the destination is its kind |

For a counter or gauge, a `bigint` is an integer and a `number` a float. Those
are two different series, so keep to one of them. A sample can have labels
beside those of its batch. If both have the same key, the batch is refused.

## Bundling

The package names its WASM with a literal `new URL` call, so a bundler that
follows it emits the asset. The generated module reads its ABI metadata from a
custom section in that WASM, so no separate JSON file is needed. The tests
check this with webpack.

To supply a different asset location, pass a fetchable URL or a
`BufferSource` to `loadGeneratedMetricsWasm`. For example, a worker can use
`createMetricsClient(connection, { wasm: loadGeneratedMetricsWasm(bytes) })`.
For direct access to the generated API, import `instantiate` from
`@moq/metrics` and call `await instantiate(bytes)`.

The current build of `index.wasm` is 104,781 bytes, or 42,477 bytes with
`gzip -9c index.wasm`. If you serve the generated assets separately, deploy
the JavaScript and WASM files together. They use web ABI v2.

## Build

In a fresh checkout, run these commands in this directory from the repository
development shell to compile the declarations and ESM output in `dist/`.

```sh
ln -sfn "$METRICS_SDK_NODE_MODULES" node_modules
npm run build
```

Run `npm test` to also check the types, Node contracts and browser bundle.
After a lockfile update, refresh the link from the new development shell.
To test without writing to this directory, use the [offline SDK test](../../CONTRIBUTING.md#offline-sdk-tests).

After a change to `rattle/metrics_sdk` or the crates below it, run
`just generate-sdk` and commit `generated/`. The gate builds it again and
refuses any difference.
