import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load } from "../.tmp/crates/metrics_wire/wasm32/index.mjs";
import { hex, replay } from "./common/parity.mjs";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8").trim();
const golden = new Uint8Array(Buffer.from(read("metrics_wire.hex"), "hex"));
const runId = 0x00112233445566778899aabbccddeeffn;
const encoder = new TextEncoder();

/** The calls of one package, with text and bytes lent for each call and results as plain JavaScript. */
function wire(api) {
	const { types, metrics_wire: own } = api;
	const some = (type, value) => types[`Option_${type}`].make(...(value === null ? ["None", {}] : ["Some", { _0: value }]));
	const lend = (value) => {
		if (typeof value === "string") return api.copy(encoder.encode(value));
		return value instanceof Uint8Array ? api.copy(value) : value;
	};
	const call = (run, ...args) => {
		try {
			return run(...args.map(lend));
		} finally {
			api.end();
		}
	};
	const error = (value) => ({ error: own.WireError.split(value).tag });
	const result = (type, value) => {
		const { tag, fields } = types[`Result_${type}_metrics_wire_model_WireError`].split(value);
		return tag === "Ok" ? fields._0 : error(fields._0);
	};
	const option = (type, value) => {
		const { tag, fields } = types[`Option_${type}`].split(value);
		return tag === "Some" ? fields._0 : null;
	};
	const text = (value) => {
		const lent = option("str", value);
		return lent === null ? null : types.str.split(lent);
	};
	const number = (value, nonNegative = false) => {
		const got = (nonNegative ? api.metrics_core.NonNegativeFinite : api.metrics_core.Finite).get(value);
		value[Symbol.dispose]();
		return got;
	};
	const tagged = (type, value) => {
		if (value === null) return null;
		const { tag, fields } = own[type].split(value);
		return [tag, tag === "Float" ? number(fields._0, type === "CounterValue") : fields._0];
	};
	const range = (count) => Array.from({ length: count }, (_, index) => index);
	const run = (value) => {
		const got = option("metrics_sketch_exp_BucketRun", value);
		return got === null ? null : { ...api.metrics_sketch.BucketRun.split(got).fields };
	};

	const w = {
		finite: (value) => option("metrics_core_number_Finite", api.metrics_core.Finite.new(value)),
		start: (value) => own.Temporality.make("Cumulative", { start_ms: some("u64", value) }),
		delta: (window_ms) => own.Temporality.make("Delta", { window_ms }),
		counter: (tag, value) => ({ tag: "Counter", counterTag: tag, value: own.SampleValue.make("Counter", { _0: own.CounterValue.make(tag, { _0: tag === "Float" ? option("metrics_core_number_NonNegativeFinite", api.metrics_core.NonNegativeFinite.new(Math.abs(value))) : value }) }) }),
		gauge: (tag, value) => ({ tag: "Gauge", gaugeTag: tag, value: own.SampleValue.make("Gauge", { _0: own.GaugeValue.make(tag, { _0: value }) }) }),
		histogramValue: (value) => ({ tag: "Histogram", value: own.SampleValue.make("Histogram", { _0: value }) }),
		ended: () => ({ tag: "EndOfSeries", value: own.SampleValue.make("EndOfSeries", {}) }),
		insert: (labels, key, value) => result("unit", call(own.Labels.insert, labels, key, value)),
		labels: (pairs) => {
			const labels = own.Labels.empty();
			for (const [key, value] of pairs) assert.equal(w.insert(labels, key, value), null);
			return labels;
		},
		histogram: (scale, cap, threshold, zeros, sum, extrema, positive, negative) => {
			const { Scale, BucketLimit, Bounds, BucketRun, ExpHistogram } = api.metrics_sketch;
			const ok = (type, value) => {
				const { tag, fields } = types[`Result_metrics_sketch_${type}_metrics_sketch_mapping_SketchError`].split(value);
				assert.equal(tag, "Ok");
				return fields._0;
			};
			const slice = (runs) => types.Slice_metrics_sketch_exp_BucketRun.make(runs.map(([offset, count]) => BucketRun.make({ offset, count })));
			const total = [...positive, ...negative].reduce((n, [, count]) => n + count, zeros);
			const bounds = extrema === null ? null : ok("exp_Bounds", Bounds.new(...extrema.map(w.finite)));
			const made = ExpHistogram.from_runs(ok("mapping_Scale", Scale.new(scale)), ok("mapping_BucketLimit", BucketLimit.new(cap)),
				option("metrics_core_number_NonNegativeFinite", api.metrics_core.NonNegativeFinite.new(threshold)), zeros,
				slice(positive), slice(negative), total, w.finite(sum), some("metrics_sketch_exp_Bounds", bounds));
			return ok("exp_ExpHistogram", made);
		},
		sample: (at, scope, name, labels, temporality, descriptor) => {
			const { tag: valueTag, counterTag, gaugeTag, value } = descriptor;
			const { tag: timeTag, fields: timeFields } = own.Temporality.split(temporality);
			let kind;
			let start = some("u64", null);
			if (valueTag === "Counter") {
				if (timeTag === "Delta") {
					kind = own.SeriesKind.make(counterTag === "Integer" ? "DeltaCounterInt" : "DeltaCounterFloat", { window_ms: timeFields.window_ms });
				} else {
					kind = own.SeriesKind.make(counterTag === "Integer" ? "CumulativeCounterInt" : "CumulativeCounterFloat", {});
					start = some("u64", option("u64", timeFields.start_ms));
				}
			} else if (valueTag === "Histogram") {
				if (timeTag === "Delta") kind = own.SeriesKind.make("DeltaHistogram", { window_ms: timeFields.window_ms });
				else {
					kind = own.SeriesKind.make("CumulativeHistogram", {});
					start = some("u64", option("u64", timeFields.start_ms));
				}
			} else if (valueTag === "Gauge") {
				kind = own.SeriesKind.make(gaugeTag === "Integer" ? "GaugeInt" : "GaugeFloat", {});
			} else {
				kind = own.SeriesKind.make("UntypedEndOfSeries", {});
			}
			return result("metrics_wire_model_MetricSample", call(own.MetricSample.new_typed, at, scope, name, labels, kind, start, value));
		},
		untyped: (at, scope, name, labels, temporality, { value }) =>
			result("metrics_wire_model_MetricSample", call(own.MetricSample.new, at, scope, name, labels, temporality, value)),
		event: (...args) => result("metrics_wire_model_Event", call(own.Event.new, ...args)),
		field: (event, key, value) => result("unit", call(own.Event.push_field, event, key, value)),
		batch: (runId, batchId) => {
			const made = result("metrics_wire_model_RunId", call(own.RunId.new, runId));
			return call(own.Batch.new, made, batchId);
		},
		pushSample: (batch, sample) => result("unit", own.Batch.push_sample(batch, sample)),
		pushSeries: (batch, sample) => result("u32", own.Batch.push_series(batch, sample)),
		pushPoint: (batch, index, at, start, point) => result("unit", own.Batch.push_point(batch, index, at, some("u64", start), point.value)),
		pushEvent: (batch, event) => result("unit", own.Batch.push_event(batch, event)),
		encode: (batch) => {
			const bytes = result("Vec_u8", own.Batch.encode(batch));
			return "error" in bytes ? bytes : types.Vec_u8.split(bytes);
		},
		decode: (bytes) => result("metrics_wire_batch_Batch", call(own.Batch.decode, bytes)),
		recorded: (name, bytes) => call(own[name], bytes),
		/** All that a batch says, read by index. */
		dump: (batch) => {
			const b = own.Batch;
			const temporality = (index) => {
				const got = option("metrics_wire_model_Temporality", b.sample_temporality(batch, index));
				if (got === null) return null;
				const { tag, fields } = own.Temporality.split(got);
				return [tag, tag === "Delta" ? fields.window_ms : option("u64", fields.start_ms)];
			};
			const bound = (value) => {
				const got = option("metrics_core_number_Finite", value);
				return got === null ? null : number(got);
			};
			const histogram = (index) => {
				const got = option("metrics_wire_batch_HistogramSummary", b.sample_histogram(batch, index));
				if (got === null) return null;
				const { fields } = own.HistogramSummary.split(got);
				return {
					scale: fields.scale, max_buckets: fields.max_buckets,
					zero_threshold: number(fields.zero_threshold),
					zero_count: fields.zero_count,
					count: fields.count,
					sum: number(fields.sum),
					min: bound(fields.min),
					max: bound(fields.max),
					positive: range(fields.positive_runs).map((at) => run(b.sample_positive_run(batch, index, at))),
					negative: range(fields.negative_runs).map((at) => run(b.sample_negative_run(batch, index, at))),
				};
			};
			return {
				run_id: b.run_id(batch),
				batch_id: b.batch_id(batch),
				groups: range(b.group_count(batch)).map((i) => option("u32", b.group_size(batch, i))),
				samples: range(b.sample_count(batch)).map((index) => ({
					at: option("u64", b.sample_timestamp_ms(batch, index)),
					scope: text(b.sample_scope(batch, index)),
					name: text(b.sample_name(batch, index)),
					labels: range(option("u32", b.sample_label_count(batch, index))).map((at) => [
						text(b.sample_label_key(batch, index, at)),
						text(b.sample_label_value(batch, index, at)),
					]),
					temporality: temporality(index),
					kind: own.SampleKind.split(option("metrics_wire_batch_SampleKind", b.sample_kind(batch, index))).tag,
					counter: tagged("CounterValue", option("metrics_wire_model_CounterValue", b.sample_counter(batch, index))),
					gauge: tagged("GaugeValue", option("metrics_wire_model_GaugeValue", b.sample_gauge(batch, index))),
					histogram: histogram(index),
				})),
				events: range(b.event_count(batch)).map((index) => ({
					seq: option("u64", b.event_seq(batch, index)),
					at: option("u64", b.event_timestamp_ms(batch, index)),
					scope: text(b.event_scope(batch, index)),
					kind: text(b.event_kind(batch, index)),
					labels: range(option("u32", b.event_label_count(batch, index))).map((at) => [
						text(b.event_label_key(batch, index, at)),
						text(b.event_label_value(batch, index, at)),
					]),
					fields: range(option("u32", b.event_field_count(batch, index))).map((at) => [
						text(b.event_field_key(batch, index, at)),
						text(b.event_field_value(batch, index, at)),
					]),
				})),
			};
		},
		missing: (batch) => [
			text(own.Batch.sample_name(batch, 7)),
			text(own.Batch.sample_label_key(batch, 0, 2)),
			text(own.Batch.event_field_value(batch, 0, 2)),
			run(own.Batch.sample_positive_run(batch, 5, 2)),
			option("metrics_wire_batch_SampleKind", own.Batch.sample_kind(batch, 0xffffffff)),
		],
	};
	return w;
}

