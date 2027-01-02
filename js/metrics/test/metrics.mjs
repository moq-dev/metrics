import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createMetricsClient, GeneratedMetricsWasm, instantiate, loadGeneratedMetricsWasm, MetricsSdkError, QueryResult } from "@moq/metrics";
import { checkBundle } from "./bundle/check.mjs";

const fixture = Buffer.from(readFileSync(new URL("../../../tests/fixtures/metrics_serve_timed_group.hex", import.meta.url), "utf8").trim().split(" ")[1], "hex");
let requested;
let closed = false;
let subscriptionOptions;
const connection = {
  consumeBroadcast(path) {
    requested = path;
    return {
      track() {
        return {
          subscribe(options) {
            subscriptionOptions = options;
            return {
              ordered() {
                let used = false;
                return {
                  async readFrame() {
                    if (used) return undefined;
                    used = true;
                    return { payload: new Uint8Array(fixture), timestamp: 1n, foldedKeys: ["country"] };
                  },
                  close() { closed = true; },
                };
              },
              close() { closed = true; },
            };
          },
        };
      },
      close() { closed = true; },
    };
  },
};

const client = await createMetricsClient(connection);
const wasmBytes = readFileSync(new URL("../generated/index.wasm", import.meta.url));
const wasmUrl = new URL(`data:application/wasm;base64,${wasmBytes.toString("base64")}`);
for (const wasm of [
  await loadGeneratedMetricsWasm(wasmBytes),
  await loadGeneratedMetricsWasm(wasmUrl),
  new GeneratedMetricsWasm(await instantiate(wasmBytes)),
]) {
  assert.equal(wasm.delta(1.5, 3), 1.5);
}
const frames = [];
for await (const frame of client.query("metrics('cdn/p1/**','egress_bytes') | sum")) frames.push(frame);
assert.equal(frames.length, 1);
assert.equal(requested, "cdn/p1");
assert.deepEqual(subscriptionOptions.ranges, [{ start: { live: { min: null, max: null } }, order: "ascending" }]);
assert.equal(frames[0].scope, "cdn/p1");
assert.deepEqual(frames[0].foldedKeys[0], { row: 2, column: 0 });
assert.equal(frames[0].qualityByScope.get("cdn/p1"), 1);
assert.equal(frames[0].bytes.byteOffset % 8, 0);
assert.equal(closed, true);
assert.equal(await client.delta(1.5, 3), 1.5);
const isRefused = (code) => (error) => error instanceof MetricsSdkError && error.code === code;
const facade = await loadGeneratedMetricsWasm();
assert.throws(() => facade.decodeFrame([]), (error) => isRefused("Invalid")(error) && error.cause instanceof TypeError);
assert.throws(() => client.query("test", { maxFrameBytes: 0 }), isRefused("Limit"));
await assert.rejects(createMetricsClient(connection, { limits: { maxFrames: -1 } }), isRefused("Limit"));
const deep = Array(33).fill("a").join("/");
const badScopes = ["", "/a", "a/", "a//b", "a/../b", "a/./b", "a/.metrics", "a/.overflow", "a/*", "a/**", "a\u0085b", "a\u007f", "a\\b", deep];
for (const scope of badScopes) await assert.rejects(client.destination(scope, "requests"), isRefused("Invalid"), scope);
for (const scope of ["a\\/b", deep.slice(2), ".self"]) assert.equal((await client.destination(scope, "requests")).scope, scope);
for (const name of ["", "bad\u0000name", "bad\u0085name", "é".repeat(129)]) await assert.rejects(client.destination("tenant", name), isRefused("Invalid"), name);
// The limit is in bytes of UTF-8, and a metric can have a slash in its name.
for (const name of ["é".repeat(128), "http/requests"]) assert.equal((await client.destination("tenant", name)).name, name);
// UTF-8 can't say a lone surrogate, so it isn't replaced with another character.
await assert.rejects(client.destination("tenant", "a\ud800"), isRefused("InvalidUtf8"));

