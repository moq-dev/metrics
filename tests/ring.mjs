import assert from "node:assert/strict";
import { load as loadGC } from "../.tmp/js/index.mjs";
import { load as loadLLVM } from "../.tmp/wasm32/index.mjs";

const encoder = new TextEncoder();
for (const load of [loadGC, loadLLVM]) {
	const api = await load();
	const own = api.metrics_ring;
	const unwrap = (type, value) => {
		const split = api.types[type].split(value);
		assert.equal(split.tag, "Some");
		return split.fields._0;
	};
	const call = (fn, ...args) => {
		try {
			return fn(...args.map((value) => typeof value === "string" ? api.copy(encoder.encode(value)) : value));
		} finally {
			api.end();
		}
	};
	const status = (value) => own.IngestStatus.split(value).tag;
	const some = (type, value) => api.types[type].make("Some", { _0: value });
	const limits = unwrap("Option_metrics_ring_model_Limits", own.Limits.new(4, 2, 16, 4096n, 8, 8, 8));
	const ring = own.HotRing.new(limits, 1n, 2n);
	assert.equal(status(call(own.HotRing.ingest_delta, ring, 1n, "cdn/a", "bytes", "", 7n, 11n, 3n)), "Accepted");
	assert.equal(status(call(own.HotRing.ingest_delta, ring, 2n, "cdn/a", "bytes", "", 7n, 11n, 3n)), "Duplicate");
	assert.equal(own.HotRing.duplicate_batches(ring), 1n);
	assert.equal(status(call(own.HotRing.ingest_cumulative, ring, 3n, "cdn/a", "requests", "", some("Option_u64", 1n), 9n)), "Baseline");
	assert.equal(status(call(own.HotRing.end_series, ring, 4n, "cdn/a", "requests", "")), "Ended");
	assert.equal(unwrap("Option_bool", own.HotRing.series_ended(ring, 1)), true);
	assert.equal(status(call(own.HotRing.push_event, ring, 5n, "cdn/a", 4n, 8n)), "Accepted");
	assert.equal(status(call(own.HotRing.push_event, ring, 6n, "cdn/b", 4n, 8n)), "Duplicate");
	ring[Symbol.dispose]();
}

console.log("metrics_ring Rust/WASM contract passed");
