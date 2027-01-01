import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createMetricsClient, destination, GeneratedMetricsWasm, MetricsSdkError } from "../dist/index.js";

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
assert.throws(() => destination("", "requests"), RangeError);
assert.throws(() => destination("tenant", "bad\u0000name"), RangeError);
const emitter = client.emitter(destination("tenant/service", "requests"));
const encoded = await emitter.counter({ runId: 1n, batchId: 2n, timestampMs: 3n, value: 4n });
assert.equal(Buffer.from(encoded.subarray(0, 4)).toString(), "MW01");
let published;
await emitter.publish({ publish: (_destination, payload) => { published = payload; } }, {
  labels: [{ key: "region", value: "eu" }],
  samples: [
    { kind: "counter", runId: 1n, batchId: 3n, timestampMs: 10n, startMs: 1n, value: 9n },
    { kind: "gauge", runId: 1n, batchId: 3n, timestampMs: 11n, value: 0.5 },
  ],
});
assert.equal(Buffer.from(published.subarray(0, 4)).toString(), "MW01");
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
