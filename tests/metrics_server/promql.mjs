// Replay a frame log of SDK-encoded samples through the real store. This works even
// on a server with no network ingest adapter, before and after a flush.
import assert from "node:assert/strict";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { load } from "../../js/metrics/generated/index.mjs";
import { ask, call, fresh, health, start, stop } from "./host.mjs";

function record(time, frames) {
	const u32 = (n) => { const b = Buffer.alloc(4); b.writeUInt32LE(n >>> 0); return b; };
	const u64 = (n) => { const b = Buffer.alloc(8); b.writeBigUInt64LE(BigInt(n)); return b; };
	const sized = (b) => Buffer.concat([u32(b.length), b]);
	const relay = Buffer.concat([u64(1), Buffer.from([0, 1]), u32(0)]);
	const payload = Buffer.concat([u64(1), u64(time), sized(relay), Buffer.of(0), u32(frames.length), ...frames.map(sized)]);
	let crc = -1;
	for (const byte of payload) {
		crc ^= byte;
		for (let bit = 0; bit < 8; bit++) crc = (crc >>> 1) ^ ((crc & 1) ? 0x82f63b78 : 0);
	}
	return Buffer.concat([u32(payload.length), u32(~payload.length), payload, u32(~crc)]);
}

async function sampleLog(data, time, populate) {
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
		const samples = ages.map((ago, i) => sdk.BatchSample.make({
			timestamp_ms: BigInt(time - Math.round(1000 * ago)), start_ms: types.Option_u64.make("None", {}), labels: labels({}),
			kind: wire.SeriesKind.make(kind, { window_ms: 1000n }), value: value(ago, i),
		}));
		frames.push(api.copyBytes(ok(sdk.encode_batch(1n, BigInt(frames.length + 1), text(scope), text(name), labels(pairs),
			types.Vec_metrics_sdk_api_BatchSample.make(samples), types.Vec_metrics_sdk_api_BatchEvent.make([])))));
	});
	const histogram = (values, scale) => sdk.BatchValue.make("Histogram", {
		_0: ok(sdk.sketch_histogram(api.copy(new Uint8Array(values.buffer)), scale, 160)),
	});
	populate(add, sdk, histogram);
	mkdirSync(join(data, "log"), { recursive: true });
	writeFileSync(join(data, "log", "00000000000000000001.log"), record(time, frames));
}