// No preset leads out of its scope's views, and nothing is asked of the transport for one that could.
const asked = [];
const presets = await createMetricsClient({
  consumeBroadcast(path) {
    return { track: (name) => { asked.push([path, name]); return { subscribe: () => ({ ordered: () => ({ readFrame: async () => undefined }) }) }; } };
  },
});
const drain = async (result) => { for await (const _frame of result) assert.fail("the track is empty"); };
for (const name of ["../q/foo", "..", ".", "", "a/b", "a\u0085"]) await assert.rejects(drain(presets.preset("acme", name)), isRefused("Invalid"), name);
for (const scope of badScopes) await assert.rejects(drain(presets.preset(scope, "totals")), isRefused("Invalid"), scope);
assert.deepEqual(asked, []);
await drain(presets.preset("acme", "totals"));
await drain(presets.preset("a\\/b", "totals"));
// An escaped slash doesn't end a segment, so this scope has none that is reserved.
await drain(presets.preset("a\\/.metrics/b", "totals"));
await drain(presets.query("metrics('a\\/.metrics/b/**','value') | sum"));
assert.deepEqual(asked.slice(0, 3), [["acme", ".metrics/view/totals"], ["a\\/b", ".metrics/view/totals"], ["a\\/.metrics/b", ".metrics/view/totals"]]);
assert.equal(asked[3][0], "a\\/.metrics/b");
assert.match(asked[3][1], /^\.metrics\/q\/[\w-]+$/);

const emitter = client.emitter(await client.destination("tenant/service", "requests"));
const ids = { runId: 1n, batchId: 3n };
const at = (timestampMs) => ({ ...ids, timestampMs });
const full = {
  ...ids,
  labels: [{ key: "region", value: "eu" }],
  samples: [
    { kind: "counter", timestampMs: 10n, windowMs: 1000n, value: 9n, labels: [{ key: "code", value: "200" }] },
    { kind: "counter", timestampMs: 11n, startMs: 1n, value: 9_007_199_254_740_993n },
    { kind: "counter", timestampMs: 12n, value: 0.5 },
    { kind: "gauge", timestampMs: 13n, value: -7n },
    { kind: "gauge", timestampMs: 14n, value: 0.5 },
    { kind: "histogram", timestampMs: 15n, windowMs: 1000n, value: await client.histogram([0.5, 2, 2, -1, 0], { scale: 2 }) },
    { kind: "end", timestampMs: 16n },
    { kind: "event", timestampMs: 17n, seq: 42n, labels: [{ key: "code", value: "500" }], fields: [{ key: "outcome", value: "failed" }] },
  ],
};
let published;
await emitter.publish({ publish: (_destination, payload) => { published = payload; } }, full);
// `batch_case` of metrics_sdk builds the same batch in Rattle, and checks what these bytes decode to.
assert.equal(Buffer.from(published).toString("hex"), readFileSync(new URL("../../../tests/fixtures/metrics_sdk_batch.hex", import.meta.url), "utf8").trim());
assert.deepEqual(await client.encodeBatch({ destination: emitter.destination, ...full }), published);
for (const sample of full.samples) {
  const { kind, ...fields } = sample;
  assert.deepEqual(await emitter[kind]({ ...ids, ...fields }), await emitter.encode({ ...ids, samples: [sample] }), kind);
}
// One sample alone keeps its labels and window.
const labels = [{ key: "code", value: "200" }];
const single = await emitter.counter({ ...at(10n), windowMs: 1000n, value: 9n, labels });
assert.deepEqual(single, await emitter.encode({ ...ids, labels, samples: [{ kind: "counter", timestampMs: 10n, windowMs: 1000n, value: 9n }] }));
assert.notDeepEqual(single, await emitter.counter({ ...at(10n), windowMs: 1000n, value: 9n }));
const refused = [
  ["NonCanonical", { ...full, samples: [{ kind: "gauge", timestampMs: 10n, value: 1, labels: full.labels }] }],
  ["Invalid", { ...ids, samples: [] }],
  ["Invalid", { ...ids, samples: [{ ...full.samples[0], runId: 2n }] }],
  ["Invalid", { ...ids, samples: [{ ...full.samples[0], batchId: 4n }] }],
  ["Invalid", { kind: "counter", ...at(10n), windowMs: 1000n, startMs: 1n, value: 9n }],
  ["Invalid", { kind: "counter", ...at(10n), windowMs: 0n, value: 9n }],
  ["Invalid", { kind: "counter", ...at(10n), value: -0.5 }],
  ["TypeMismatch", { kind: "gauge", ...at(10n), value: "1" }],
  ["Invalid", { kind: "histogram", ...at(10n), value: { ...full.samples[5].value, count: 9n } }],
  ["Invalid", { kind: "histogram", ...at(10n), value: { ...full.samples[5].value, max: undefined } }],
  ["Unsupported", { kind: "summary", ...at(10n), value: 1 }],
];
for (const [code, sample] of refused) await assert.rejects(emitter.encode(sample), isRefused(code), code);
// What doesn't fit its integer is refused and not cut off.
const outOfRange = (error) => isRefused("Invalid")(error) && error.cause instanceof RangeError;
for (const sample of [
  { kind: "counter", ...at(10n), value: 1n << 64n },
  { kind: "counter", ...at(10n), value: -1n },
  { kind: "gauge", ...at(10n), value: 1n << 63n },
  { ...full, runId: 1n << 128n },
  { ...full, batchId: 1n << 64n },
]) {
  await assert.rejects(emitter.encode(sample), outOfRange);
}
await assert.rejects(client.histogram([1], { scale: 300 }), outOfRange);
await assert.rejects(client.histogram([1], { maxBuckets: -1 }), outOfRange);
// The operation identifies the Rattle result, rather than a JS float pre-check.
const invalidFloat = (operation) => (error) => isRefused("Invalid")(error) && error.message === `${operation} failed: Invalid`;
for (const value of [NaN, Infinity, -Infinity]) {
  await assert.rejects(emitter.gauge({ ...at(10n), value }), invalidFloat("encode_batch"));
  await assert.rejects(emitter.counter({ ...at(10n), value }), invalidFloat("encode_batch"));
  await assert.rejects(client.histogram([value]), invalidFloat("sketch_histogram"));
  await assert.rejects(client.delta(1, value), invalidFloat("delta_bits"));
}
console.log("@moq/metrics contract passed");

