import assert from "node:assert/strict";
import { load } from "../.tmp/crates/metrics_store/wasm32/index.mjs";
import { replay } from "./common/parity.mjs";

const api = await load();
const { metrics_store: own, metrics_block: block, metrics_core: core, metrics_query: query, metrics_sketch: sketch, types } = api;
const encoder = new TextEncoder();
const SECOND = 1000n;

/** Calls with every string copied in. */
const call = (run, ...args) => run(...args.map((value) => (typeof value === "string" ? api.copy(encoder.encode(value)) : value)));
/** What an `Option` or `Result` has, or nothing. */
const inner = (value) => {
	const { tag, fields } = api.split(value);
	if (tag === "Some" || tag === "Ok") return fields[0];
	return tag === "None" ? null : assert.fail(api.split(fields[0]).tag);
};
const text = (value) => {
	const got = inner(value);
	return got === null ? null : types.str.split(got);
};

api.arena(() => {
	const input = api.copy(new Uint8Array());
	assert.equal(inner(own.batch_case(536n, 6n)), true);
	for (const name of ["durability_case", "historical_case", "cold_case", "cache_case", "query_case", "lease_case"]) {
		assert.equal(own[name](input), true, name);
	}
});

api.arena(() => {
	const dedup = own.DedupCheckpoint;
	const count = 10_000n;
	const table = inner(dedup.new(1n, count, 17n));
	for (let i = 0n; i < count; i++) {
		inner(dedup.remember_request(table, i, count - i));
		assert.equal(dedup.request_known(table, i, 0n), true);
		dedup.tick(table, 0n);
	}
	assert.equal(dedup.has_request_room(table, 0n), false);
	inner(dedup.remember_request(table, count - 1n, count));
	assert.equal(dedup.has_request_room(table, 1n), false);
	assert.equal(dedup.has_request_room(table, 2n), true);
	const saved = new Uint8Array(types.Vec_u8.split(inner(dedup.encode(table))));
	const restored = inner(dedup.decode(api.copy(saved), 1n, count));
	dedup.tick(restored, 2n);
	assert.equal(dedup.request_known(restored, count - 2n, 0n), false);
	assert.equal(dedup.request_known(restored, count - 1n, 0n), true);
	assert.equal(dedup.forgotten_watermark_ms(restored), 17n);
});

api.arena(() => {
	const cache = inner(own.BlockCache.new(30n));
	const put = (key, size) => inner(call(own.BlockCache.insert, cache, key, api.copy(new Uint8Array(size)), 0n));
	for (const key of ["cached-a", "cached-b", "cached-c"]) assert.equal(put(key, 2), true);
	assert.notEqual(inner(call(own.BlockCache.get, cache, "cached-a")), null);
	assert.equal(put("cached-d", 4), true);
	assert.equal(own.BlockCache.used_bytes(cache), 22n);
	for (const key of ["cached-b", "cached-c"]) assert.equal(api.split(call(own.BlockCache.get, cache, key)).tag, "Err");
	assert.equal(put("cached-a", 23), false);
	assert.notEqual(inner(call(own.BlockCache.get, cache, "cached-a")), null);
	for (const last of [true, false]) {
		const partial = api.copy(Uint8Array.of(1, 0, 0, 0, 254, 255, 0, 0, 0));
		const result = own.scan_segment(partial, last);
		if (last) assert.equal(inner(result), 0n);
		else assert.equal(api.split(result).tag, "Err");
	}
});

const RESOLUTIONS = ["Raw", "OneMinute", "OneHour"];
const CLASSES = ["Exact", "OverflowDetail", "OverflowCatchAll"];
const KINDS = ["CounterInt", "CounterFloat", "CumulativeInt", "CumulativeFloat", "GaugeInt", "GaugeFloat", "Histogram", "CumulativeHistogram", "GaugeIntRollup", "GaugeFloatRollup", "EventCount"];
const place = (all, value) => {
	const at = all.indexOf(api.split(value).tag);
	assert.notEqual(at, -1);
	return at;
};
const none = (type) => types[type].make("None", {});
const some = (type, value) => types[type].make("Some", { _0: value });
const range = (count) => Array.from({ length: Number(count) }, (_, at) => at);

