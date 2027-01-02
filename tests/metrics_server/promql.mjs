// Feed SDK frames to the test server, then reopen its synced log with the
// production server. The fixture contains no store format or placement logic.
import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { load } from "../../js/metrics/generated/index.mjs";
import { CERTS, ask, call, fresh, health, populated, start, stop } from "./host.mjs";

export function startPopulated(data, ...more) {
	return populated(["serve", "--listen", "127.0.0.1:0", "--data-dir", data, "--cert-dir", CERTS, "--durability", "frame-log", ...more], data);
}

async function finish(server, source) {
	if (source === "blocks") return stop(server);
	server.child.kill("SIGKILL");
	assert.equal((await server.ended).signal, "SIGKILL");
}

export async function encodeFrames(time, populate) {
	const api = await load();
	const { metrics_sdk: sdk, metrics_wire: wire, types } = api;
	const text = (s) => api.copy(new TextEncoder().encode(s));
	const labels = (pairs) => types.Vec_metrics_sdk_api_BatchLabel.make(Object.entries(pairs).map(([key, value]) =>
		sdk.BatchLabel.make({ key: types.String.make(key), value: types.String.make(value) })));
	const ok = (result) => {
		const { tag, fields } = api.split(result);
		assert.equal(tag, "Ok");
		return fields[0];
	};
	const frames = [];
	const add = (scope, name, pairs, kind, value, ages = [2, 1, 0]) => api.arena(() => {
		const events = kind === "Event" ? [sdk.BatchEvent.make({
			seq: 1n, timestamp_ms: BigInt(time), labels: labels({}), fields: labels({}),
		})] : [];
		const samples = events.length ? [] : ages.map((ago, i) => sdk.BatchSample.make({
			timestamp_ms: BigInt(time - Math.round(1000 * ago)), start_ms: types.Option_u64.make("None", {}), labels: labels({}),
			kind: wire.SeriesKind.make(kind, { window_ms: 1000n }), value: value(ago, i),
		}));
		const frame = api.copyBytes(ok(sdk.encode_batch(1n, BigInt(frames.length + 1), text(scope), text(name), labels(pairs),
			types.Vec_metrics_sdk_api_BatchSample.make(samples), types.Vec_metrics_sdk_api_BatchEvent.make(events))));
		frames.push({ frame, samples: samples.length });
	});
	const histogram = (values, scale) => sdk.BatchValue.make("Histogram", {
		_0: ok(sdk.sketch_histogram(api.copy(new Uint8Array(values.buffer)), scale, 160)),
	});
	populate(add, sdk, histogram);
	return frames;
}

export async function sampleFrames(data, time, populate, batch = 1024) {
	const u32 = (n) => { const b = Buffer.alloc(4); b.writeUInt32LE(n); return b; };
	const frames = (await encodeFrames(time, populate)).map(({ frame, samples }) => Buffer.concat([u32(frame.length), frame, u32(samples)]));
	mkdirSync(data, { recursive: true });
	const records = [];
	for (let i = 0; i < frames.length; i += batch) {
		const group = frames.slice(i, i + batch);
		records.push(u32(group.length), ...group);
	}
	writeFileSync(join(data, "samples"), Buffer.concat(records));
}

// One observation per bucket. A range of 6,400 steps repeats this histogram
// often enough to exceed even a 16 MiB TCP send buffer.
export function wideHistogram(data, time) {
	return sampleFrames(data, time, (add, sdk, histogram) => {
		const values = Float64Array.from({ length: 64 }, (_, i) => 2 ** ((i + 0.5) / 64));
		add("soak0/api", "duration", {}, "DeltaHistogram", () => histogram(values, 6), [0]);
	});
}