const scope = "tenant/service";
const labels = [["method", "GET"], ["status", "200"]];

function build(w) {
	const batch = w.batch(runId, 77n);
	const push = (at, name, temporality, value) => {
		const sample = w.sample(at, scope, name, w.labels(labels.toReversed()), temporality, value);
		assert.equal(w.pushSample(batch, sample), null);
	};
	push(100n, "requests", w.start(50n), w.counter("Integer", 9007199254740993n));
	push(101n, "requests", w.start(50n), w.counter("Integer", 9007199254740994n));
	push(103n, "ratio", w.delta(5n), w.counter("Float", 1.5));
	push(102n, "temperature", w.start(null), w.gauge("Integer", -(2n ** 63n)));
	push(104n, "load", w.start(null), w.gauge("Float", w.finite(-0)));
	const histogram = w.histogram(2, 37, 0.25, 3n, 12.5, [-0.3125, Number.MAX_VALUE], [[-8, 1n], [4095, 2n]], [[-7, 4n]]);
	push(105n, "latency", w.delta(5n), w.histogramValue(histogram));
	push(106n, "ended", w.start(null), w.ended());
	const event = w.event(42n, 107n, scope, "ready", w.labels([["region", "eu"]]));
	assert.equal(w.field(event, "outcome", "ok"), null);
	assert.equal(w.field(event, "detail", ""), null);
	assert.deepEqual(w.field(event, "detail", "duplicate"), { error: "NonCanonical" });
	assert.deepEqual(w.field(event, "bad", "line\nfeed"), { error: "Invalid" });
	assert.equal(w.pushEvent(batch, event), null);
	return batch;
}