const decoded = (sequence, isKeyframe) => ({
  bytes: new Uint8Array([sequence]), numbers: new Float64Array(), rowIds: new Uint32Array(),
  removedIds: new Uint32Array(), rowMask: new BigUint64Array(), foldedMask: new BigUint64Array(),
  stringEnds: new Uint32Array(), strings: [], text: "", layout: {
    numbersAt: 0, idsAt: 0, removedAt: 0, endsAt: 0, masksAt: 0, textAt: 0, stringCount: 0,
    textLength: 0, rowMaskWords: 0, keyMaskWords: 0,
  }, kind: "groups", isKeyframe, quality: 0, qualityByScope: new Map(), sequence: BigInt(sequence),
  timestampMs: 0n, rows: 0, named: 0, columns: 0, removed: 0, mismatched: 0, folded: 0,
  excluded: 0, foldedKeys: [],
});
const resyncWasm = {
  queryTrack: () => "tenant/.metrics/q/test",
  decodeFrame: (payload) => decoded(payload[0], payload[1] === 1),
};
const resyncConnection = (payloads) => ({
  consumeBroadcast() {
    return {
      track() {
        return { subscribe: () => ({ ordered: () => {
          let index = 0;
          return { readFrame: async () => index < payloads.length ? { payload: payloads[index++] } : undefined, close() {} };
        }, close() {} }) };
      },
      close() {},
    };
  },
});
const late = await createMetricsClient(resyncConnection([new Uint8Array([2, 0]), new Uint8Array([3, 1])]), { wasm: resyncWasm });
const lateFrames = [];
for await (const frame of late.query("metrics('tenant/**','value') | sum")) lateFrames.push(frame);
assert.equal(lateFrames.length, 1);
assert.equal(lateFrames[0].sequence, 3n);
assert.equal(lateFrames[0].resynced, true);
const gap = await createMetricsClient(resyncConnection([
  new Uint8Array([1, 1]), new Uint8Array([3, 0]), new Uint8Array([4, 1]),
]), { wasm: resyncWasm });
const gapFrames = [];
for await (const frame of gap.query("metrics('tenant/**','value') | sum")) gapFrames.push(frame);
assert.deepEqual(gapFrames.map((frame) => [frame.sequence, frame.resynced]), [[1n, undefined], [4n, true]]);
// An adjacent keyframe is continuous. Repeated and skipped sequences both reset the stream.
const keys = await createMetricsClient(resyncConnection([0, 0, 1, 3].map((seq) => Uint8Array.of(seq, 1))), { wasm: resyncWasm });
const flags = [];
for await (const frame of keys.query("test")) flags.push(frame.resynced);
assert.deepEqual(flags, [undefined, true, undefined, true]);
const limited = await createMetricsClient(resyncConnection([Uint8Array.of(0, 1), Uint8Array.of(1, 0)]), {
  wasm: resyncWasm, limits: { maxFrames: 1 },
});
const iterator = limited.query("test")[Symbol.asyncIterator]();
assert.equal((await iterator.next()).value.sequence, 0n);
await assert.rejects(iterator.next(), isRefused("Limit"));