function dashboardData(add, sdk, histogram) {
	for (const [le, increase] of [["1", 2n], ["2", 4n], ["+Inf", 4n]]) {
		add("soak0/api", "duration_bucket", { le, zone: "east" }, "DeltaCounterInt", () => sdk.BatchValue.make("CounterInt", { _0: increase }));
	}
	add("soak0/api", "duration", { zone: "east" }, "DeltaHistogram", () => histogram(new Float64Array([2, 2]), 2));
	add("soak0/api", "queue", { zone: 'west"\\' }, "GaugeInt", (ago) => sdk.BatchValue.make("GaugeInt", { _0: BigInt(8 - ago) }));
	add("soak1/api", "duration", { secret: "private" }, "GaugeInt", () => sdk.BatchValue.make("GaugeInt", { _0: 99n }));
	const gauge = (n) => () => sdk.BatchValue.make("GaugeInt", { _0: n });
	add("soak2/eu", "servers", {}, "GaugeInt", gauge(2n));
	add("soak2/us", "servers", {}, "GaugeInt", gauge(8n));
	add("soak2/us", "collision", { moq_scope: "forged" }, "GaugeInt", gauge(1n));
	const longScope = "soak2/" + "x".repeat(520);
	add(longScope, "wide", Object.fromEntries(Array.from({ length: 64 }, (_, i) => ["k" + i, "x"])), "GaugeInt", gauge(7n));
	for (const [le, n] of [["1", 2n], ["2", 4n], ["+Inf", 4n]]) add(longScope, "wide_bucket", { le }, "GaugeInt", gauge(n));
	add("soak2/us", "flat", {}, "DeltaCounterInt", (ago) => sdk.BatchValue.make("CounterInt", { _0: ago === 1 ? 5n : 0n }), [1, 0]);
	add("soak2/us", "hits", {}, "DeltaCounterInt", (_, i) => sdk.BatchValue.make("CounterInt", { _0: [100n, 0n, 0n, 10n, 0n][i] }), [40, 30, 20, 10, 0]);
	add("soak2/us", "jobs", {}, "DeltaCounterInt", (_, i) => i === 1 ? sdk.BatchValue.make("EndOfSeries", {}) :
		sdk.BatchValue.make("CounterInt", { _0: i === 0 ? 5n : 10n }), [2, 2, 0]);
	const real = (tag, n) => () => sdk.BatchValue.make(tag, { _0: new BigUint64Array(Float64Array.of(n).buffer)[0] });
	add("soak2/us", "extreme", {}, "DeltaHistogram", () => histogram(Float64Array.of(Number.MAX_VALUE, -Number.MAX_VALUE), 0), [0]);
	add("soak2/us", "overflow", {}, "GaugeFloat", real("GaugeFloat", Number.MAX_VALUE), [1, 0]);
	add("soak2/us", "shared", {}, "GaugeInt", gauge(7n));
	add("soak2/us", "shared", {}, "DeltaHistogram", () => histogram(Float64Array.of(2, 2), 2));
	add("soak2/us", "transition", {}, "GaugeInt", gauge(7n), [2]);
	add("soak2/us", "transition", {}, "GaugeFloat", real("GaugeFloat", 8.5), [1, 0]);
	add("soak2/us", "changes", {}, "DeltaCounterInt", () => sdk.BatchValue.make("CounterInt", { _0: 2n }), [2]);
	add("soak2/us", "changes", {}, "DeltaCounterFloat", real("CounterFloat", 3.5), [1, 0]);
	add("soak2/us", "totals", {}, "CumulativeCounterInt", (_, i) => sdk.BatchValue.make("CounterInt", { _0: BigInt(10 + i) }), [1, 0]);
	for (let i = 0; i < 100; i++) add("soak2/us", "panel", { id: String(i) }, "DeltaCounterInt",
		() => sdk.BatchValue.make("CounterInt", { _0: 1n }), [2, 1, 0]);
	// More than 65,536 points, but only 65 distinct label sets.
	const dense = Array.from({ length: 1024 }, (_, i) => (1023 - i) / 1000);
	for (let i = 0; i < 65; i++) add("soak2/api", "dense", { slot: String(i) }, "GaugeInt", gauge(1n), dense);
}

