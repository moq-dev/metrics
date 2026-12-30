import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load } from "../.tmp/crates/metrics_ring/wasm32/index.mjs";
import { bits, replay } from "./common/parity.mjs";

const cases = readFileSync(new URL("../rattle/metrics_ring/mir/cases.txt", import.meta.url), "utf8").trim().split("\n");
const encoder = new TextEncoder();
const NOW = 1_000_000n;

/** Observe a short stream with a folded child and a histogram, as plain JavaScript. */
function contract(api) {
	const { types, metrics_ring: own, metrics_wire: wire } = api;
	const call = (run, ...args) => {
		try {
			return run(...args.map((value) => (typeof value === "string" ? api.copy(encoder.encode(value)) : value)));
		} finally {
			api.end();
		}
	};
	const some = (type, value) => types[`Option_${type}`].make("Some", { _0: value });
	const none = (type) => types[`Option_${type}`].make("None", {});
	const option = (type, value) => {
		const { tag, fields } = types[`Option_${type}`].split(value);
		return tag === "Some" ? fields._0 : null;
	};
	const ok = (type, value) => {
		const { tag, fields } = types[`Result_${type}_metrics_wire_model_WireError`].split(value);
		assert.equal(tag, "Ok");
		return fields._0;
	};
	const text = (value) => types.str.split(option("str", value));
	const finite = (value) => option("metrics_core_number_Finite", api.metrics_core.Finite.new(value));
	const integer = (value) => wire.SampleValue.make("Counter", { _0: wire.CounterValue.make("Integer", { _0: value }) });
	const delta = () => wire.Temporality.make("Delta", { window_ms: 1000n });
	for (const line of cases) {
		const [name, input, answer] = line.split(" ");
		const bytes = api.copy(new Uint8Array(Buffer.from(input, "hex")));
		assert.equal(BigInt.asUintN(64, call(own[name], bytes)), BigInt(answer), line);
	}

	const limits = option("metrics_ring_limits_Limits", own.Limits.new(16_000_000n, 8, 8, 1));
	const ring = option("metrics_ring_table_HotRing", own.HotRing.new(limits, 1n, 2n));
	const metadata = wire.Labels.empty();
	ok("unit", call(wire.Labels.insert, metadata, "node", "n1"));
	const source = own.Source.new(1n, metadata);
	const send = (id, scope, name, temporality, value) => {
		const runId = ok("metrics_wire_model_RunId", call(wire.RunId.new, 1n));
		const batch = call(wire.Batch.new, runId, id);
		const sample = call(wire.MetricSample.new, NOW, scope, name, wire.Labels.empty(), temporality, value);
		ok("unit", wire.Batch.push_sample(batch, ok("metrics_wire_model_MetricSample", sample)));
		const { fields } = own.IngestReport.split(own.HotRing.ingest(ring, NOW, source, batch));
		batch[Symbol.dispose]();
		return [own.BatchStatus.split(fields.status).tag, fields.stored, fields.folded, fields.dropped];
	};
	const { Scale, BucketLimit, ExpHistogram, BucketRun } = api.metrics_sketch;
	const sketch = (type, value) => {
		const { tag, fields } = types[`Result_metrics_sketch_${type}_metrics_sketch_mapping_SketchError`].split(value);
		assert.equal(tag, "Ok");
		return fields._0;
	};
	const histogram = sketch("exp_ExpHistogram", ExpHistogram.from_runs(
		sketch("mapping_Scale", Scale.new(2)), sketch("mapping_BucketLimit", BucketLimit.new(160)),
		option("metrics_core_number_NonNegativeFinite", api.metrics_core.NonNegativeFinite.new(0)), 1n,
		types.Slice.make([BucketRun.make({ offset: -3, count: 5n })]), types.Slice.make([]),
		6n, finite(4), none("metrics_sketch_exp_Bounds")));
	const started = wire.Temporality.make("Cumulative", { start_ms: some("u64", 5n) });
	const reports = [
		send(1n, "cdn/a", "bytes", delta(), integer(3n)),
		send(1n, "cdn/a", "bytes", delta(), integer(3n)),
		send(2n, "cdn/b", "bytes", delta(), integer(4n)),
		send(3n, "cdn/a", "latency", started, wire.SampleValue.make("Histogram", { _0: histogram })),
	];
	// Unknown, known, unknown start times split one counter across two wire groups.
	const runId = ok("metrics_wire_model_RunId", call(wire.RunId.new, 1n));
	const batch = call(wire.Batch.new, runId, 4n);
	for (const [time, start, value] of [[10n, null, 100n], [20n, NOW + 15n, 5n], [30n, null, 110n]]) {
		const temporality = wire.Temporality.make("Cumulative", { start_ms: start === null ? none("u64") : some("u64", start) });
		const sample = call(wire.MetricSample.new, NOW + time, "cdn/a", "resets", wire.Labels.empty(), temporality, integer(value));
		ok("unit", wire.Batch.push_sample(batch, ok("metrics_wire_model_MetricSample", sample)));
	}
	const { fields } = own.IngestReport.split(own.HotRing.ingest(ring, NOW + 30n, source, batch));
	reports.push([own.BatchStatus.split(fields.status).tag, fields.stored, fields.folded, fields.dropped]);
	batch[Symbol.dispose]();
	const series = [];
	for (let key = option("u64", own.HotRing.next_series(ring, none("u64"))); key !== null; key = option("u64", own.HotRing.next_series(ring, some("u64", key)))) {
		const summary = option("metrics_wire_batch_HistogramSummary", own.HotRing.point_histogram(ring, key, 0));
		const run = option("metrics_sketch_exp_BucketRun", own.HotRing.point_positive_run(ring, key, 0, 0));
		const name = text(own.HotRing.series_name(ring, key));
		if (name === "resets") {
			const counter = option("metrics_wire_model_CounterValue", own.HotRing.series_total(ring, key));
			assert.equal(wire.CounterValue.split(counter).fields._0, 110n);
		}
		series.push({
			scope: text(own.HotRing.series_scope(ring, key)),
			name,
			node: text(own.HotRing.series_label_value(ring, key, 0)),
			overflow: option("bool", own.HotRing.series_overflow(ring, key)),
			point: own.PointKind.split(option("metrics_ring_series_PointKind", own.HotRing.point_kind(ring, key, 0))).tag,
			count: summary === null ? null : wire.HistogramSummary.split(summary).fields.count,
			run: run === null ? null : { ...api.metrics_sketch.BucketRun.split(run).fields },
		});
	}
	const total = option("u64", call(own.HotRing.delta_total, ring, "cdn", "bytes"));
	ring[Symbol.dispose]();
	source[Symbol.dispose]();
	return { reports, series, total };
}