/** The questions of `host_plan` in `range.rs`. */
function plan(ask) {
	const metric = (name, rate, aggregate) => query.QueryKind.make("Metrics", {
		name: types.String.make(name),
		rate: query.RateOp.make(...rate),
		aggregate: query.AggregateOp.make(aggregate, {}),
		group_by: types.Vec_metrics_query_ast_GroupKey.make([]),
		topk: none("Option_metrics_query_ast_TopKSpec"),
	});
	const events = (kind, rollup) => query.QueryKind.make("Events", { kind, rollup });
	const increase = ["Increase", { window_ms: SECOND }];
	const count = () => query.EventRollup.make("Count", { group_by: types.Vec_metrics_query_ast_GroupKey.make([]) });
	const kind = [
		() => metric("requests", increase, "Sum"),
		() => events(none("Option_String"), none("Option_metrics_query_ast_EventRollup")),
		() => events(some("Option_String", types.String.make("start")), some("Option_metrics_query_ast_EventRollup", count())),
		() => metric("load", ["Raw", {}], "Max"),
		() => metric("shape", increase, "Count"),
	][ask]();
	const selector = inner(call(core.ScopeSelector.new, core.ScopeKind.make("Recursive", {}), "a"));
	const staleness_ms = ask === 1 ? 30n * SECOND : 300n * SECOND;
	const window = query.WindowSpec.make({ every_ms: SECOND, staleness_ms });
	const made = inner(query.Plan.new(selector, kind, types.Vec_metrics_query_ast_LabelPredicate.make([]), window));
	return inner(own.authorize_plan(made, core.Grant.root()));
}

/** The limits of `small` in `world.rs`. */
function config() {
	const { fields } = own.StoreConfig.split(own.StoreConfig.new(own.DurabilityMode.make("DurableFrameLog", {})));
	return own.StoreConfig.make({
		...fields, max_ring_bytes: 4n << 20n, max_series: 64, max_series_per_scope: 32, max_children_per_prefix: 16,
		max_points_per_series: 1100, max_events_per_scope: 1100, max_emitters: 4, max_requests: 4,
	});
}

/** Stores a flush whose pages stay as they are. */
function flush(engine, objects, now) {
	assert.equal(inner(own.Engine.seal(engine, now)), true);
	for (;;) {
		const page = inner(own.Engine.page(engine));
		if (page === null) break;
		inner(own.Engine.supply(engine, types.Vec_u8.make(types.Slice_u8.split(page).slice())));
	}
	inner(own.Engine.close(engine));
	for (const at of range(own.Engine.flush_block_count(engine))) {
		objects.set(text(own.Engine.flush_key(engine, BigInt(at))), types.Slice_u8.split(inner(own.Engine.flush_bytes(engine, BigInt(at)))).slice());
	}
	const checkpoint = types.Slice_u8.split(inner(own.Engine.flush_checkpoint(engine))).slice();
	inner(own.Engine.commit(engine));
	return checkpoint;
}

/** Gives a reader all that it wants, and takes its history. */
function history(engine, objects, id) {
	const it = () => api.duplicate(id);
	const cache = inner(own.BlockCache.new(1n << 20n));
	let charged = 0n;
	for (const at of [0n, 1n]) {
		const prefix = text(own.Engine.list_prefix(engine, it(), at));
		for (const name of [...objects.keys()].sort()) if (name.startsWith(prefix)) inner(call(own.Engine.offer, engine, it(), name));
	}
	inner(own.Engine.offered(engine, it()));
	do {
		for (let name; (name = text(own.Engine.wants_block(engine, it()))) !== null; ) {
			const bytes = objects.get(name);
			const total = BigInt(bytes.length);
			const need = inner(call(own.tail_bytes, name, api.copy(bytes.slice(-40)), total));
			assert.equal(inner(call(own.BlockCache.insert_tail, cache, name, api.copy(bytes.slice(-Number(need))), total)), true);
			assert.equal(call(own.BlockCache.has_block, cache, name), false);
			assert.equal(call(own.BlockCache.has_directory, cache, name), true);
			assert.equal(inner(call(own.BlockCache.insert_block, cache, name, api.copy(bytes))), true);
			assert.equal(call(own.BlockCache.has_block, cache, name), true);
			const index = inner(block.Index.open(api.copy(bytes), BigInt(bytes.length)));
			charged += BigInt(encoder.encode(name).length + bytes.length) + block.Index.decoded_heap_bytes(index);
			assert.equal(own.BlockCache.used_bytes(cache), charged);
			inner(own.Engine.add_cached(engine, it(), cache));
		}
	} while (!inner(own.Engine.plan_reads(engine, it())));
	for (let name; (name = text(own.Engine.wants_page_of(engine, it()))) !== null; ) {
		const page = inner(own.Engine.wants_page(engine, it()));
		const { at, offset, stored_len } = own.PageSpan.split(api.duplicate(page)).fields;
		const stored = inner(call(own.BlockCache.stored, cache, name, at));
		inner(own.PageSpan.check(page, api.copy(objects.get(name).slice(Number(offset), Number(offset) + stored_len))));
		inner(own.Engine.supply_page(engine, it(), api.copy(types.Slice_u8.split(stored).slice())));
	}
	return inner(own.Engine.take_history(engine, it()));
}