const sample = (at, name, temporality, kind, value) => ({
	at, scope, name, labels, temporality, kind, counter: null, gauge: null, histogram: null, ...value,
});
const expected = {
	run_id: runId,
	batch_id: 77n,
	groups: [2, 1, 1, 1, 1, 1],
	samples: [
		sample(100n, "requests", ["Cumulative", 50n], "Counter", { counter: ["Integer", 9007199254740993n] }),
		sample(101n, "requests", ["Cumulative", 50n], "Counter", { counter: ["Integer", 9007199254740994n] }),
		sample(103n, "ratio", ["Delta", 5n], "Counter", { counter: ["Float", 1.5] }),
		sample(102n, "temperature", null, "Gauge", { gauge: ["Integer", -(2n ** 63n)] }),
		sample(104n, "load", null, "Gauge", { gauge: ["Float", -0] }),
		sample(105n, "latency", ["Delta", 5n], "Histogram", {
			histogram: {
				scale: 2, max_buckets: 37, zero_threshold: 0.25, zero_count: 3n, count: 10n, sum: 12.5, min: -0.3125, max: Number.MAX_VALUE,
				positive: [{ offset: -8, count: 1n }, { offset: 4095, count: 2n }],
				negative: [{ offset: -7, count: 4n }],
			},
		}),
		sample(106n, "ended", null, "EndOfSeries", {}),
	],
	events: [{
		seq: 42n, at: 107n, scope, kind: "ready", labels: [["region", "eu"]], fields: [["detail", ""], ["outcome", "ok"]],
	}],
};

