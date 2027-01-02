import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { replay } from "./common/parity.mjs";

const build = process.argv[2];
const { load } = await import(`../.tmp/crates/${build}/wasm32/index.mjs`);
const api = await load();
const { metrics_sdk: sdk, metrics_wire: wireApi, types } = api;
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
const pair = (run, ...args) => api.arena(() => {
	const value = resultType("metrics_query_canonical_QueryTrack", run(...args.map(lend)));
	const { broadcast, track } = api.metrics_query.QueryTrack.split(value).fields;
	return [types.String.split(broadcast), types.String.split(track)];
});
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

const track = pair(sdk.query_track, "metrics('cdn/p1/**','egress_bytes') | rate(10s) | sum by (country) | topk(10, value)");
assert.deepEqual(track, [".metrics/cdn/p1", "q/AwIADGVncmVzc19ieXRlcwGQTgABAAdjb3VudHJ5AQoA6Aew6gEA"]);
const plan = queryBytes(sdk.query_plan, "metrics('cdn/p1/**','egress_bytes') | sum");
assert.equal(plan[0], 3);
const authorized = pair(sdk.authorized_track, "metrics('cdn/p1/**','egress_bytes') | sum", "cdn/p1");
assert.deepEqual(authorized, pair(sdk.query_track, "metrics('cdn/p1/**','egress_bytes') | sum"));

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

// Each recorded case, and all that Rust answered, which includes that the SDK and the server's router agree on each name.
const answers = {
	name_case: (input) => String(sdk.name_case(api.copy(input))),
	kind_case: (input) => String(sdk.kind_case(api.copy(input))),
	batch_case: (input) => String(Number(sdk.batch_case(api.copy(input)))),
	frame_case: (input) => String(sdk.frame_case(api.copy(input))),
};
for (const line of readFileSync(new URL("../rattle/metrics_sdk/mir/cases.txt", import.meta.url), "utf8").trim().split("\n")) {
	const [name, input, answer] = line.split(" ");
	assert.equal(api.arena(() => answers[name](bytes(input))), answer, line);
}
replay(api, build, answers);

const failure = (name, value) => {
	const split = types[`Result_${name}_metrics_sdk_api_SdkError`].split(value);
	return split.tag === "Err" ? sdk.SdkError.split(split.fields._0).tag : null;
};
for (const scope of ["acme", "a\\/b", "a\\/.metrics/b", "a".repeat(4087), Array(31).fill("a").join("/")]) {
	assert.deepEqual(pair(sdk.preset_track, scope, "totals"), [".metrics/" + scope, "view/totals"]);
	assert.equal(pair(sdk.query_track, "events('" + scope + "')")[0], ".metrics/" + scope);
}
for (const scope of ["a".repeat(4088), "a".repeat(4096), Array(32).fill("a").join("/")]) {
	assert.throws(() => pair(sdk.preset_track, scope, "totals"), /Limit/);
	assert.throws(() => pair(sdk.query_track, "events('" + scope + "')"), /Limit/);
	assert.equal(queryBytes(sdk.query_plan, "events('" + scope + "')")[0], 3);
}
for (const name of ["../q/foo", "..", ".", "", "a/b", "a\u0085", "a\n"]) {
	assert.equal(api.arena(() => failure("metrics_query_canonical_QueryTrack", sdk.preset_track(lend("acme"), lend(name)))), "Invalid", name);
}
const deep = Array(33).fill("a").join("/");
for (const scope of ["", "a//b", "a/../b", "a/.metrics", "a/.overflow", "a/*", "a/**", "a\u0085b", "a\\b", deep]) {
	assert.equal(api.arena(() => failure("unit", sdk.validate_scope(lend(scope)))), "Invalid", scope);
}
for (const scope of ["a\\/b", deep.slice(2)]) assert.equal(api.arena(() => failure("unit", sdk.validate_scope(lend(scope)))), null, scope);
assert.equal(api.arena(() => failure("unit", sdk.validate_metric_name(lend("é".repeat(128))))), null);
assert.equal(api.arena(() => failure("unit", sdk.validate_metric_name(lend("é".repeat(129))))), "Invalid");

// The same key on a batch and its sample fails whole.
const clash = api.arena(() => {
	const labels = () => types.Vec_metrics_sdk_api_BatchLabel.make([sdk.BatchLabel.make({ key: types.String.make("region"), value: types.String.make("eu") })]);
	const sample = sdk.BatchSample.make({
		timestamp_ms: 10n, start_ms: types.Option_u64.make("None", {}), labels: labels(),
		kind: wireApi.SeriesKind.make("GaugeInt", {}), value: sdk.BatchValue.make("GaugeInt", { _0: -1n }),
	});
	return failure("Vec_u8", sdk.encode_batch(1n, 3n, lend("a/b"), lend("c"), labels(),
		types.Vec_metrics_sdk_api_BatchSample.make([sample]), types.Vec_metrics_sdk_api_BatchEvent.make([])));
});
assert.equal(clash, "NonCanonical");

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