const withReader = (ordered, close) => createMetricsClient({
  consumeBroadcast: () => ({ track: () => ({ subscribe: () => ({ ordered: () => ordered, close }) }) }),
}, { wasm: resyncWasm });
for (const reject of [false, true]) {
  const controller = new AbortController();
  const reason = new Error("caller stopped the query");
  const aborted = await withReader({
    async readFrame() {
      controller.abort(reason);
      if (reject) throw new Error("transport closed");
      return undefined;
    },
  });
  await assert.rejects(drain(aborted.query("test", { signal: controller.signal })), (error) => error === reason);
}

// Unsubscribe while the generator is suspended at yield. Its return() runs the throwing finally.
const failure = new Error("subscriber close failed");
const throwing = await withReader({ readFrame: async () => ({ payload: Uint8Array.of(0, 1) }) }, () => { throw failure; });
const subscription = throwing.query("test").subscribe(() => subscription.unsubscribe(), assert.fail);
assert.equal((await subscription.closed).error, failure);

// A cleanup failure must not replace the error that caused cleanup.
const listenerError = new Error("listener failed");
let reported;
const listener = throwing.query("test").subscribe(() => { throw listenerError; }, (error) => { reported = error; });
assert.equal((await listener.closed).error, listenerError);
assert.equal(reported, listenerError);
const stopped = new AbortController();
const reason = new Error("query stopped");
const failedClose = await withReader({
  async readFrame() { stopped.abort(reason); },
  async close() { throw failure; },
});
await assert.rejects(drain(failedClose.query("test", { signal: stopped.signal })), (error) => error === reason);

// An iterator may rely on return() to unblock a pending next().
let returns = 0;
let finishRead;
const pending = new QueryResult(() => ({
  next: () => new Promise((resolve) => { finishRead = resolve; }),
  async return() {
    returns++;
    finishRead({ done: true });
    throw failure;
  },
})).subscribe(assert.fail, assert.fail);
pending.unsubscribe();
pending.unsubscribe();
assert.equal((await pending.closed).error, failure);
assert.equal(returns, 1);
let requestedOrigin;
let closedOrigin = false;
const originClient = await createMetricsClient({
  request(path) {
    requestedOrigin = path;
    return {
      broadcast: async () => resyncConnection([new Uint8Array([7, 1])]).consumeBroadcast(path),
      close() { closedOrigin = true; },
    };
  },
}, { wasm: resyncWasm });
for await (const _frame of originClient.query("metrics('tenant/**','value') | sum")) {}
assert.equal(requestedOrigin, "tenant");
assert.equal(closedOrigin, true);
console.log("@moq/metrics resynchronization contract passed");

