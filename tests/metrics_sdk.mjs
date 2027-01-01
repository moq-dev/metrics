import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load } from "../.tmp/crates/metrics_sdk/wasm32/index.mjs";

const api = await load();
const { metrics_sdk: sdk, types } = api;
const encoder = new TextEncoder();
const bytes = (text) => new Uint8Array(Buffer.from(text, "hex"));
const frame = bytes(readFileSync(new URL("./fixtures/metrics_serve_timed_group.hex", import.meta.url), "utf8").trim().split(" ")[1]);
const wire = bytes(readFileSync(new URL("./metrics_wire.hex", import.meta.url), "utf8"));
const lend = (value) => api.copy(typeof value === "string" ? encoder.encode(value) : value);
const resultType = (name, value) => {
	const split = types[`Result_${name}_metrics_sdk_api_SdkError`].split(value);
	if (split.tag === "Err") throw new Error(sdk.SdkError.split(split.fields._0).tag);
	return split.fields._0;
};
const withResult = (name, run, ...args) => api.arena(() => {
	const value = run(...args.map((arg) => (arg instanceof Uint8Array || typeof arg === "string" ? lend(arg) : arg)));
	return resultType(name, value);
});
const queryString = (run, query) => api.arena(() => types.String.split(resultType("String", run(lend(query)))));
const queryBytes = (run, query) => api.arena(() => types.Vec_u8.split(resultType("Vec_u8", run(lend(query)))));
const decode = (value) => api.arena(() => {
	const fields = sdk.DecodedFrame.split(resultType("metrics_sdk_api_DecodedFrame", sdk.decode_frame(lend(value)))).fields;
	const owned = api.copyBytes(fields.bytes);
	const layout = {
		numbersAt: Number(fields.numbers_at), idsAt: Number(fields.ids_at), removedAt: Number(fields.removed_at), endsAt: Number(fields.ends_at),
		masksAt: Number(fields.masks_at), textAt: Number(fields.text_at), textLength: Number(fields.text_length),
		stringCount: Number(fields.string_count), rowMaskWords: Number(fields.row_mask_words), keyMaskWords: Number(fields.key_mask_words),
	};
	const foldedMask = new BigUint64Array(owned.buffer, layout.masksAt + layout.rowMaskWords * 8, layout.keyMaskWords);
	const foldedKeys = [];
	for (let row = 0; row < Number(fields.named); row++) for (let column = 0; column < Number(fields.columns); column++) {
		const index = row * Number(fields.columns) + column;
		if (((foldedMask[index >>> 6] ?? 0n) & (1n << BigInt(index & 63))) !== 0n) foldedKeys.push({ row, column });
	}
	return { ...fields, bytes: owned, layout, numbers: new Float64Array(owned.buffer, layout.numbersAt, Number(fields.rows)), foldedKeys,
		text: new TextDecoder().decode(owned.subarray(layout.textAt, layout.textAt + layout.textLength)) };
});
const timedHeader = (value) => api.arena(() => {
	const fields = sdk.TimedGroup.split(resultType("metrics_sdk_api_TimedGroup", sdk.timed_group_header(lend(value)))).fields;
	return { ...fields };
});

