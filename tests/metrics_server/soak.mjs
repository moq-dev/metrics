// Holds the native server at 100,000 samples a second, with queries, a live reader and compaction beside them, and kills it
// on the way. `just soak` runs this, and the README of `metrics_server` has what it said.
import assert from "node:assert/strict";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { answer, clean, fresh, growth, health, load, prepare, start, stop, ticks } from "./host.mjs";

const seconds = Number(process.argv[2] ?? 300);
assert.ok(seconds >= 60, "a soak takes a minute at least");
const LOAD = { series: 10_000, tenants: 10, every: 100, readers: 1 };
const SETTINGS = [
	"--hot-ms", "120000", "--flush-ms", "5000", "--compact-every-ms", "5000", "--ring-bytes", String(4 * 2 ** 30),
	"--max-series", "100000", "--max-series-per-scope", "20000", ...load(LOAD),
];

const sorted = (values) => [...values].sort((one, two) => one - two);
const quantile = (values, part) => sorted(values)[Math.max(0, Math.ceil(values.length * part) - 1)];
const memory = (server) => Number(/VmRSS:\s+(\d+)/.exec(readFileSync(`/proc/${server.child.pid}/status`, "utf8"))[1]) / 1024;
const sizeOf = (path) => readdirSync(path, { withFileTypes: true, recursive: true }).filter((entry) => entry.isFile()).reduce((sum, entry) => sum + statSync(join(entry.parentPath, entry.name)).size, 0);

const [took, rss] = [[], []];
/** Asks as dashboards do, each second, and holds every answer against the load. */
async function watch(server, until) {
	while (Date.now() < until) {
		const next = Date.now() + 1000;
		const to = Math.floor((Date.now() - 1000) / 1000) * 1000;
		const tenant = Math.floor(Math.random() * LOAD.tenants);
		const queries = [
			[`metrics('soak${tenant}/**', 'frames') | increase(1s) | sum by (region)`, 30],
			[`metrics('soak${tenant}/**', 'frames') | rate(10s) | sum by (instance) | topk(10, value)`, 10],
			[`metrics('soak${tenant}/**', 'load') | raw | max by (region)`, 60],
		];
		const answers = await Promise.all(queries.map(async ([query, span]) => {
			const began = performance.now();
			const body = await answer(server, query, to - span * 1000, to);
			took.push(performance.now() - began);
			assert.ok(body.quality.exact, JSON.stringify(body.quality));
			return body;
		}));
		const want = growth(tenant, LOAD);
		for (const { labels, points } of answers[0].series) for (const [at, value] of points) if (at > server.from) assert.equal(value, want[labels.region] * 10, `${labels.region} at ${at}`);
		rss.push(memory(server));
		await sleep(Math.max(0, next - Date.now()));
	}
}

prepare();
try {
	const data = fresh("data");
	let server = await start("soak", data, ...SETTINGS);
	server.from = Date.now() + 2000;
	await sleep(3000);
	await watch(server, Date.now() + seconds * 600);
	const from = Math.floor(Date.now() / 1000) * 1000 - 10_000;
	const known = await ticks(server, from, Date.now(), LOAD);
	assert.ok(known.length > 80, `only ${known.length} ticks`);
	const first = server;
	first.stats = await health(server);
	server.child.kill("SIGKILL");
	await server.ended;
	const began = performance.now();
	server = await start("soak", data, ...SETTINGS);
	const recovery = performance.now() - began;
	const back = new Set(await ticks(server, from, Date.now(), LOAD));
	assert.ok(known.every((at) => back.has(at)), "a tick that was acknowledged is gone");
	server.from = Date.now() + 2000;
	await sleep(3000);
	await watch(server, Date.now() + seconds * 400);
	const stats = await health(server);
	await stop(server);

	const samples = first.stats.samples + stats.samples;
	const lines = (said) => said.split("\n").filter((line) => line.includes("soak:"));
	for (const line of [...lines(first.said), "killed", ...lines(server.said)]) console.log(line);
	const total = (name) => first.stats[name] + stats[name];
	console.log(`samples ${samples}, flushes ${total("flushes")}, compactions ${total("compactions")}, refused ${total("refused")}, queries ${took.length}`);
	console.log(`recovery ${recovery.toFixed(0)} ms, of ${known.length} known ticks none is gone`);
	console.log(`query p50 ${quantile(took, 0.5).toFixed(0)} ms, p99 ${quantile(took, 0.99).toFixed(0)} ms, max ${quantile(took, 1).toFixed(0)} ms`);
	console.log(`RSS p50 ${quantile(rss, 0.5).toFixed(0)} MiB, max ${quantile(rss, 1).toFixed(0)} MiB, ring ${(stats.ring_bytes / 2 ** 20).toFixed(0)} MiB, ${((stats.ring_bytes) / (Math.min(120, seconds * 0.4) * 100_000)).toFixed(1)} bytes a sample`);
	const stored = sizeOf(join(data, "blocks"));
	console.log(`blocks ${(stored / 2 ** 20).toFixed(0)} MiB, ${(stored / samples).toFixed(2)} bytes a sample with the 1m tier`);
} finally {
	clean();
}