// One observation per bucket. A range of 6,400 steps repeats this histogram
// often enough to exceed even a 16 MiB TCP send buffer.
export function wideHistogram(data, time) {
	return sampleLog(data, time, (add, sdk, histogram) => {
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
	// More than 65,536 points, but only 65 distinct label sets.
	const dense = Array.from({ length: 1024 }, (_, i) => (1023 - i) / 1000);
	for (let i = 0; i < 65; i++) add("soak2/api", "dense", { slot: String(i) }, "GaugeInt", gauge(1n), dense);
}

export async function lossMarks() {
	for (const refused of ["soak1/api", "soak0/other"]) {
		const data = fresh("loss");
		const startMs = Math.floor(Date.now() / 1000) * 1000;
		await sampleLog(data, startMs, (add, sdk) => {
			const gauge = (n) => () => sdk.BatchValue.make("GaugeInt", { _0: n });
			add("soak0/api", "load", {}, "GaugeInt", gauge(7n), [0]);
			add(refused, "load", {}, "GaugeInt", gauge(8n), [0]);
		});
		for (const source of ["ring", "blocks"]) {
			const server = await start("serve", data, "--max-children-per-prefix", "1");
			const end = Math.ceil((await health(server)).now_ms / 1000);
			const params = new URLSearchParams({ query: "load", start: startMs / 1000, end, step: 1 });
			const shed = ["cardinality_shed"];
			const own = refused === "soak0/other";
			for (const token of ["reader", "operator"]) {
				const { status, body, text } = await call(server, "GET", "/api/v1/query_range?" + params, { token });
				assert.equal(status, 200, text);
				assert.deepEqual(body.data.result.map((row) => row.values[0]), [[startMs / 1000, "7"]], source);
				assert.deepEqual(body.warnings, own || token === "operator" ? shed : undefined, source);
			}
			const native = await ask(server, "metrics('soak0/**', 'load') | raw | sum", startMs, end * 1000 + 1, { token: "reader" });
			assert.equal(native.status, 200, native.text);
			assert.deepEqual(native.body.quality.flags, own ? shed : [], source);
			await stop(server);
		}
	}
}

export async function dashboard() {
	const data = fresh("dashboard");
	const t = Math.floor(Date.now() / 1000) - 2 + 0.007;
	await sampleLog(data, Math.round(t * 1000), dashboardData);
	for (const source of ["ring", "blocks"]) {
		const server = await start("serve", data);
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
		const ratio = await root('servers{moq_scope="soak2/us"} / ignoring(moq_scope) servers{moq_scope="soak2/eu"}');
		assert.deepEqual(ratio.data.result, [{ metric: {}, value: [t, "4"] }]);
		const wide = (await root("wide")).data.result[0].metric;
		assert.equal(wide.moq_scope.length, 526);
		assert.equal(Object.keys(wide).length, 66);
		for (const query of ["histogram_quantile(0.5, wide_bucket)", 'servers{moq_scope="soak2/us"} / on() group_left(moq_scope) wide']) {
			const result = (await root(query)).data.result;
			assert.ok(result.length && result.every((row) => row.metric.moq_scope === wide.moq_scope));
		}
		const collision = await root("collision");
		assert.deepEqual(collision.data.result, []);
		assert.ok(collision.warnings.includes("overflow_excluded"));
		const increase = "increase(hits[30s])";
		const over = await read("query_range", { query: increase, start: t - 10, end: t, step: 10 }, "GET", "operator");
		assert.deepEqual(over.data.result[0].values.at(-1), [t, "15"]);
		assert.deepEqual((await root(increase)).data.result[0].value, [t, "15"]);
		assert.deepEqual((await root("increase(jobs[3s])")).data.result[0].value, [t, "15"]);
		assert.deepEqual((await root("rate(jobs[3s])")).data.result[0].value, [t, "5"]);
		// Stored increments 5,0 correspond to the flat Prometheus counter 5,5.
		for (const op of ["increase", "rate"]) assert.deepEqual((await root(op + "(flat[2s])")).data.result[0].value, [t, "0"]);
		const slots = await read("label/slot/values", { "match[]": "dense" }, "GET", "operator");
		assert.equal(slots.data.length, 65);
		await read("query", { query: "dense", time: t }, "GET", "operator", 422);
		const gap = await read("series", { "match[]": "servers", start: t - 0.8, end: t - 0.2 }, "GET", "operator");
		assert.deepEqual(gap.data, []);
		const gauge = await read("query_range", { query: "queue", ...interval, step: "1" }, "POST");
		assert.deepEqual(gauge.data.result[0].values, [[t - 2, "6"], [t - 1, "7"], [t, "8"]]);
		assert.deepEqual((await instant("queue[3s]")).data, gauge.data);
		await read("query_range", { query: "queue[3s]", ...interval, step: "1" }, "GET", "reader", 422);
		assert.deepEqual((await instant('duration{moq_scope="soak1/api"}')).data.result, []);
		assert.deepEqual((await read("label/secret/values", {})).data, []);
		assert.deepEqual((await read("label/secret/values", {}, "GET", "operator")).data, ["private"]);
		for (const route of ["labels", "label/zone/values", "series", "query", "query_range"]) {
			await read(route, {}, "GET", "", 401);
			await read(route, {}, "POST", "writer", 403);
		}
		await read("series", {}, "GET", "reader", 400);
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
		await stop(server);
	}
}