const track = queryString(sdk.query_track, "metrics('cdn/p1/**','egress_bytes') | rate(10s) | sum by (country) | topk(10, value)");
assert.equal(track, "cdn/p1/.metrics/q/AwIADGVncmVzc19ieXRlcwGQTgABAAdjb3VudHJ5AQoA6Aew6gEA");
const plan = queryBytes(sdk.query_plan, "metrics('cdn/p1/**','egress_bytes') | sum");
assert.equal(plan[0], 3);
const authorized = api.arena(() => {
	const value = sdk.authorized_track(lend("metrics('cdn/p1/**','egress_bytes') | sum"), lend("cdn/p1"));
	return types.String.split(resultType("String", value));
});
assert.match(authorized, /^cdn\/p1\/.metrics\/q\//);

const first = decode(frame);
assert.deepEqual(Array.from(first.bytes), Array.from(frame));
assert.deepEqual([first.kind, first.is_keyframe, first.quality, first.rows, first.named, first.columns, first.folded], [0, true, 1, 3, 3, 1, 2]);
assert.deepEqual([first.layout.numbersAt, first.layout.idsAt, first.layout.masksAt, first.layout.textAt, first.layout.textLength], [88, 112, 136, 152, 4]);
assert.deepEqual(Array.from(first.numbers), [-1.5, 8, 6.25]);
assert.equal(first.text, "eusa");
assert.deepEqual(first.foldedKeys, [{ row: 2, column: 0 }]);
const retained = new Uint8Array(first.bytes.buffer);
const retainedBefore = retained.slice();
const retainedNumbers = first.numbers;
const retainedNumbersBefore = retainedNumbers.slice();

const headerFields = timedHeader(frame);
assert.deepEqual([headerFields.sequence, headerFields.group_start_ms, headerFields.quality], [0n, 1699999200100n, 1]);

const roundTrip = api.arena(() => types.Vec_u8.split(resultType("Vec_u8", sdk.wire_round_trip(lend(wire)))));
assert.deepEqual(Array.from(roundTrip), Array.from(wire));
const encoded = api.arena(() => types.Vec_u8.split(resultType("Vec_u8", sdk.encode_gauge(1n, 2n, 10n, lend("tenant/service"), lend("load"), 0.5))));
assert.equal(Buffer.from(encoded.subarray(0, 4)).toString(), "MW01");

const histogramValues = new BigUint64Array([0.05, 0.1, 1, 5].map((value) => {
	const view = new DataView(new ArrayBuffer(8));
	view.setFloat64(0, value, true);
	return view.getBigUint64(0, true);
}));
const quantile = api.arena(() => {
	const histogramRegion = api.reserve(histogramValues.byteLength);
	histogramRegion.fill((view) => new BigUint64Array(view.buffer, view.byteOffset, histogramValues.length).set(histogramValues));
	const option = resultType("Option_u64", sdk.histogram_quantile_bits(histogramRegion, 8, 160, 0x3fe0000000000000n));
	return types.Option_u64.split(option);
});
assert.equal(quantile.tag, "Some");
assert.equal(quantile.fields._0, 0x3fb99811203f478an);
const delta = api.arena(() => resultType("u64", sdk.delta_bits(0x3ff8000000000000n, 0x4008000000000000n)));
assert.equal(delta, 0x3ff8000000000000n);

const encodedBatch = api.arena(() => {
  const labels = types.Vec_metrics_sdk_api_BatchLabel.make([
    sdk.BatchLabel.make({ key: types.String.make("region"), value: types.String.make("eu") }),
  ]);
  const samples = types.Vec_metrics_sdk_api_BatchSample.make([
    sdk.BatchSample.make({ timestamp_ms: 10n, start_ms: types.Option_u64.make("Some", { _0: 1n }), value_bits: 9n, kind: 0 }),
    sdk.BatchSample.make({ timestamp_ms: 11n, start_ms: types.Option_u64.make("None", {}), value_bits: 0x3fe0000000000000n, kind: 1 }),
  ]);
  return types.Vec_u8.split(resultType("Vec_u8", sdk.encode_batch(
    1n, 3n, lend("tenant/service"), lend("requests"), labels, samples,
  )));
});
assert.equal(Buffer.from(encodedBatch.subarray(0, 4)).toString(), "MW01");

for (let end = 0; end < frame.length; end++) {
  assert.throws(() => decode(frame.subarray(0, end)), `accepted truncated frame at ${end}`);
}
for (let offset = 0; offset < 4; offset++) {
  const mutated = frame.slice();
  mutated[offset] ^= 0xff;
  assert.throws(() => decode(mutated), `accepted mutated frame byte ${offset}`);
}

for (let i = 0; i < 256; i++) {
	api.arena(() => {
		const value = sdk.query_plan(lend("metrics('cdn/p1/**','egress_bytes') | sum"));
		types.Vec_u8.split(resultType("Vec_u8", value));
	});
}
const growthRegion = api.reserve(32 * 1024 * 1024);
growthRegion.fill((view) => view.fill(0));
api.release(growthRegion);
assert.deepEqual(Array.from(retained), Array.from(retainedBefore));
assert.deepEqual(Array.from(retainedNumbers), Array.from(retainedNumbersBefore));
assert.equal(retained.byteOffset % 8, 0);
assert.deepEqual(Array.from(retained.subarray(0, 8)), Array.from(frame.subarray(0, 8)));

console.log("metrics_sdk native/WASM contract passed");
