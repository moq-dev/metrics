import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load } from "../.tmp/crates/metrics_block/wasm32/index.mjs";
import { bits, replay } from "./common/parity.mjs";

const TRAILER = 40;
const START = 1_700_000_000_000n;
const cases = readFileSync(new URL("../rattle/metrics_block/mir/cases.txt", import.meta.url), "utf8")
	.trim().split("\n").map((line) => line.split(" "));
const fromHex = (hex) => new Uint8Array(Buffer.from(hex, "hex"));
// The original unnumbered MB04 case.
const legacy = fromHex(cases.find(([name, , answer]) => name === "hostile_case" && answer === "281")[1]);

const api = await load();
const { metrics_block: own, types } = api;

const inner = (value) => {
	const { tag, fields } = api.split(value);
	return { tag, field: fields[0] ?? null };
};
/** What a `Result` holds, or the name of its error. */
const result = (value) => {
	const { tag, field } = inner(value);
	return tag === "Ok" ? field : { error: api.split(field).tag };
};
const option = (value) => {
	const { tag, field } = inner(value);
	return tag === "Some" ? field : null;
};
const some = (type, value) => types[`Option_${type}`].make(...(value === null ? ["None", {}] : ["Some", { _0: value }]));
const lend = (bytes) => api.copy(bytes);
const string = (text) => types.String.make(text);
const callCore = (fn, ...args) => {
	return fn(...args.map(arg => typeof arg === "string" ? api.copy(new TextEncoder().encode(arg)) : arg));
};
const selector = (prefix, kind) => prefix === null ? null : result(callCore(api.metrics_core.ScopeSelector.new,
	api.metrics_core.ScopeKind.make(kind, {}), prefix));
const parse = (text) => result(callCore(api.metrics_core.Scope.parse, text));
/** A scope of a series or a quality. The root is `null`. */
const scope = (text) => some("metrics_core_scope_Scope", text === null ? null : parse(text));
const number = (value) => (value === null ? null : api.metrics_core.Finite.get(value));
const labels = (all) => types.Vec_metrics_block_build_Label.make(
	all.map(([key, value, is_folded]) => own.Label.make({ key: string(key), value: string(value), is_folded })));

const open = (tail, total) => result(own.Index.open(lend(tail), BigInt(total)));
const text = (index, id) => types.str.split(option(own.Index.text(index, id)));
const fields = (type, value) => own[type].split(value).fields;

/** The decompressed bytes of a page. */
const raw = (index, at, block) => {
	const stored = types.Slice_u8.split(result(own.Index.stored(index, BigInt(at), lend(block)))).slice();
	if (own.Codec.split(own.Index.codec(index)).tag === "Raw") return stored;
	const { raw_len } = fields("Page", option(own.Index.page(index, BigInt(at))));
	return types.Vec_u8.split(result(own.decompress(lend(stored), raw_len))).slice();
};

const bins = (histogram) => {
	const { ExpHistogram, BucketRun } = api.metrics_sketch;
	const run = (value) => {
		const { offset, count } = BucketRun.split(option(value)).fields;
		return [offset, count];
	};
	const side = (name) => Array.from({ length: Number(ExpHistogram[`${name}_len`](histogram)) },
		(_, at) => run(ExpHistogram[`${name}_run`](histogram, BigInt(at))));
	return { count: ExpHistogram.count(histogram), sum: number(ExpHistogram.sum(histogram)), positive: side("positive") };
};

