import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { replay } from "./common/parity.mjs";
import { load } from "../.tmp/crates/metrics_compact/wasm32/index.mjs";

const START = 1_699_999_980_000n;
const MINUTE = 60_000n;
const FOREVER = 2n ** 64n - 1n;
const cases = readFileSync(new URL("../rattle/metrics_compact/mir/cases.txt", import.meta.url), "utf8")
	.trim().split("\n").map((line) => line.split(" "));

const api = await load();
const { metrics_compact: own, metrics_block: block, types } = api;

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
const tier = (name) => block.Resolution.make(name, {});

api.arena(() => {
	for (const [name, hex, answer] of cases) {
		assert.equal(own[name](lend(new Uint8Array(Buffer.from(hex, "hex")))), BigInt(answer), `${name} ${hex}`);
	}
	assert.deepEqual(result(own.Retention.new(0n, 7n, 6n, 8n)), { error: "Unordered" });
	assert.deepEqual(result(own.Limits.new(1, 8, 1n)), { error: "Invalid" });
	assert.equal(option(own.stamp(START + 1n, MINUTE)), START + MINUTE - 1n);
	assert.equal(option(own.stamp(FOREVER, MINUTE)), null);
});

/** A raw block of one counter, which rises by `rise` at `at`. */
const flushed = (cursor, at, rise, last = cursor, resolution = "Raw", end = MINUTE) => {
	const none = (type) => types[`Vec_metrics_block_model_${type}`].make([]);
	const span = block.CursorSpan.make({ ring_epoch: 7n, min_cursor: cursor, max_cursor: last });
	const meta = block.Meta.make({
		written: some("metrics_block_model_WriteSpan", resolution === "Raw" ? block.WriteSpan.make({ first: cursor, last }) : null),
		resolution: tier(resolution), codec: block.Codec.make("Raw", {}), range: option(api.metrics_core.TimeRange.closed(START, START + end)),
		cursor_spans: types.Vec_metrics_block_model_CursorSpan.make([span]), import_batch_hashes: none("BlockHash"), replaces: none("BlockHash"),
	});
	const builder = block.BlockBuilder.new(meta, 100);
	const chunk = result(block.Chunk.new(block.SeriesKind.make("CounterInt", {}), types.Vec_u64.make([START + at]),
		types.Vec_Option_u64.make([some("u64", null)]), types.Vec_u64.make([]), block.Values.make("Integers", { _0: types.Vec_u64.make([rise]) }),
		types.Vec_u64.make([]), some("metrics_block_chunk_Latest", null)));
	const series = block.Series.make({
		scope: some("metrics_core_scope_Scope", result(api.metrics_core.Scope.parse(lend(new TextEncoder().encode("a"))))), class: block.OverflowClass.make("Exact", {}), metric: string("requests"),
		labels: types.Vec_metrics_block_build_Label.make([]), chunk,
	});
	assert.equal(result(block.BlockBuilder.push_series(builder, series)), null);
	return sealed(result(block.BlockBuilder.build(builder)));
};
const sealed = (draft) => {
	const { bytes, hash } = block.Block.split(result(block.Draft.seal(draft))).fields;
	return { bytes: new Uint8Array(types.Vec_u8.split(bytes)), hash: block.BlockHash.split(hash).fields };
};
const open = ({ bytes }) => result(block.Index.open(lend(bytes), BigInt(bytes.length)));
const page = (index, at, { bytes }) => types.Slice_u8.split(result(block.Index.stored(index, at, lend(bytes)))).slice();

// JavaScript lists, reads and writes the blocks of a rollup.
api.arena(() => {
	const blocks = [flushed(1n, 5n, 1000n), flushed(2n, 5n, 0n), flushed(4n, 59_999n, 2n ** 60n)];
	const infos = blocks.map((it) => result(own.BlockInfo.of(open(it), block.BlockHash.make(it.hash), BigInt(it.bytes.length))));
	const catalog = result(own.Catalog.new(types.Vec_metrics_compact_catalog_BlockInfo.make(infos)));
	const limits = result(own.Limits.new(2, 8, 1n << 20n));
	assert.equal(option(result(own.Catalog.plan_rollup(catalog, limits, tier("OneMinute"), START + MINUTE - 1n))), null);
	const task = option(result(own.Catalog.plan_rollup(catalog, limits, tier("OneMinute"), START + MINUTE)));
	const job = result(own.Catalog.job(catalog, task));
	const places = [...types.Slice_usize.split(own.Job.blocks(job))];
	const inputs = places.map((at) => {
		const { high, low } = block.BlockHash.split(option(own.Catalog.hash(catalog, at))).fields;
		return blocks.find(({ hash }) => hash.high === high && hash.low === low);
	});
	assert.equal(new Set(inputs).size, 3);
	const shape = result(own.Shape.new(block.Codec.make("Raw", {}), 100, 100));
	const merger = result(own.Merger.new(job, types.Vec_metrics_block_index_Index.make(inputs.map(open)), shape));
	let count = 0;
	for (let wants = option(own.Merger.wants(merger)); wants !== null; wants = option(own.Merger.wants(merger))) {
		const { _0: input, _1: at } = types.Tuple_usize_usize.split(wants).fields;
		assert.equal(result(own.Merger.supply(merger, lend(page(open(inputs[Number(input)]), at, inputs[Number(input)])))), null);
		count++;
	}
	assert.equal(count, 3);
	const minutes = sealed(option(result(own.Merger.finish(merger))));
	const index = open(minutes);
	const [chunk] = types.Vec_metrics_block_chunk_Chunk.split(result(block.Index.chunks(index, 0n, lend(page(index, 0n, minutes)))));
	assert.deepEqual([...types.Slice_u64.split(block.Chunk.timestamps(chunk))], [START + MINUTE - 1n]);
	assert.equal(option(block.Chunk.integer(chunk, 0n)), 2n ** 60n + 1000n);
	const spans = [0n, 1n].map((at) => block.CursorSpan.split(option(block.Index.cursor_span(index, at))).fields);
	assert.deepEqual(spans.map((it) => [it.min_cursor, it.max_cursor]), [[1n, 2n], [4n, 4n]], "the gap stays");
});

