// Linux scale check against the native server. Use one SDK fixture for both
// sides of the join and the two buckets of each classic histogram.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { call, clean, fresh, prepare, stop } from "./host.mjs";
import { sampleFrames, startPopulated } from "./promql.mjs";

prepare();
try {
	const data = fresh("large");
	const end = Math.floor(Date.now() / 1000) - 1;
	const ages = Array.from({ length: 260 }, (_, i) => (259 - i) * 15);
	await sampleFrames(data, end * 1000, (add, sdk, histogram) => {
		for (let i = 0; i < 10_000; i++) {
			const id = Math.floor(i / 2);
			const labels = {
				region: ["east", "west", "north", "south"][id % 4],
				instance: "node-" + String(id).padStart(5, "0"),
				le: i % 2 === 0 ? "1" : "+Inf",
				slot: i < 500 ? "first" : "rest",
			};
			add("soak0/api", "requests", labels, "DeltaCounterInt",
				() => sdk.BatchValue.make("CounterInt", { _0: BigInt(i % 2 + 1) }), ages);
			const nativeLabels = {
				region: ["east", "west", "north", "south"][i % 4],
				instance: "node-" + String(i).padStart(5, "0"),
				slot: labels.slot,
			};
			add("soak0/api", "latency", nativeLabels, "DeltaHistogram",
				() => histogram(Float64Array.of(1), 3), ages);
		}
	}, 100);
	// Keep the full hour plus warmup in the ring. Query budgets stay at defaults.
	const server = await startPopulated(data, "--hot-ms", "7200000", "--ring-bytes", "2147483648", "--flush-ms", "3600000",
		"--max-series", "30000", "--max-series-per-scope", "30000");
	const peak = () => Number(/VmHWM:\s+(\d+)/.exec(readFileSync(`/proc/${server.child.pid}/status`, "utf8"))[1]);
	console.log("before queries, peak KiB", peak());
	async function panel(query, width = 4) {
		const path = "/api/v1/query_range?" + new URLSearchParams({ query, start: end - 239 * 15, end, step: 15 });
		const before = performance.now();
		const { status, body, text } = await call(server, "GET", path, { token: "reader" });
		assert.equal(status, 200, text);
		assert.equal(body.warnings, undefined);
		assert.equal(body.data.result.length, width);
		for (const row of body.data.result) assert.equal(row.values.length, 240);
		console.log(query, Math.round(performance.now() - before), "ms, peak KiB", peak());
	}
	await Promise.all([
		panel("sum by(region)(rate(requests[5m]))"),
		panel('sum by(region)(requests{le="1"} / on(instance,region) requests{le="+Inf"})'),
	]);
	await Promise.all([
		panel('sum by(region)(requests{region=~"east|west|north|south",instance=~"node-.*"})'),
		panel("histogram_quantile(0.9,sum by(region,le)(rate(requests[5m])))"),
		panel("histogram_quantile(0.9,sum by(region)(rate(latency[5m])))"),
	]);
	await Promise.all([panel('requests{slot="first"}', 500), panel("sum(topk(100,requests))", 1)]);
	await stop(server);
} finally {
	clean();
}