const node = "n1";
const api = await load();
	assert.deepEqual(api.arena(() => contract(api)), {
		reports: [
			["Applied", 1, 0, 0],
			["Duplicate", 0, 0, 0],
			["Applied", 0, 1, 0],
			["Applied", 1, 0, 0],
			["Applied", 3, 0, 0],
		],
		series: [
			{ scope: "cdn/a", name: "bytes", node, overflow: false, point: "Delta", count: null, run: null },
			{ scope: "cdn", name: "bytes", node, overflow: true, point: "Delta", count: null, run: null },
			{ scope: "cdn/a", name: "latency", node, overflow: false, point: "Start", count: 6n, run: { offset: -3, count: 5n } },
			{ scope: "cdn/a", name: "resets", node, overflow: false, point: "Baseline", count: null, run: null },
		],
		total: 7n,
	});

const { metrics_ring: own, metrics_wire: wire, types } = api;
const { HotRing } = own;
const option = (type, value) => {
	const { tag, fields } = types[`Option_${type}`].split(value);
	return tag === "Some" ? fields._0 : null;
};
const some = (type, value) => types[`Option_${type}`].make(...(value === null ? ["None", {}] : ["Some", { _0: value }]));
const text = (value) => types.str.split(option("str", value));
const counter = (value) => {
	const got = option("metrics_wire_model_CounterValue", value);
	if (got === null) return "none";
	const { tag, fields } = wire.CounterValue.split(got);
	return tag === "Integer" ? `${fields._0}` : `f${bits(api.metrics_core.NonNegativeFinite.get(fields._0))}`;
};
const dump = (ring) => {
	let all = "";
	const next = (key) => option("u64", HotRing.next_series(ring, some("u64", key)));
	for (let key = next(null); key !== null; key = next(key)) {
		all += [text(HotRing.series_scope(ring, key)), text(HotRing.series_name(ring, key)),
			option("bool", HotRing.series_overflow(ring, key)), counter(HotRing.series_total(ring, key))].join(" ");
		for (let at = 0; at < option("u32", HotRing.series_label_count(ring, key)); at++) {
			all += ` ${text(HotRing.series_label_key(ring, key, at))}=${text(HotRing.series_label_value(ring, key, at))}`;
		}
		for (let at = 0; at < option("u32", HotRing.series_point_count(ring, key)); at++) {
			const kind = own.PointKind.split(option("metrics_ring_series_PointKind", HotRing.point_kind(ring, key, at))).tag;
			all += ` ${kind}@${option("u64", HotRing.point_timestamp_ms(ring, key, at))}:${counter(HotRing.point_counter(ring, key, at))}`;
		}
		all += ";";
	}
	for (let key = option("u64", HotRing.first_event(ring)); key !== null; key = option("u64", HotRing.next_event(ring, key))) {
		all += [option("u64", HotRing.event_seq(ring, key)), text(HotRing.event_scope(ring, key)),
			text(HotRing.event_kind(ring, key)), option("u32", HotRing.event_field_count(ring, key))].join(" ") + ";";
	}
	return all;
};
const smallRing = () => {
	const { Limits } = own;
	const limits = [[Limits.with_storage, 16, 8], [Limits.with_overflow, 2, 2, 1000n], [Limits.with_detail, 4, 2],
		[Limits.with_events, 4, 2], [Limits.with_emitters, 2]].reduce(
		(limits, [set, ...args]) => option("metrics_ring_limits_Limits", set(limits, ...args)),
		option("metrics_ring_limits_Limits", Limits.new(16_000_000n, 8, 4, 2)),
	);
	return option("metrics_ring_table_HotRing", HotRing.new(limits, 1n, 2n));
};
replay(api, "metrics_ring", {
	frame: (input) => {
		const { tag, fields } = types.Result_metrics_wire_batch_Batch_metrics_wire_model_WireError.split(wire.Batch.decode(api.copy(input)));
		if (tag === "Err") return wire.WireError.split(fields._0).tag;
		const ring = smallRing();
		const report = own.IngestReport.split(HotRing.ingest(ring, 110n, own.Source.new(1n, wire.Labels.empty()), fields._0)).fields;
		const counts = [report.stored, report.folded, report.dropped, report.events_stored, report.events_dropped];
		return `${own.BatchStatus.split(report.status).tag} ${counts.join(" ")};${dump(ring)}`;
	},
	script: (input) => `${BigInt.asUintN(64, own.ring_cases(api.copy(input)))}`,
});
console.log("metrics_ring wasm32 contract passed");
