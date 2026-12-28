import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load as loadGC } from "../.tmp/js/index.mjs";
import { load as loadLLVM } from "../.tmp/wasm32/index.mjs";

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
	const number = (value) => {
		const got = own.Finite.get(value);
		value[Symbol.dispose]();
		return got;
	};
	const tagged = (type, value) => {
		if (value === null) return null;
		const { tag, fields } = own[type].split(value);
		return [tag, tag === "Float" ? number(fields._0) : fields._0];
	};
	const range = (count) => Array.from({ length: count }, (_, index) => index);
	const run = (value) => {
		const got = option("metrics_wire_model_BucketRun", value);
		return got === null ? null : { ...own.BucketRun.split(got).fields };
	};

	const w = {
		finite: (value) => result("metrics_wire_model_Finite", own.Finite.new(value)),
		start: (value) => own.Temporality.make("Cumulative", { start_ms: some("u64", value) }),
		delta: (window_ms) => own.Temporality.make("Delta", { window_ms }),
		counter: (tag, value) => own.SampleValue.make("Counter", { _0: own.CounterValue.make(tag, { _0: value }) }),
		gauge: (tag, value) => own.SampleValue.make("Gauge", { _0: own.GaugeValue.make(tag, { _0: value }) }),
		histogramValue: (value) => own.SampleValue.make("Histogram", { _0: value }),
		ended: () => own.SampleValue.make("EndOfSeries", {}),
		insert: (labels, key, value) => result("unit", call(own.Labels.insert, labels, key, value)),
		labels: (pairs) => {
			const labels = own.Labels.empty();
			for (const [key, value] of pairs) assert.equal(w.insert(labels, key, value), null);
			return labels;
		},
		histogram: (scale, threshold, zeros, sum, min, max) => {
			const bound = (value) => some("metrics_wire_model_Finite", value === null ? null : w.finite(value));
			const made = own.ExpHistogram.new(scale, w.finite(threshold), zeros, w.finite(sum), bound(min), bound(max));
			return result("metrics_wire_model_ExpHistogram", made);
		},
		positive: (histogram, offset, count) => result("unit", own.ExpHistogram.push_positive(histogram, offset, count)),
		negative: (histogram, offset, count) => result("unit", own.ExpHistogram.push_negative(histogram, offset, count)),
		sample: (...args) => result("metrics_wire_model_MetricSample", call(own.MetricSample.new, ...args)),
		event: (...args) => result("metrics_wire_model_Event", call(own.Event.new, ...args)),
		field: (event, key, value) => result("unit", call(own.Event.push_field, event, key, value)),
		batch: own.Batch.new,
		pushSample: (batch, sample) => result("unit", own.Batch.push_sample(batch, sample)),
		pushEvent: (batch, event) => result("unit", own.Batch.push_event(batch, event)),
		encode: (batch) => {
			const bytes = result("Vec_u8", own.Batch.encode(batch));
			return "error" in bytes ? bytes : types.Vec.split(bytes);
		},
		decode: (bytes) => result("metrics_wire_batch_Batch", call(own.Batch.decode, bytes)),
		recorded: (name, bytes) => call(own[name], bytes),
		/** All that a batch says, read by index. */
		dump: (batch) => {
			const b = own.Batch;
			const temporality = (index) => {
				const got = option("metrics_wire_model_Temporality", b.sample_temporality(batch, index));
				const { tag, fields } = own.Temporality.split(got);
				return [tag, tag === "Delta" ? fields.window_ms : option("u64", fields.start_ms)];
			};
			const bound = (value) => {
				const got = option("metrics_wire_model_Finite", value);
				return got === null ? null : number(got);
			};
			const histogram = (index) => {
				const got = option("metrics_wire_batch_HistogramSummary", b.sample_histogram(batch, index));
				if (got === null) return null;
				const { fields } = own.HistogramSummary.split(got);
				return {
					scale: fields.scale,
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
	push(103n, "ratio", w.delta(5n), w.counter("Float", w.finite(1.5)));
	push(102n, "temperature", w.start(null), w.gauge("Integer", -(2n ** 63n)));
	push(104n, "load", w.start(null), w.gauge("Float", w.finite(-0)));
	const histogram = w.histogram(-4, 0.25, 3n, 12.5, -2, 8);
	assert.equal(w.positive(histogram, -(2 ** 31), 1n), null);
	assert.equal(w.positive(histogram, 2 ** 31 - 1, 2n), null);
	assert.equal(w.negative(histogram, -7, 4n), null);
	push(105n, "latency", w.delta(5n), w.histogramValue(histogram));
	push(106n, "ended", w.start(null), w.ended());
	const event = w.event(42n, 107n, scope, "ready", w.labels([["region", "eu"]]));
	assert.equal(w.field(event, "outcome", "ok\n"), null);
	assert.equal(w.field(event, "detail", ""), null);
	assert.equal(w.pushEvent(batch, event), null);
	return batch;
}

const sample = (at, name, temporality, kind, value) => ({
	at, scope, name, labels, temporality, kind, counter: null, gauge: null, histogram: null, ...value,
});
const expected = {
	run_id: runId,
	batch_id: 77n,
	samples: [
		sample(100n, "requests", ["Cumulative", 50n], "Counter", { counter: ["Integer", 9007199254740993n] }),
		sample(101n, "requests", ["Cumulative", 50n], "Counter", { counter: ["Integer", 9007199254740994n] }),
		sample(103n, "ratio", ["Delta", 5n], "Counter", { counter: ["Float", 1.5] }),
		sample(102n, "temperature", ["Cumulative", null], "Gauge", { gauge: ["Integer", -(2n ** 63n)] }),
		sample(104n, "load", ["Cumulative", null], "Gauge", { gauge: ["Float", -0] }),
		sample(105n, "latency", ["Delta", 5n], "Histogram", {
			histogram: {
				scale: -4, zero_threshold: 0.25, zero_count: 3n, count: 10n, sum: 12.5, min: -2, max: 8,
				positive: [{ offset: -(2 ** 31), count: 1n }, { offset: 2 ** 31 - 1, count: 2n }],
				negative: [{ offset: -7, count: 4n }],
			},
		}),
		sample(106n, "ended", ["Cumulative", null], "EndOfSeries", {}),
	],
	events: [{
		seq: 42n, at: 107n, scope, kind: "ready", labels: [["region", "eu"]], fields: [["outcome", "ok\n"], ["detail", ""]],
	}],
};

const corpus = [new Uint8Array(), encoder.encode("MW01"), new Uint8Array(1024 * 1024 + 1).fill(0xff)];
let state = 0x6d2b79f5;
for (let length = 0; length < 128; length++) {
	corpus.push(Uint8Array.from({ length: (length * 37) % 1025 }, () => {
		state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
		return state >>> 24;
	}));
}
for (let index = 0; index < golden.length; index++) {
	corpus.push(golden.slice(0, index));
	for (const flip of [1, 0x5a, 0x80, 0xff]) {
		const mutated = golden.slice();
		mutated[index] ^= flip;
		corpus.push(mutated);
	}
}
const recorded = read("../rattle/metrics_wire/mir/cases.txt").split("\n").map((line) => line.split(" "));

const answers = [];
for (const load of [loadGC, loadLLVM]) {
	const api = await load();
	const w = wire(api);

	const batch = build(w);
	assert.deepEqual(w.dump(batch), expected);
	assert.deepEqual(w.missing(batch), [null, null, null, null, null]);
	assert.deepEqual(w.encode(batch), golden);
	const decoded = w.decode(golden);
	assert.deepEqual(w.dump(decoded), expected);
	for (const it of [batch, decoded]) it[Symbol.dispose]();

	assert.deepEqual(w.finite(Number.NaN), { error: "NonFinite" });
	const own = w.labels([["a", "1"]]);
	assert.deepEqual(w.insert(own, "a", "2"), { error: "NonCanonical" });
	own[Symbol.dispose]();
	assert.deepEqual(w.sample(5n, "a/../b", "name", w.labels([]), w.start(null), w.ended()), { error: "Invalid" });
	assert.deepEqual(w.sample(5n, "a", "name", w.labels([]), w.delta(0n), w.ended()), { error: "Invalid" });
	assert.deepEqual(w.histogram(0, 0, 0n, 0, 2, 1), { error: "Invalid" });

	for (const [name, input, answer] of recorded) {
		assert.equal(w.recorded(name, new Uint8Array(Buffer.from(input, "hex"))), BigInt(answer), name);
	}
	// Each package reads every hostile frame, and both have to say the same of it.
	answers.push(corpus.map((data) => {
		const got = w.decode(data);
		if ("error" in got) return got;
		const dump = w.dump(got);
		got[Symbol.dispose]();
		return dump;
	}));
}
assert.deepEqual(answers[0], answers[1]);
assert.ok(answers[0].some((it) => "error" in it) && answers[0].some((it) => "samples" in it));

console.log("metrics_wire Rust/WASM contract passed");