/** A series with its samples, or why they can't be read. */
const read = (index, block) => {
	const chunks = [];
	for (let at = own.Index.event_page_count(index); at < own.Index.page_count(index); at++) {
		chunks.push(...types.Vec_metrics_block_chunk_Chunk.split(result(own.Index.chunks(index, at, lend(raw(index, at, block))))));
	}
	return chunks.map((chunk, at) => {
		const info = fields("ChunkInfo", option(own.Index.chunk_info(index, BigInt(at))));
		const kind = own.SeriesKind.split(info.kind).tag;
		const named = Array.from({ length: Number(info.labels) }, (_, n) => {
			const label = fields("LabelId", option(own.Index.chunk_label(index, BigInt(at), BigInt(n))));
			return [text(index, label.key), text(index, label.value), label.is_folded];
		});
		const value = (n) => {
			if (kind.endsWith("Histogram")) return bins(option(result(own.Chunk.histogram(chunk, n))));
			if (kind.endsWith("Rollup")) {
				const [name, type, amount] = kind === "GaugeIntRollup" ? ["int_rollup", "IntRollup", (it) => it] : ["real_rollup", "RealRollup", number];
				const { min, max, sum, count, last, last_ts_ms } = fields(type, option(own.Chunk[name](chunk, n)));
				return [amount(min), amount(max), amount(sum), count, amount(last), last_ts_ms];
			}
			if (kind.endsWith("Float")) return number(option(own.Chunk.real(chunk, n)));
			return option(kind === "GaugeInt" ? own.Chunk.signed(chunk, n) : own.Chunk.integer(chunk, n));
		};
		const timestamps = [...types.Slice_u64.split(own.Chunk.timestamps(chunk))];
		return {
			scope: text(index, info.scope),
			class: own.OverflowClass.split(info.class).tag,
			metric: text(index, info.metric),
			kind,
			labels: named,
			timestamps,
			starts: timestamps.map((_, n) => option(own.Chunk.start_ms(chunk, BigInt(n)))),
			values: timestamps.map((_, n) => value(BigInt(n))),
			resets: timestamps.map((_, n) => option(own.Chunk.reset_count(chunk, BigInt(n)))),
			ends: [...types.Slice_u64.split(own.Chunk.ends(chunk))],
		};
	});
};

const select = (index, prefix, kind, wanted, end_ms = 2n ** 64n - 1n) => {
	const chosen = result(own.Index.select(index, own.Query.make({
		scope: some("metrics_core_scope_ScopeSelector", selector(prefix, kind)),
		class: some("metrics_block_model_OverflowClass", null), metric: some("String", null),
		labels: labels(wanted), range: option(api.metrics_core.TimeRange.closed(0n, end_ms)),
	})));
	const found = [];
	for (let at = option(own.Selection.next(chosen, 0n)); at !== null; at = option(own.Selection.next(chosen, at + 1n))) found.push(Number(at));
	return found;
};

let golden;
api.arena(() => {
	for (const [name, hex, answer] of cases) assert.equal(own[name](lend(fromHex(hex))), BigInt(answer), `${name} ${hex.slice(0, 40)}`);
	const { bytes, hash } = fields("Block", result(own.golden_block()));
	golden = new Uint8Array(types.Vec_u8.split(bytes));
	assert.equal(option(own.Index.written(open(legacy, legacy.length))), null);
	assert.deepEqual({ ...fields("WriteSpan", option(own.Index.written(open(golden, golden.length)))) }, { first: 1n, last: 1n });
	assert.deepEqual(fields("BlockHash", result(own.verify(lend(golden)))), fields("BlockHash", hash));
});