// A block that the minutes have already gives nothing to write.
api.arena(() => {
	const raw = flushed(1n, 5n, 1000n);
	const info = (it) => result(own.BlockInfo.of(open(it), block.BlockHash.make(it.hash), BigInt(it.bytes.length)));
	const start = (blocks) => {
		const catalog = result(own.Catalog.new(types.Vec_metrics_compact_catalog_BlockInfo.make(blocks.map(info))));
		const place = blocks.findIndex((_, at) => {
			const { high, low } = block.BlockHash.split(option(own.Catalog.hash(catalog, BigInt(at)))).fields;
			return high === raw.hash.high && low === raw.hash.low;
		});
		const task = own.Task.make({ output: tier("OneMinute"), inputs: types.Vec_usize.make([BigInt(place)]) });
		const job = result(own.Catalog.job(catalog, task));
		const inputs = [...types.Slice_usize.split(own.Job.blocks(job))].map((at) => {
			const { high, low } = block.BlockHash.split(option(own.Catalog.hash(catalog, at))).fields;
			return blocks.find(({ hash }) => hash.high === high && hash.low === low);
		});
		const shape = result(own.Shape.new(block.Codec.make("Raw", {}), 100, 100));
		return result(own.Merger.new(job, types.Vec_metrics_block_index_Index.make(inputs.map(open)), shape));
	};
	const merger = start([raw]);
	assert.equal(result(own.Merger.supply(merger, lend(page(open(raw), 0n, raw)))), null);
	const minutes = sealed(option(result(own.Merger.finish(merger))));
	const again = start([raw, minutes]);
	assert.equal(option(own.Merger.wants(again)), null);
	assert.equal(option(result(own.Merger.finish(again))), null);
});

api.arena(() => {
	const samples = own.Samples.new(block.SeriesKind.make("GaugeInt", {}));
	const push = (start, resets) => result(own.Samples.push(samples, 10n, some("u64", start), resets, own.RawSample.make("Signed", { _0: 7n, _1: 10n })));
	assert.deepEqual(push(11n, 0n), { error: "Invalid" });
	assert.deepEqual(push(null, 1n), { error: "Invalid" });
	assert.equal(own.Samples.is_empty(samples), true);
	assert.equal(push(null, 0n), null);
	assert.equal(result(own.Samples.end(samples, 12n)), null);
	const [chunk, exact] = api.split(result(own.Samples.chunk(samples, some("metrics_block_chunk_Latest", null)))).fields;
	assert.equal(exact, true);
	assert.equal(option(block.Chunk.signed(option(chunk), 0n)), 7n);
});

api.arena(() => {
	const entries = (specs) => types.Vec_metrics_compact_catalog_BlockInfo.make(specs.map(([resolution, first, last, end]) => {
		const it = flushed(first, 5n, 1n, last, resolution, end);
		return result(own.BlockInfo.of(open(it), block.BlockHash.make(it.hash), 30n));
	}));
	const plan = (spans, fanout, bytes) => {
		const catalog = result(own.Catalog.new(entries(spans.map(([a, b], at) => ["OneHour", a, b, BigInt(100 + at)]))));
		const limits = result(own.Limits.new(fanout, 8, bytes));
		return types.Vec_metrics_compact_plan_Task.split(result(own.Catalog.plan_merges(catalog, limits)))
			.map((task) => [...types.Vec_usize.split(own.Task.split(task).fields.inputs)]);
	};
	assert.deepEqual(plan([[1n, 1n], [2n, 2n], [3n, 3n]], 4, 80n), [[0n, 1n]]);
	assert.deepEqual(plan([[1n, 4n], [3n, 6n], [7n, 8n]], 2, 100n), [[0n, 2n]]);
	const blocks = entries([
		["Raw", 1n, 3n, 10n], ["OneMinute", 1n, 2n, 11n], ["OneHour", 1n, 2n, 12n],
		["OneMinute", 5n, 7n, 13n], ["OneHour", 5n, 6n, 14n], ["Raw", 20n, 21n, 20n], ["OneMinute", 20n, 21n, 21n],
	]);
	const policy = own.Policy.new(result(own.Retention.new(0n, 5n, 10n, FOREVER)));
	const gone = result(own.prune_listed(blocks, policy, START + 23n, own.BlockSet.new()));
	assert.deepEqual([...types.Vec_usize.split(gone)], [0n, 1n, 3n]);
	// The covered subset has two exact copies. Only one goes into the late rollup alongside the new input.
	const catalog = result(own.Catalog.new(entries([
		["Raw", 1n, 2n, 10n], ["Raw", 1n, 2n, 11n], ["Raw", 1n, 3n, 12n], ["OneMinute", 1n, 2n, 13n], ["Raw", 4n, 4n, 14n],
	])));
	const limits = result(own.Limits.new(2, 8, 100n));
	const task = option(result(own.Catalog.plan_rollup(catalog, limits, tier("OneMinute"), FOREVER)));
	const job = result(own.Catalog.job(catalog, task));
	assert.deepEqual([...types.Slice_usize.split(own.Job.blocks(job))], [4n, 0n]);
});

replay(api, "metrics_compact", {
	swapped: (input) => `${own.swapped_case(lend(input))}`,
	conserved: (input) => `${own.conserved_case(lend(input))}`,
});

console.log("metrics_compact wasm32 contract passed");
