import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load as loadGC } from "../.tmp/crates/metrics_ring/js/index.mjs";
import { load as loadLLVM } from "../.tmp/crates/metrics_ring/wasm32/index.mjs";

const cases = readFileSync(new URL("../rattle/metrics_ring/mir/cases.txt", import.meta.url), "utf8").trim().split("\n");
const encoder = new TextEncoder();
const NOW = 1_000_000n;

/** What one package says of a short stream with a folded child and a histogram, as plain JavaScript. */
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
	const finite = (value) => ok("metrics_wire_model_Finite", wire.Finite.new(value));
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
		const batch = wire.Batch.new(1n, id);
		const sample = call(wire.MetricSample.new, NOW, scope, name, wire.Labels.empty(), temporality, value);
		ok("unit", wire.Batch.push_sample(batch, ok("metrics_wire_model_MetricSample", sample)));
		const { fields } = own.IngestReport.split(own.HotRing.ingest(ring, NOW, source, batch));
		batch[Symbol.dispose]();
		return [own.BatchStatus.split(fields.status).tag, fields.stored, fields.folded, fields.dropped];
	};
	const histogram = ok(
		"metrics_wire_model_ExpHistogram",
		wire.ExpHistogram.new(2, finite(0), 1n, finite(4), none("metrics_wire_model_Finite"), none("metrics_wire_model_Finite")),
	);
	ok("unit", wire.ExpHistogram.push_positive(histogram, -3, 5n));
	const started = wire.Temporality.make("Cumulative", { start_ms: some("u64", 5n) });
	const reports = [
		send(1n, "cdn/a", "bytes", delta(), integer(3n)),
		send(1n, "cdn/a", "bytes", delta(), integer(3n)),
		send(2n, "cdn/b", "bytes", delta(), integer(4n)),
		send(3n, "cdn/a", "latency", started, wire.SampleValue.make("Histogram", { _0: histogram })),
	];
	const series = [];
	for (let key = option("u64", own.HotRing.next_series(ring, none("u64"))); key !== null; key = option("u64", own.HotRing.next_series(ring, some("u64", key)))) {
		const summary = option("metrics_wire_batch_HistogramSummary", own.HotRing.point_histogram(ring, key, 0));
		const run = option("metrics_wire_model_BucketRun", own.HotRing.point_positive_run(ring, key, 0, 0));
		series.push({
			scope: text(own.HotRing.series_scope(ring, key)),
			name: text(own.HotRing.series_name(ring, key)),
			node: text(own.HotRing.series_label_value(ring, key, 0)),
			overflow: option("bool", own.HotRing.series_overflow(ring, key)),
			point: own.PointKind.split(option("metrics_ring_series_PointKind", own.HotRing.point_kind(ring, key, 0))).tag,
			count: summary === null ? null : wire.HistogramSummary.split(summary).fields.count,
			run: run === null ? null : { ...wire.BucketRun.split(run).fields },
		});
	}
	const total = option("u64", call(own.HotRing.delta_total, ring, "cdn", "bytes"));
	ring[Symbol.dispose]();
	source[Symbol.dispose]();
	return { reports, series, total };
}

const node = "n1";
for (const load of [loadGC, loadLLVM]) {
	assert.deepEqual(contract(await load()), {
		reports: [
			["Applied", 1, 0, 0],
			["Duplicate", 0, 0, 0],
			["Applied", 0, 1, 0],
			["Applied", 1, 0, 0],
		],
		series: [
			{ scope: "cdn/a", name: "bytes", node, overflow: false, point: "Delta", count: null, run: null },
			{ scope: "cdn", name: "bytes", node, overflow: true, point: "Delta", count: null, run: null },
			{ scope: "cdn/a", name: "latency", node, overflow: false, point: "Start", count: 6n, run: { offset: -3, count: 5n } },
		],
		total: 7n,
	});
}

console.log("metrics_ring WasmGC and wasm32 contract passed");