api.arena(() => {
	const { footer_len } = fields("Trailer", result(own.Trailer.read(lend(golden.slice(-TRAILER)))));
	assert.deepEqual(open(golden.slice(-TRAILER - footer_len + 1), golden.length), { error: "Truncated" });
	const index = open(golden.slice(-TRAILER - footer_len), golden.length);
	const timestamps = [START, START + 1000n, START + 2001n];
	const moq = ["protocol", "moq", false];
	const gauge = { class: "Exact", timestamps, starts: [null, null, null], resets: [0n, 0n, 0n], ends: [] };
	const first = (count) => ({ class: "Exact", timestamps: timestamps.slice(0, count), starts: Array(count).fill(null), resets: Array(count).fill(0n), ends: [] });
	const low = -(2n ** 63n);
	const counter = { ...gauge, starts: [START - 1000n, null, null] };
	const bin = (count) => ({ count: count + 3n, sum: 12.5, positive: [[-3, count], [5, 2n]] });
	assert.deepEqual(read(index, golden), [
		{ ...gauge, scope: "tenant", metric: "load", kind: "GaugeFloat", labels: [moq, ["region", "__other__", false]], values: [12.5, -0.25, 12.75] },
		{ ...gauge, scope: "tenant-c", metric: "load", kind: "GaugeFloat", labels: [moq, ["region", "us-iad", false]], values: [0.1234567890123, -0, -1e-300] },
		{ ...gauge, scope: "tenant/a", metric: "depth", kind: "GaugeInt", labels: [moq, ["region", "us-iad", false]], values: [-(2n ** 63n), 0n, 2n ** 63n - 1n] },
		{ ...counter, scope: "tenant/a", class: "OverflowCatchAll", metric: "latency", kind: "CumulativeHistogram", labels: [moq, ["region", "eu", false]], values: [bin(1n), bin(2n), bin(3n)] },
		{ ...first(2), scope: "tenant/b", metric: "depth", kind: "GaugeIntRollup", labels: [moq, ["region", "us-iad", false]], values: [[-3n, 9n, 12n, 4n, 6n, START], [low, low, low * (2n ** 64n - 1n), 2n ** 64n - 1n, low, START + 7n]] },
		{ ...first(2), scope: "tenant/b", metric: "load", kind: "GaugeFloatRollup", labels: [moq, ["region", "us-iad", false]], values: [[-0.5, 2.5, 1.75, 3n, -0.25, START], [0.1, 1e300, 1e300, 2n, 0.1, START + 1000n]] },
		{ ...counter, scope: "tenant/b", metric: "requests", kind: "CumulativeInt", labels: [moq, ["region", "us-iad", false]], values: [5n, 0n, 2n ** 64n - 1n], resets: [0n, 0n, 2n], ends: [START + 3000n] },
		{ ...first(1), scope: "tenant/b", metric: "session.end", kind: "EventCount", labels: [moq, ["region", "eu", false]], values: [2n] },
		{ ...counter, scope: "tenant/b", class: "OverflowDetail", metric: "ratio", kind: "CounterFloat", labels: [moq, ["region", "__other__", true]], values: [0.1, 1e300, 0] },
	]);
	// A folded value isn't the literal text that it looks like.
	assert.deepEqual(select(index, "tenant", "Recursive", [["region", "__other__", true]]), [8]);
	assert.deepEqual(select(index, "tenant", "Recursive", [["region", "__other__", false]]), [0]);
	assert.deepEqual(select(index, "tenant", "Recursive", [["region", "us-iad", false], ["protocol", "moq", false]]), [2, 4, 5, 6]);
	assert.deepEqual(select(index, null, "Exact", []), [0, 1, 2, 3, 4, 5, 6, 7, 8]);
	assert.deepEqual(select(index, null, "Exact", [], START), []);

	assert.equal(own.Index.event_page_count(index), 1n);
	const near = (prefix, end_ms, kind = "Recursive") => {
		const chosen = own.Index.select_events(
			index,
			some("metrics_core_scope_ScopeSelector", selector(prefix, kind)),
			option(api.metrics_core.TimeRange.closed(START, end_ms)),
		);
		return own.Selection.count(result(chosen));
	};
	assert.deepEqual([near("tenant", START + 6n), near("tenant", START + 5n), near("tenant-c", START + 6n)], [1n, 0n, 0n]);
	const events = result(own.Index.events(index, 0n, lend(raw(index, 0, golden))));
	assert.equal(own.Events.len(events), 2n);
	const keys = [0n, 1n].map((at) => fields("EventKey", option(own.Events.key(events, at))));
	assert.deepEqual(keys.map((key) => [key.emitter, key.seq]), [[2n ** 64n - 1n, 1n], [2n ** 64n - 1n, 2n]]);
	const field = types.Tuple_u32_str.split(option(own.Events.field(events, 0n, 1n))).fields;
	assert.deepEqual([text(index, field._0), types.str.split(field._1)], ["track", "video"]);
});

api.arena(() => {
	const odd = 2 ** 52 + 1;
	const edge = 0.5 - 2 ** -54;
	const values = [odd, -odd, edge, -edge, 0.5, -0.5].map((x) => option(api.metrics_core.Finite.new(x)));
	const rounded = result(own.Values.rounded(types.Slice_metrics_core_number_Finite.make(values), 0));
	const units = fields("Values", rounded)._1;
	assert.deepEqual([...types.Vec_i64.split(units)], [BigInt(odd), -BigInt(odd), 0n, 0n, 1n, -1n]);
});