let requestedGetter;
const getterClient = await createMetricsClient({
  origin: {
    peek: () => ({
      request(path) {
        requestedGetter = path;
        return {
          broadcast: async () => resyncConnection([new Uint8Array([8, 1])]).consumeBroadcast(path),
          close() {},
        };
      },
    }),
  },
}, { wasm: resyncWasm });
for await (const _frame of getterClient.query("metrics('tenant/**','value') | sum")) {}
assert.equal(requestedGetter, "tenant");
console.log("@moq/metrics origin getter contract passed");

// Exercise dictionary decoding with an empty first key. The first end has no character
// boundary to trigger the normal loop, so this catches regressions in the leading-zero path.
const dictionaryBytes = new Uint8Array(64);
const dictionaryView = new DataView(dictionaryBytes.buffer);
dictionaryView.setUint32(0, 0, true);
dictionaryView.setUint32(4, 5, true);
dictionaryBytes.set(new TextEncoder().encode("value"), 8);
const dictionaryFields = {
  bytes: dictionaryBytes, numbers_at: 0, ids_at: 0, removed_at: 0, ends_at: 0, masks_at: 0,
  text_at: 8, string_count: 2, text_length: 5, row_mask_words: 0, key_mask_words: 0,
  kind: 0, is_keyframe: true, quality: 0, sequence: 1n, timestamp_ms: 0n, rows: 0,
  columns: 0, named: 0, removed: 0, mismatched: 0, folded: 0, excluded: 0,
};
const dictionaryFrame = {};
const resultBinding = { split: (value) => value };
const dictionaryApi = {
  arena: (run) => run(),
  copy: (value) => value,
  copyBytes: (value) => value,
  metrics_sdk: {
    decode_frame: () => ({ tag: "Ok", fields: { _0: dictionaryFrame } }),
    DecodedFrame: { split: () => ({ fields: dictionaryFields }) },
    SdkError: { split: () => ({ tag: "Invalid" }) },
  },
  types: {
    Result_metrics_sdk_api_DecodedFrame_metrics_sdk_api_SdkError: resultBinding,
  },
};
const dictionaryDecoded = new GeneratedMetricsWasm(dictionaryApi).decodeFrame(dictionaryBytes);
assert.deepEqual(dictionaryDecoded.strings, ["", "value"]);
console.log("@moq/metrics dictionary contract passed");

// Real groups of metrics_serve: a keyframe and the deltas after it. Without the first delta, the rest have nothing to add to.
const recorded = readFileSync(new URL("../../../tests/fixtures/metrics_serve_timed_group.hex", import.meta.url), "utf8").trim().split("\n").map((line) => line.split(" "));
const groupsOf = (name) => recorded.filter(([of]) => of === name).map(([, bytes]) => new Uint8Array(Buffer.from(bytes, "hex")));
const collect = async (payloads) => {
  const frames = [];
  const golden = await createMetricsClient(resyncConnection(payloads));
  for await (const frame of golden.query("metrics('tenant/**','value') | sum")) frames.push(frame);
  return frames;
};
const loads = groupsOf("load");
// Restart directly on a keyframe, without a missing delta to put us in recovery first.
const restarted = await collect([...loads, loads[0], loads[1]]);
assert.deepEqual(restarted.slice(-2).map(({ sequence, resynced }) => [sequence, resynced]), [[0n, true], [1n, undefined]]);
assert.deepEqual((await collect(loads)).map((frame) => [frame.sequence, frame.isKeyframe, frame.resynced]), [[0n, true, undefined], [1n, false, undefined], [2n, false, undefined], [3n, false, undefined]]);
assert.deepEqual((await collect([loads[0], loads[2], loads[3], loads[0]])).map((frame) => [frame.sequence, frame.resynced]), [[0n, undefined], [0n, true]]);
const [event] = await collect(groupsOf("events"));
assert.equal(event.kind, "events");
assert.equal(event.numbers.length, event.rows * 6);
assert.deepEqual(event.strings, ["cdn/a", "failed", "region", "eu", "reason", "because"]);
console.log("@moq/metrics recorded group contract passed");

await checkBundle();
console.log("@moq/metrics bundler contract passed");