export async function lossMarks() {
	for (const pressure of ["tenant", "child", "series", "symbols", "overflow", "event"]) {
		const own = pressure === "child";
		const refused = own ? "soak0/other" : "soak1/api";
		const limits = pressure === "series" ? ["--max-series", "1", "--max-series-per-scope", "1"]
			: pressure === "symbols" ? ["--max-series", "512", "--max-series-per-scope", "512"]
			: ["--max-children-per-prefix", "1"];
		const data = fresh("loss");
		const startMs = Math.floor(Date.now() / 1000) * 1000;
		await sampleFrames(data, startMs, (add, sdk) => {
			const gauge = (n) => () => sdk.BatchValue.make("GaugeInt", { _0: n });
			add("soak0/api", "load", {}, "GaugeInt", gauge(7n), [0]);
			const count = () => sdk.BatchValue.make("CounterInt", { _0: 8n });
			if (pressure === "event") add(refused, "open", {}, "Event");
			else if (pressure === "overflow") {
				for (let i = 0; i < 17; i++) add(refused, "delta" + i, {}, "DeltaCounterInt", count, [0]);
			} else if (pressure === "symbols") {
				const long = (n) => "m" + String(n).padStart(130, "0");
				for (let i = 0; i < 256; i++) add("soak0/api", long(i), {}, "GaugeInt", gauge(1n), [0]);
				add(refused, long(256), {}, "GaugeInt", gauge(8n), [0]);
			} else if (pressure === "series") add(refused, "total", {}, "CumulativeCounterInt", count, [0]);
			else add(refused, "load", {}, "GaugeInt", gauge(8n), [0]);
		});
		for (const source of ["ring", "blocks"]) {
			const server = source === "ring" ? await startPopulated(data, ...limits) : await start("serve", data, ...limits);
			const end = Math.ceil((await health(server)).now_ms / 1000);
			const params = new URLSearchParams({ query: "load", start: startMs / 1000, end, step: 1 });
			const warning = [pressure === "event" ? "late_or_lagged" : "cardinality_shed"];
			for (const token of ["reader", "operator"]) {
				const { status, body, text } = await call(server, "GET", "/api/v1/query_range?" + params, { token });
				assert.equal(status, 200, text);
				assert.deepEqual(body.data.result.map((row) => row.values[0]), [[startMs / 1000, "7"]], source);
				if (token === "operator" && pressure === "overflow") assert.ok(body.warnings.includes("cardinality_shed"), text);
				else assert.deepEqual(body.warnings, own || token === "operator" ? warning : undefined, pressure + " " + source);
			}
			const other = await call(server, "GET", "/api/v1/query_range?" + params, { token: "other-reader" });
			assert.equal(other.status, 200, other.text);
			assert.deepEqual(other.body.data.result, [], source);
			assert.deepEqual(other.body.warnings, own ? undefined : warning, pressure + " " + source);
			const native = await ask(server, "metrics('soak0/**', 'load') | raw | sum", startMs, end * 1000 + 1, { token: "reader" });
			assert.equal(native.status, 200, native.text);
			assert.deepEqual(native.body.quality.flags, own ? warning : [], pressure + " " + source);
			await finish(server, source);
		}
	}
}