// Decode reference frames and match the same reference-checked encoder vector as Rust.
api.arena(() => {
	const fixture = (name) => fromHex(readFileSync(new URL(`./fixtures/${name}.hex`, import.meta.url), "utf8").trim());
	const batch = fixture("metrics_sdk_batch");
	batch[21]++;
	const encoder = own.ZstdEncoder.new();
	for (const [name, count] of [["batch", 1], ["wide-size", 1], ["medium", 2], ["multi-block", 1024]]) {
		const stored = fixture(`zstd/${name}`);
		const expected = new Uint8Array(Buffer.concat(Array(count).fill(batch)));
		const decoded = result(own.decompress(lend(stored), expected.length));
		assert.deepEqual(types.Vec_u8.split(decoded), expected);
		assert.equal(inner(own.decompress(lend(stored), expected.length + 1)).tag, "Err");
		const encoded = types.Vec_u8.split(result(own.ZstdEncoder.compress(encoder, lend(expected), 3))).slice();
		if (count === 1024) assert.deepEqual(encoded, fixture("zstd/encoded"));
		encoded[encoded.length - 1] ^= 1;
		assert.equal(inner(own.decompress(lend(encoded), expected.length)).tag, "Err");
	}
	assert.equal(inner(own.decompress(lend(fixture("zstd/stream")), batch.length)).tag, "Err");
	const wide = fixture("zstd/wide-size");
	wide[14] = 1; // The low 32 bits still match.
	assert.equal(inner(own.decompress(lend(wide), batch.length)).tag, "Err");
});

// A block that JavaScript builds and compresses.
api.arena(() => {
	const none = (type) => types[`Vec_metrics_block_model_${type}`].make([]);
	const meta = own.Meta.make({
		written: some("metrics_block_model_WriteSpan", null), resolution: own.Resolution.make("OneMinute", {}), codec: own.Codec.make("Zstd", {}), range: option(api.metrics_core.TimeRange.closed(START, START + 10n ** 9n)),
		cursor_spans: none("CursorSpan"), import_batch_hashes: none("BlockHash"), replaces: none("BlockHash"),
	});
	const builder = own.BlockBuilder.new(meta, 100);
	const timestamps = Array.from({ length: 600 }, (_, at) => START + 1000n * BigInt(at));
	const gauge = (at) => timestamps.map((_, n) => 20n - BigInt((n * at) % 7));
	for (const at of [3, 1, 2]) {
		const chunk = result(own.Chunk.new(own.SeriesKind.make("GaugeInt", {}), types.Vec_u64.make(timestamps), types.Vec_Option_u64.make([]), types.Vec_u64.make([]),
			own.Values.make("Signed", { _0: types.Vec_i64.make(gauge(at)) }), types.Vec_u64.make([]), some("metrics_block_chunk_Latest", null)));
		const series = own.Series.make({
			scope: scope(`fleet/${at}`), class: own.OverflowClass.make("Exact", {}), metric: string("depth"), labels: labels([["host", `é${at}`, false]]), chunk,
		});
		assert.equal(result(own.BlockBuilder.push_series(builder, series)), null);
	}
	const draft = result(own.BlockBuilder.build(builder));
	const encoder = own.ZstdEncoder.new();
	const compress = (bytes) => result(own.ZstdEncoder.compress(encoder, lend(types.Slice_u8.split(bytes)), 3));
	const pages = [0n, 1n, 2n].map((at) => compress(option(own.Draft.page(draft, at))));
	assert.equal(option(own.Draft.page(draft, 3n)), null);
	const sealed = result(own.Draft.seal_stored(draft, types.Vec_Vec_u8.make(pages)));
	const block = new Uint8Array(types.Vec_u8.split(fields("Block", sealed).bytes));
	const got = read(open(block, block.length), block);
	assert.deepEqual(got.map((it) => [it.scope, it.labels[0][1]]), [["fleet/1", "é1"], ["fleet/2", "é2"], ["fleet/3", "é3"]]);
	got.forEach((it, at) => {
		assert.deepEqual(it.timestamps, timestamps);
		assert.deepEqual(it.values, gauge(at + 1));
	});
	assert.ok(block.length < 1500, `${block.length} bytes for 1,800 samples`);
});