/** The digest of `seeded` frames that `metrics_wire.rs` also has to write. */
const CORPUS_DIGEST = 0x6a987b8bc3722535n;
const SHARED_BATCHES = 64;
const MAX = 2n ** 64n - 1n;
const u64 = (value) => BigInt.asUintN(64, value);

/** Valid batches from a seed. `Seeded` in `metrics_wire.rs` makes the same draws in the same order. */
function* seeded(w) {
	let state = 0x9e3779b97f4a7c15n;
	let bits = 0n;
	const next = () => {
		state ^= state >> 12n;
		state ^= u64(state << 25n);
		state ^= state >> 27n;
		return u64(state * 0x2545f4914f6cdd1dn);
	};
	const pick = (below) => next() % BigInt(below);
	const view = new DataView(new ArrayBuffer(8));
	const float = () => {
		switch (pick(8)) {
			case 0n: bits = 0n; break;
			case 1n: bits = 1n << 63n; break;
			case 2n: bits ^= 1n << pick(52); break;
			case 3n: bits ^= 0xffn << 20n; break;
			case 4n: bits ^= 3n << 30n; break;
			case 5n: break;
			case 6n: bits = next(); break;
			default: bits = 1n;
		}
		if (((bits >> 52n) & 0x7ffn) === 0x7ffn) bits ^= 1n << 62n;
		view.setBigUint64(0, bits);
		return view.getFloat64(0);
	};
	const time = (last) => {
		switch (pick(8)) {
			case 0n: return 0n;
			case 1n: return MAX;
			case 2n: return next();
			case 3n:
			case 4n: return last;
			case 5n: return u64(last - pick(1000));
			default: return u64(last + pick(1000));
		}
	};
	const drawLabels = () => w.labels(["a", "b", "c"].slice(0, Number(pick(4))).map((key) => [key, `v${pick(10)}`]));
	const runs = (scale) => {
		const last = 2 ** (10 + scale) - 1;
		let offset = Number(pick(8));
		const got = [];
		for (let left = pick(5); left > 0n; left--) {
			got.push([offset, 1n + pick(1000)]);
			if (offset === last) break;
			offset = pick(3) === 0n ? last : Math.min(last, offset + 1 + Number(pick(50)));
		}
		return got;
	};
	const histogram = () => {
		const scale = Number(pick(25)) - 4;
		const threshold = pick(2) === 0n ? 0 : 0.25;
		const zeros = pick(100);
		const sum = float();
		const bounds = pick(2) === 0n ? null : [-Number.MAX_VALUE, Number.MAX_VALUE];
		const positive = runs(scale);
		const negative = runs(scale);
		if (bounds !== null) {
			const last = 2 ** (10 + scale) - 1;
			for (const side of [positive, negative]) {
				if (side.at(-1)?.[0] !== last) side.push([last, 1n]);
			}
		}
		const empty = zeros === 0n && !positive.length && !negative.length;
		const made = w.histogram(scale, 160, threshold, zeros, empty ? 0 : sum, bounds, positive, negative);
		return w.histogramValue(made);
	};
	for (;;) {
		const high = next();
		const batch = w.batch((high << 64n) | next(), next());
		let [at, kind, counter] = [next(), 0n, 0n];
		const integer = () => {
			switch (pick(5)) {
				case 0n: counter = 0n; break;
				case 1n: counter = MAX; break;
				case 2n: counter = next(); break;
				default: counter += pick(1000);
			}
			if (counter > MAX) counter = MAX;
			return counter;
		};
		const signed = () => {
			switch (pick(4)) {
				case 0n: return -(2n ** 63n);
				case 1n: return 2n ** 63n - 1n;
				case 2n: return BigInt.asIntN(64, next());
				default: return pick(2000) - 1000n;
			}
		};
		const value = () => {
			switch (kind) {
				case 0n: return w.counter("Integer", integer());
				case 1n: return w.counter("Float", Math.abs(float()));
				case 2n: return w.gauge("Integer", signed());
				case 3n: return w.gauge("Float", w.finite(float()));
				case 4n: return histogram();
				default: return w.ended();
			}
		};
		const temporality = () => {
			switch (pick(3)) {
				case 0n: return w.start(null);
				case 1n: return w.start(next() % (at + 1n));
				default: return w.delta(1n + pick(1000));
			}
		};
		for (let left = pick(24); left > 0n; left--) {
			at = time(at);
			if (pick(3) === 0n) kind = pick(6);
			const [drawn, over] = [value(), temporality()];
			const [scope, name] = [`tenant/s${pick(3)}`, `m${pick(5)}`];
			assert.equal(w.pushSample(batch, w.sample(at, scope, name, drawLabels(), over, drawn)), null);
		}
		for (let left = pick(4); left > 0n; left--) {
			const [seq, when] = [next(), next()];
			const [scope, kind] = [`tenant/s${pick(3)}`, `k${pick(3)}`];
			const event = w.event(seq, when, scope, kind, drawLabels());
			for (let fields = pick(4); fields > 0n; fields--) {
				const [key, value] = [`f${next()}_${pick(5)}`, "\u00e9".repeat(Number(pick(10)))];
				assert.equal(w.field(event, key, value), null);
			}
			assert.equal(w.pushEvent(batch, event), null);
		}
		yield batch;
	}
}