export async function dashboard() {
	const data = fresh("dashboard");
	const t = Math.floor(Date.now() / 1000) - 2 + 0.007;
	await sampleFrames(data, Math.round(t * 1000), dashboardData);
	for (const source of ["ring", "blocks"]) {
		const server = source === "ring" ? await startPopulated(data) : await start("serve", data);
		const read = async (route, params, method = "GET", token = "reader", want = 200) => {
			const encoded = new URLSearchParams(params).toString();
			const path = "/api/v1/" + route + (method === "GET" ? "?" + encoded : "");
			const { status, body, text } = await call(server, method, path, { token, body: method === "POST" ? encoded : undefined });
			assert.equal(status, want, source + " " + path + " " + text);
			assert.equal(body.status, want === 200 ? "success" : "error", text);
			if (want !== 200) assert.ok(body.errorType && body.error, text);
			if (token === "reader") assert.doesNotMatch(text, /private|secret|soak1/);
			return body;
		};
		const interval = { start: t - 2, end: t };
		const meta = (type) => ({ type, help: "", unit: "" });
		assert.deepEqual((await read("metadata", {})).data, {
			duration: [meta("histogram")], duration_bucket: [meta("counter")], queue: [meta("gauge")],
		});
		assert.deepEqual((await read("metadata", { metric: "servers" })).data, {});
		assert.deepEqual((await read("metadata", { metric: "duration" }, "GET", "operator")).data,
			{ duration: [meta("gauge"), meta("histogram")] });
		assert.deepEqual((await read("metadata", { metric: "duration", limit_per_metric: 1 }, "GET", "operator")).data,
			{ duration: [meta("gauge")] });
		assert.deepEqual((await read("metadata", { limit: 1 })).data, { duration: [meta("histogram")] });
		const names = await read("labels", interval);
		assert.deepEqual(names.data, ["__name__", "le", "moq_scope", "zone"]);
		assert.equal(names.warnings, undefined);
		const zones = await read("label/zone/values", { "match[]": '{__name__=~"duration.*"}', ...interval }, "POST");
		assert.deepEqual(zones.data, ["east"]);
		assert.deepEqual((await read("label/zone/values", {})).data, ["east", 'west"\\']);
		assert.deepEqual((await read("label/__name__/values", {})).data, ["duration", "duration_bucket", "queue"]);
		const filter = '{zone="' + zones.data[0] + '"}';
		const series = await read("series", [["match[]", filter], ["match[]", "duration"]]);
		assert.equal(series.data.length, 4);
		assert.ok(series.data.every((s) => s.moq_scope === "soak0/api" && s.zone === "east"));
		const classic = 'histogram_quantile(0.5, sum by (le) (rate(duration_bucket' + filter + '[3s])))';
		const native = 'histogram_quantile(0.5, rate(duration' + filter + '[3s]))';
		const instant = (query) => read("query", { query, time: t }, "POST");
		assert.deepEqual((await instant(classic)).data, { resultType: "vector", result: [{ metric: {}, value: [t, "1"] }] });
		const panel = await read("query_range", { query: native, ...interval, step: "1s" });
		assert.equal(panel.data.resultType, "matrix");
		assert.equal(panel.data.result.length, 1);
		assert.deepEqual(panel.data.result[0].values, [[t - 2, "2"], [t - 1, "2"], [t, "2"]]);
		const matrix = await read("query_range", { query: "duration", ...interval, step: "1s" });
		assert.deepEqual(matrix.data, (await instant("duration[3s]")).data);
		const rate = await instant("rate(duration[3s])");
		assert.equal(rate.data.result[0].histogram[1].count, "2");
		assert.equal(rate.data.result[0].histogram[1].sum, "4");
		assert.deepEqual((await instant("2 + 3")).data, { resultType: "scalar", result: [t, "5"] });
		const excluded = await instant("1 / 0");
		assert.deepEqual(excluded.data.result, [t, "NaN"]);
		assert.ok(excluded.warnings.includes("overflow_excluded"));
		for (const [time, want] of [["1700000000.123789", 1700000000.124], ["2024-02-29T07:30:00.123456+07:30", 1709164800.123]]) {
			assert.deepEqual((await read("query", { query: "1", time })).data.result, [want, "1"]);
		}
		const root = async (query, extra = {}) => (await read("query", { query, time: t, ...extra }, "GET", "operator"));
		assert.deepEqual((await root("topk(2, servers)")).data.result.map((s) => s.value[1]), ["8", "2"]);
		const limited = await root("topk(2, servers)", { limit: 1 });
		assert.deepEqual(limited.data.result.map((s) => s.value[1]), ["8"]);
		assert.ok(limited.warnings[0].includes("truncated"));
		const limitedPanel = await read("query_range", { query: "servers", ...interval, step: 1, limit: 1 }, "GET", "operator");
		assert.deepEqual(limitedPanel.data.result.map((s) => s.metric.moq_scope), ["soak2/eu"]);
		assert.ok(limitedPanel.warnings[0].includes("truncated"));
		const ratio = await root('servers{moq_scope="soak2/us"} / ignoring(moq_scope) servers{moq_scope="soak2/eu"}');
		assert.deepEqual(ratio.data.result, [{ metric: {}, value: [t, "4"] }]);
		const wide = (await root("wide")).data.result[0].metric;
		assert.equal(wide.moq_scope.length, 526);
		assert.equal(Object.keys(wide).length, 66);
		for (const query of ["histogram_quantile(0.5, wide_bucket)", 'servers{moq_scope="soak2/us"} / on() group_left(moq_scope) wide']) {
			const result = (await root(query)).data.result;
			assert.ok(result.length && result.every((row) => row.metric.moq_scope === wide.moq_scope));
		}
		const grafana = await read("query_range", { query: "queue", start: t, end: t + 30, step: "14.9999",
			timeout: "1h30m", lookback_delta: "1m30s", stats: "all" });
		assert.deepEqual(grafana.data.result[0].values, [[t, "8"], [t + 15, "8"], [t + 30, "8"]]);
		assert.deepEqual((await read("query", { query: "queue", time: t + 91, lookback_delta: "1m30s" })).data.result, []);
		assert.equal((await read("query_range", { query: "queue", start: t, end: t + 90, step: "1m30s", lookback_delta: "1m" })).data.result[0].values.length, 1);
		const aggregate = await read("query_range", { query: "sum(rate(panel[3s]))", start: t - 1.44, end: t, step: "1ms" }, "GET", "operator");
		assert.equal(aggregate.data.result[0].values.length, 1441);
		for (const [i, [, value]] of aggregate.data.result[0].values.entries()) {
			const intervals = i < 440 ? 1 : i < 1440 ? 2 : 3;
			assert.ok(Math.abs(Number(value) - 100 * intervals / 3) < 1e-10);
		}
		const buckets = (await root("extreme")).data.result[0].histogram[1].buckets;
		assert.equal(buckets[0][1], "-Inf");
		assert.equal(buckets.at(-1)[2], "+Inf");
		const failed = await read("query", { query: "avg_over_time(overflow[3s])", time: t }, "GET", "operator", 422);
		assert.deepEqual(failed, { status: "error", errorType: "execution", error: "overflow" });
		const hist = await root("rate(shared[3s])");
		assert.equal(hist.data.result[0].histogram[1].count, "2");
		assert.ok(hist.warnings.includes("type_mismatch_skipped"));
		assert.equal((await root("max_over_time(shared[3s])")).data.result[0].value[1], "7");
		assert.deepEqual((await root("transition[3s]")).data.result[0].values, [[t - 2, "7"], [t - 1, "8.5"], [t, "8.5"]]);
		assert.deepEqual((await root("changes[3s]")).data.result[0].values, [[t - 2, "2"], [t - 1, "5.5"], [t, "9"]]);
		for (const [op, expected] of [["rate", [2 / 3, 5.5 / 3, 3].map(String)], ["increase", ["2", "5.5", "9"]]]) {
			const changing = await read("query_range", { query: op + "(changes[3s])", ...interval, step: 1 }, "GET", "operator");
			assert.deepEqual(changing.data.result[0].values.map(([, value]) => value), expected);
			assert.deepEqual((await root(op + "(totals[2s])", { time: t - 1 })).data.result, []);
			assert.equal((await root(op + "(totals[2s])")).data.result.length, 1);
		}
		for (const [duration, seconds] of [["1m0s", 60], ["1m30s", 90], ["1h30m", 5400]]) {
			const rate = await root("rate(changes[" + duration + "])");
			assert.equal(Number(rate.data.result[0].value[1]), 9 / seconds);
		}
		await read("query", { query: "rate(changes[1s1m])" }, "GET", "operator", 400);
		await read("query", { query: "rate(changes[1y])" }, "GET", "operator", 422);
		// A short-lived series contributes only the events it actually recorded.
		assert.equal(Number((await root("rate(changes[5m])", { time: t + 200 })).data.result[0].value[1]), 9 / 300);
		const collision = await root("collision");
		assert.deepEqual(collision.data.result, []);
		assert.ok(collision.warnings.includes("overflow_excluded"));
		for (const filter of ['moq_scope="soak2/eu"', 'moq_scope=~"soak2/e.*"', 'moq_scope=~"soak2/eu|soak2/fr"', 'moq_scope=~"soak2/.*u"']) {
			assert.equal((await root("collision{" + filter + "}")).warnings, undefined);
		}
		const increase = "increase(hits[30s])";
		const over = await read("query_range", { query: increase, start: t - 10, end: t, step: 10 }, "GET", "operator");
		assert.deepEqual(over.data.result[0].values.at(-1), [t, "10"]);
		assert.deepEqual((await root(increase)).data.result[0].value, [t, "10"]);
		assert.deepEqual((await root("increase(jobs[3s])")).data.result[0].value, [t, "15"]);
		assert.deepEqual((await root("rate(jobs[3s])")).data.result[0].value, [t, "5"]);
		// Both intervals are wholly in the window, including the first increment.
		assert.deepEqual((await root("increase(flat[2s])")).data.result[0].value, [t, "5"]);
		assert.deepEqual((await root("rate(flat[2s])")).data.result[0].value, [t, "2.5"]);
		const slots = await read("label/slot/values", { "match[]": "dense" }, "GET", "operator");
		assert.equal(slots.data.length, 65);
		const dense = await read("query", { query: "dense", time: t }, "GET", "operator");
		assert.equal(dense.data.result.length, 65);
		assert.ok(dense.data.result.every((row) => row.value[1] === "1"));
		const gap = await read("series", { "match[]": "servers", start: t - 0.8, end: t - 0.2 }, "GET", "operator");
		assert.deepEqual(gap.data, []);
		const gauge = await read("query_range", { query: "queue", ...interval, step: "1" }, "POST");
		assert.deepEqual(gauge.data.result[0].values, [[t - 2, "6"], [t - 1, "7"], [t, "8"]]);
		assert.deepEqual((await instant("queue[3s]")).data, gauge.data);
		await read("query_range", { query: "queue[3s]", ...interval, step: "1" }, "GET", "reader", 422);
		assert.deepEqual((await instant('duration{moq_scope="soak1/api"}')).data.result, []);
		assert.deepEqual((await read("label/secret/values", {})).data, []);
		assert.deepEqual((await read("label/secret/values", {}, "GET", "operator")).data, ["private"]);
		for (const route of ["metadata", "labels", "label/zone/values", "series", "query", "query_range"]) {
			await read(route, {}, "GET", "", 401);
			await read(route, {}, "POST", "writer", 403);
		}
		assert.deepEqual(await read("nonexistent", {}, "GET", "", 401), await read("query", {}, "GET", "", 401));
		await read("series", {}, "GET", "reader", 400);
		for (const route of ["metadata", "labels"]) {
			assert.equal((await read(route, { end: 1 }, "GET", "reader", 422)).error, "resolution_unavailable");
		}
		await read("query", { query: "queue", time: 1 }, "GET", "reader", 422).then((r) => assert.equal(r.error, "resolution_unavailable"));
		await read("labels", { start: 0 }, "GET", "reader", 422).then((r) => assert.equal(r.error, "resolution_unavailable"));
		await read("query_range", { query: "queue", ...interval, step: "0" }, "GET", "reader", 400);
		await read("query_range", { query: "queue", start: 1, end: 10081, step: "1" }, "GET", "reader", 422);
		const subset = await read("series", { "match[]": filter, limit: "2" });
		assert.equal(subset.data.length, 2);
		assert.ok(subset.warnings[0].includes("truncated"));
		assert.deepEqual((await read("label/zone/values", { limit: "1" })).data, ["east"]);
		await read("labels", { "match[]": "sum(queue)" }, "GET", "reader", 400);
		assert.equal((await health(server)).readers, 0);
		await finish(server, source);
	}
}