// The root has only what overflowed, and each selector finds its own.
api.arena(() => {
	const none = (type) => types[`Vec_metrics_block_model_${type}`].make([]);
	const start = () => own.BlockBuilder.new(own.Meta.make({
		written: some("metrics_block_model_WriteSpan", own.WriteSpan.make({ first: 1n, last: 1n })), resolution: own.Resolution.make("Raw", {}), codec: own.Codec.make("Raw", {}), range: option(api.metrics_core.TimeRange.closed(START, START + 10n)),
		cursor_spans: none("CursorSpan"), import_batch_hashes: none("BlockHash"), replaces: none("BlockHash"),
	}), 1);
	const push = (builder, text, folding) => {
		const chunk = result(own.Chunk.new(own.SeriesKind.make("GaugeInt", {}), types.Vec_u64.make([START]), types.Vec_Option_u64.make([]), types.Vec_u64.make([]),
			own.Values.make("Signed", { _0: types.Vec_i64.make([1n]) }), types.Vec_u64.make([]), some("metrics_block_chunk_Latest", null)));
		const series = own.Series.make({ scope: scope(text), class: own.OverflowClass.make(folding, {}), metric: string("load"), labels: labels([]), chunk });
		assert.equal(result(own.BlockBuilder.push_series(builder, series)), null);
	};
	const happen = (builder, text, run) => assert.equal(result(own.BlockBuilder.push_event(builder, own.Event.make({
		scope: parse(text), kind: string("log"), ts_ms: START, emitter: 1n, run, seq: 1n, labels: labels([]),
		fields: types.Vec_Tuple_String_String.make([]),
	}))), null);
	const duplicate = start();
	happen(duplicate, "a", 1n);
	happen(duplicate, "a", 1n);
	assert.deepEqual(result(own.BlockBuilder.build(duplicate)), { error: "NonCanonical" });
	const builder = start();
	push(builder, null, "OverflowDetail");
	push(builder, null, "OverflowCatchAll");
	const scopes = ["a", "a/b", "a/b/c", "a\\/b"];
	for (const text of scopes) {
		push(builder, text, "Exact");
		push(builder, text, "OverflowDetail");
		happen(builder, text, 1n);
	}
	assert.equal(result(own.BlockBuilder.push_quality(builder, scope(null), option(api.metrics_core.DataQuality.from_bits(1)))), null);
	const { bytes } = fields("Block", result(own.Draft.seal(result(own.BlockBuilder.build(builder)))));
	const block = new Uint8Array(types.Vec_u8.split(bytes));
	const index = open(block, block.length);
	const found = (prefix, kind) => select(index, prefix, kind, []).map((at) => {
		const info = fields("ChunkInfo", option(own.Index.chunk_info(index, BigInt(at))));
		return `${text(index, info.scope)} ${own.OverflowClass.split(info.class).tag}`;
	});
	const pages = (prefix, kind) => own.Selection.count(result(own.Index.select_events(index,
		some("metrics_core_scope_ScopeSelector", selector(prefix, kind)), api.metrics_core.TimeRange.live(0n))));
	assert.deepEqual(found(null, "Exact").slice(0, 2), [" OverflowDetail", " OverflowCatchAll"]);
	assert.equal(found(null, "Exact").length, 10);
	assert.deepEqual(found("a", "Exact"), ["a Exact"]);
	assert.deepEqual(found("a", "Direct"), ["a OverflowDetail", "a/b Exact"]);
	assert.deepEqual(found("a/b", "Recursive"), ["a/b Exact", "a/b OverflowDetail", "a/b/c Exact", "a/b/c OverflowDetail"]);
	assert.deepEqual(found("a/b", "Overflow"), ["a/b OverflowDetail"]);
	assert.deepEqual(found("a\\/b", "Exact"), ["a\\/b Exact"]);
	assert.deepEqual(["Exact", "Direct", "Recursive", "Overflow"].map((kind) => pages("a", kind)), [1n, 1n, 3n, 0n]);
	assert.equal(pages("a\\/b", "Recursive"), 1n);
	assert.equal(pages(null, "Exact"), 4n);

	const rootless = start();
	push(rootless, null, "Exact");
	assert.deepEqual(result(own.BlockBuilder.build(rootless)), { error: "Invalid" }, "the root has no exact series");
	const runless = start();
	happen(runless, "a", 0n);
	assert.deepEqual(result(own.BlockBuilder.build(runless)), { error: "Invalid" }, "an event has a run");
	for (const bad of ["", "a/.metrics", "a/", "a\\"]) assert.ok("error" in Object(parse(bad)), bad);
	assert.equal(option(api.metrics_core.TimeRange.closed(START, START)), null);
});