/** A frame as `written` in `range.rs` has it. */
function written(frame) {
	const of = own.RangeFrame;
	const meta = own.RangeMeta.split(of.meta(frame)).fields;
	const out = [`${meta.sequence} ${place(RESOLUTIONS, meta.resolution)} ${meta.handoff_ms} ${meta.after} ${meta.until}`];
	for (const series of range(of.series_count(frame))) {
		let line = `${text(of.series_scope(frame, series))} ${place(CLASSES, inner(of.series_class(frame, series)))} ${text(of.series_metric(frame, series))} ${place(KINDS, inner(of.series_kind(frame, series)))}`;
		for (const label of range(inner(of.series_label_count(frame, series)))) {
			line += ` ${text(of.series_label_key(frame, series, label))}=${text(of.series_label_value(frame, series, label))}${inner(of.series_label_folded(frame, series, label)) ? "*" : ""}`;
		}
		for (const at of range(inner(of.point_count(frame, series)))) {
			const point = own.RangePoint.split(inner(of.point(frame, series, at))).fields;
			const histogram = inner(of.point_histogram(frame, series, at));
			const shape = inner(histogram);
			const value = inner(of.point_integer(frame, series, at)) ?? inner(of.point_signed(frame, series, at)) ?? sketch.ExpHistogram.count(shape);
			line += ` ${point.ts_ms}:${point.reset_count}:${value}`;
		}
		out.push(line);
	}
	for (const at of range(of.event_count(frame))) {
		const parts = [text(of.event_scope(frame, at)), text(of.event_kind(frame, at)), inner(of.event_ts_ms(frame, at)), inner(of.event_emitter_id(frame, at)), inner(of.event_run_id(frame, at)), inner(of.event_seq(frame, at))];
		out.push(`${parts.join(" ")} ${text(of.event_field_key(frame, at, 0))}=${text(of.event_field_value(frame, at, 0))}`);
	}
	for (const at of range(of.quality_count(frame))) out.push(`${text(of.quality_scope(frame, at))} ${core.DataQuality.bits(inner(of.quality_at(frame, at)))}`);
	return out.join("\n");
}

/** Does what a script of `a_host_in_a_browser_reads_the_same` says, over blocks, the ring and the live tail. */
function reads(script) {
	const view = new DataView(script.buffer, script.byteOffset, script.length);
	const objects = new Map();
	const [answers, ids] = [[], []];
	let [engine, source] = [null, null];
	let previous, checkpoint;
	for (let at = 0; at < script.length; ) {
		const [what, now, length] = [script[at], view.getBigUint64(at + 1, true), view.getUint32(at + 9, true)];
		const bytes = script.slice(at + 13, at + 13 + length);
		at += 13 + length;
		if (what === 0) {
			source = bytes;
			engine = inner(own.Engine.new(config(), 1n, 2n, now));
		} else if (what === 1) {
			if (checkpoint) {
				const restored = inner(own.Engine.new(config(), 3n, 4n, now));
				inner(own.Engine.restore(restored, api.copy(checkpoint)));
				own.Engine.advance_clock(restored, now);
				const mixed = inner(own.Envelope.new(api.copy(source)));
				for (const frame of [previous, bytes]) inner(own.Envelope.push_frame(mixed, api.copy(frame)));
				inner(own.Engine.admit(restored, now, mixed));
				inner(own.Engine.apply(restored, now, mixed));
				assert.equal(api.split(own.Engine.admit(restored, now, mixed)).tag, "Err");
				checkpoint = null;
			}
			const first = !previous;
			previous = bytes;
			const envelope = inner(own.Envelope.new(api.copy(source)));
			inner(own.Envelope.push_frame(envelope, api.copy(bytes)));
			inner(own.Engine.admit(engine, now, envelope));
			inner(own.Engine.apply(engine, now, envelope));
			if (first) {
				// The script starts with an unflushed batch at most 400 seconds old.
				const older = inner(core.TimeRange.closed(now - 600n * SECOND, now - 500n * SECOND));
				const id = inner(own.Engine.open_query(engine, plan(0), older, own.CompactConfig.new(), now));
				const frame = history(engine, objects, id);
				assert.equal(own.RangeFrame.series_count(frame), 0);
				assert.equal(own.RangeFrame.quality_count(frame), 0);
				assert.equal(own.RangeMeta.split(own.RangeFrame.meta(frame)).fields.until > 0n, true);
			}
		} else if (what === 2) {
			checkpoint = flush(engine, objects, now);
		} else if (what === 3) {
			const from = new DataView(bytes.buffer).getBigUint64(0, true);
			for (let ask = 0; ask < 5; ask++) {
				const id = inner(own.Engine.follow(engine, plan(ask), core.TimeRange.live(from), own.CompactConfig.new(), now));
				answers.push(written(history(engine, objects, id)));
				ids.push(id);
			}
		} else {
			for (const id of ids) {
				const frame = inner(inner(own.Engine.poll(engine, api.duplicate(id), now)));
				answers.push(frame === null ? "nothing" : written(frame));
			}
			assert.equal(Number(own.Engine.reader_count(engine)), 5);
			for (const id of ids) assert.equal(own.Engine.cancel(engine, id), true);
			assert.equal(Number(own.Engine.lease_count(engine)), 0);
		}
	}
	return answers.join("\n");
}
replay(api, "metrics_store", { reads });
console.log("metrics_store wasm32 contract passed");