/** Checks that `batch` comes back from its frame, and gives the frame. */
function roundTrip(w, batch) {
	const frame = w.encode(batch);
	assert.ok(frame instanceof Uint8Array);
	const decoded = w.decode(frame);
	// Strict equality tells -0 from 0.
	assert.deepEqual(w.dump(decoded), w.dump(batch));
	assert.deepEqual(w.encode(decoded), frame);
	for (const it of [batch, decoded]) it[Symbol.dispose]();
	return frame;
}

/** The timestamps, integers and floats that the codecs find hardest. */
function extremes(w) {
	const batch = w.batch(1n, 1n);
	const push = (at, value) =>
		assert.equal(w.pushSample(batch, w.sample(at, "s", "m", w.labels([]), w.start(null), value)), null);
	for (const at of [10n, 5n, 5n, 6n, 4n, 4n, 0n, MAX, 0n, MAX, MAX, 0n, 0n]) push(at, w.ended());
	for (const it of [0n, MAX, 0n, MAX, MAX, 1n]) push(1n, w.counter("Integer", it));
	for (const it of [-(2n ** 63n), 2n ** 63n - 1n, -1n, 0n, -(2n ** 63n)]) push(1n, w.gauge("Integer", it));
	for (const it of [1, 1.5, 1.25, 1 + Number.EPSILON, -0, 0, 0, -0, Number.MIN_VALUE, Number.MAX_VALUE]) {
		push(1n, w.gauge("Float", w.finite(it)));
	}
	return batch;
}

const recorded = read("../rattle/metrics_wire/mir/cases.txt").split("\n").map((line) => line.split(" "));