for (let at = 0; at < golden.length; at++) {
	api.arena(() => {
		assert.ok("error" in open(golden.slice(0, at), at), `cut at ${at}`);
		const flipped = golden.slice();
		flipped[at] ^= 0x41;
		assert.ok("error" in result(own.verify(lend(flipped))), `byte ${at}`);
	});
}

replay(api, "metrics_block", {
	golden: (input) => { assert.deepEqual(new Uint8Array(input), golden); return "ok"; },
	heap: (input) => String(own.Index.decoded_heap_bytes(open(input, input.length))),
	posting: (input) => select(open(input, input.length), null, "Exact", [["k", "v", false]]).join(","),
	block: (input) => `${own.hostile_case(lend(input))}`,
	page: ([page, ...bytes]) => {
		const index = open(golden, golden.length);
		const at = BigInt(page);
		if (at < own.Index.event_page_count(index)) {
			const events = result(own.Index.events(index, at, lend(Uint8Array.from(bytes))));
			if ("error" in Object(events)) return events.error;
			return Array.from({ length: Number(own.Events.len(events)) }, (_, it) => {
				const key = fields("EventKey", option(own.Events.key(events, BigInt(it))));
				return `${key.ts_ms} ${key.emitter} ${key.seq};`;
			}).join("");
		}
		const chunks = result(own.Index.chunks(index, at, lend(Uint8Array.from(bytes))));
		if ("error" in Object(chunks)) return chunks.error;
		return types.Vec_metrics_block_chunk_Chunk.split(chunks).map((chunk) => {
			const kind = own.SeriesKind.split(own.Chunk.kind(chunk)).tag;
			const timestamps = [...types.Slice_u64.split(own.Chunk.timestamps(chunk))];
			const values = timestamps.map((_, n) => {
				const at = BigInt(n);
				if (kind.endsWith("Histogram")) {
					const got = result(own.Chunk.histogram(chunk, at));
					return "error" in Object(got) ? got.error : api.metrics_sketch.ExpHistogram.count(option(got));
				}
				if (kind.endsWith("Rollup")) {
					const [name, type, amount] = kind === "GaugeIntRollup" ? ["int_rollup", "IntRollup", (it) => it] : ["real_rollup", "RealRollup", (it) => bits(number(it))];
					const { min, max, sum, count, last, last_ts_ms, written } = fields(type, option(own.Chunk[name](chunk, at)));
					return [amount(min), amount(max), amount(sum), count, amount(last), last_ts_ms, written].join(" ");
				}
				if (kind.endsWith("Float")) return bits(number(option(own.Chunk.real(chunk, at))));
				return option(kind === "GaugeInt" ? own.Chunk.signed(chunk, at) : own.Chunk.integer(chunk, at));
			});
			const ends = [...types.Slice_u64.split(own.Chunk.ends(chunk))];
			const resets = [...types.Slice_u64.split(own.Chunk.resets(chunk))];
			return `${kind} ${timestamps.join(",")} ${values.join(",")} ${ends.join(",")} ${resets.join(",")};`;
		}).join("");
	},
});
console.log("metrics_block wasm32 contract passed");