const api = await load();
const w = wire(api);
api.arena(() => {
	const batch = w.batch(runId, 1n);
	const counter = (n) => w.counter("Integer", n);
	const first = w.sample(3n, "a", "n", w.labels([]), w.start(1n), counter(3n));
	assert.equal(w.pushSeries(batch, first), 0);
	assert.equal(w.pushPoint(batch, 0, 2n, 1n, counter(2n)), null);
	const frame = w.encode(batch);
	assert.deepEqual(w.pushPoint(batch, 0, 2n, 3n, counter(1n)), { error: "Invalid" });
	assert.deepEqual(w.pushPoint(batch, 0, 2n, null, w.gauge("Integer", 2n)), { error: "NonCanonical" });
	assert.deepEqual(w.encode(batch), frame);
	const decoded = w.decode(frame);
	assert.deepEqual(w.dump(decoded), w.dump(batch));
	for (const it of [batch, decoded]) it[Symbol.dispose]();
});
api.arena(() => {

	const batch = build(w);
	assert.deepEqual(w.dump(batch), expected);
	assert.deepEqual(w.missing(batch), [null, null, null, null, null]);
	const frame = w.encode(batch);
	assert.deepEqual(frame, golden, "the checked-in golden frame is stale");
	const decoded = w.decode(frame);
	assert.deepEqual(w.dump(decoded), expected);
	for (const it of [batch, decoded]) it[Symbol.dispose]();

	assert.equal(w.finite(Number.NaN), null);
	const own = w.labels([["a", "1"]]);
	assert.deepEqual(w.insert(own, "a", "2"), { error: "NonCanonical" });
	assert.deepEqual(w.insert(own, "__peer", "spoof"), { error: "Invalid" });
	own[Symbol.dispose]();
	assert.equal(api.types.Option_metrics_core_number_NonNegativeFinite.split(api.metrics_core.NonNegativeFinite.new(-1)).tag, "None");
	const frameHeader = () => {
		const header = new Uint8Array(22);
		header.set(encoder.encode("MW01"));
		header[4] = 4;
		header[20] = 1;
		return header;
	};
	assert.deepEqual(w.decode(new Uint8Array([...frameHeader(), 0x80, 0x00])), { error: "NonCanonical" });
	assert.deepEqual(w.decode(new Uint8Array([...frameHeader(), 2, 1, 0x61, 1, 0x61, 0, 0])), { error: "NonCanonical" });
	assert.deepEqual(w.sample(5n, "a/../b", "name", w.labels([]), w.start(null), w.ended()), { error: "Invalid" });
	assert.deepEqual(w.sample(5n, "a", "name", w.labels([]), w.delta(0n), w.counter("Integer", 1n)), { error: "Invalid" });
	for (const temporality of [w.delta(0n), w.delta(5n), w.start(1n)]) {
		const made = w.untyped(5n, "a", "name", w.labels([]), temporality, w.ended());
		assert.deepEqual(made, { error: "Invalid" });
	}
	const entries = (...texts) => [texts.length, ...texts.flatMap((text) => [text.length, ...encoder.encode(text)])];
	for (const [texts, error] of [[["s", "n", "x"], "NonCanonical"], [["s", "n", ""], "Invalid"], [["s", "n", "a\0"], "Invalid"]]) {
		assert.deepEqual(w.decode(new Uint8Array([...frameHeader(), ...entries(...texts), 1, 0, 1, 0, 8, 1, 0, 0])), { error });
	}
	assert.deepEqual(w.decode(new Uint8Array([...frameHeader(), 0x80, 0x20])), { error: "Truncated" });
	const reversed = api.metrics_sketch.Bounds.new(w.finite(2), w.finite(1));
	const result = api.types.Result_metrics_sketch_exp_Bounds_metrics_sketch_mapping_SketchError.split(reversed);
	assert.equal(result.tag, "Err");
	assert.equal(api.metrics_sketch.SketchError.split(result.fields._0).tag, "InvalidBounds");

	for (const [name, input, answer] of recorded) {
		assert.equal(w.recorded(name, new Uint8Array(Buffer.from(input, "hex"))), BigInt(answer), name);
	}
	roundTrip(w, extremes(w));
	const batches = seeded(w);
	let digest = 0xcbf29ce484222325n;
	for (let index = 0; index < SHARED_BATCHES; index++) {
		for (const byte of roundTrip(w, batches.next().value)) digest = u64((digest ^ BigInt(byte)) * 0x100000001b3n);
	}
	assert.equal(digest, CORPUS_DIGEST);

	const groups = w.batch(runId, 2n);
	for (let index = 0; index < 1024; index++) {
		const sample = w.sample(BigInt(index), "s", `m${index}`, w.labels([]), w.start(null), w.ended());
		assert.equal(w.pushSample(groups, sample), null);
	}
	const decodedGroups = w.decode(w.encode(groups));
	assert.equal(api.metrics_wire.Batch.group_count(decodedGroups), 1024);
	assert.equal(api.metrics_wire.Batch.sample_count(decodedGroups), 1024);
	for (const it of [groups, decodedGroups]) it[Symbol.dispose]();
});

for (let cut = 0; cut < golden.length; cut++) {
	api.arena(() => assert.ok("error" in w.decode(golden.slice(0, cut)), `cut at ${cut}`));
}

// Every hostile frame that Rust read. Here too, what is accepted has to survive its own frame.
let sawError = false;
let sawBatch = false;
replay(api, "metrics_wire", {
	frame: (data) => {
		const answer = w.recorded("hostile_case", data);
		const got = w.decode(data);
		assert.equal("error" in got, answer < 0x100n);
		if ("error" in got) {
			sawError = true;
			return got.error;
		}
		sawBatch = true;
		return hex(roundTrip(w, got));
	},
});
assert.ok(sawError && sawBatch);

console.log("metrics_wire wasm32 contract passed");
