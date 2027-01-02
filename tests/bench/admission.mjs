// Run under quest gate with the two release binaries as arguments.
// One keep-alive TLS connection per closed-loop client. Measure until the
// probe completes, then drain the saturating clients outside the interval.
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { join } from "node:path";
import { Agent, request } from "node:https";
import { CERTS, clean, fresh, health, prepare, read, run, stop } from "../metrics_server/host.mjs";
import { encodeFrames } from "../metrics_server/promql.mjs";

function batch(frame, id) {
	const bytes = [];
	while (id >= 128) {
		bytes.push(128 | (id & 127));
		id >>>= 7;
	}
	return Buffer.concat([frame.subarray(0, 21), Buffer.from([...bytes, id]), frame.subarray(22)]);
}

async function pair(binary, ingest, pressure) {
	const data = scratch ? join(scratch, String(sequence++)) : fresh("bench");
	const server = await run(["serve", "--listen", "127.0.0.1:0", "--data-dir", data, "--cert-dir", CERTS,
		"--durability", "frame-log", "--workers", "1"], data, undefined, binary);
	const time = Math.floor((await health(server)).now_ms / 1000) * 1000 - 1000;
	const frames = await encodeFrames(time, (add, sdk) => {
		for (const tenant of [0, 1]) add(`soak${tenant}/api`, "hits", {}, "DeltaCounterInt",
			() => sdk.BatchValue.make("CounterInt", { _0: 1n }), [0]);
	});
	const ca = read("root.pem");
	const agents = [];
	function client(id, tenant) {
		const agent = new Agent({ keepAlive: true, maxSockets: 1 });
		agents.push(agent);
		const query = JSON.stringify({ query: `metrics('soak${tenant}/**', 'hits') | increase(1s) | sum | every 1s`, start_ms: time, end_ms: time + 1 });
		let next = 1;
		return (push = ingest) => new Promise((resolve, reject) => {
			const body = push ? batch(frames[tenant].frame, next++) : query;
			const token = (tenant ? "other-" : "") + (push ? "writer" : "reader");
			const headers = { authorization: "Bearer " + token, "content-length": body.length };
			if (push) {
				headers["content-type"] = "application/x-moq-metrics-v4";
				headers["x-moq-emitter-id"] = "bench" + id;
			}
			const req = request({ host: "127.0.0.1", servername: "localhost", port: server.port, method: "POST",
				path: push ? "/v1/ingest" : "/v1/query", headers, ca, agent }, (res) => {
				let text = "";
				res.on("data", (part) => { text += part; });
				res.on("end", () => {
					const body = JSON.parse(text);
					assert.equal(res.statusCode, 200, text);
					if (push) assert.equal(body.accepted_samples, 1, text);
					else assert.ok(body.series[0].points.length, text);
					resolve();
				});
			});
			req.on("error", reject);
			req.end(body);
		});
	}
	const probe = client(0, pressure > 0 ? 1 : 0);
	const peers = Array.from({ length: Math.abs(pressure) }, (_, i) => client(i + 1, 0));
	await Promise.all([probe, ...peers].map(async (send) => {
		await send(true);
		for (let i = 0; i < 40; i++) await send();
	}));
	let running = true;
	let saturated = 0;
	const times = [];
	const start = performance.now();
	const others = peers.map(async (send) => {
		while (running) {
			await send();
			if (running) saturated++;
		}
	});
	for (let i = 0; i < 1000; i++) {
		const before = performance.now();
		await probe();
		times.push(performance.now() - before);
	}
	const seconds = (performance.now() - start) / 1000;
	running = false;
	await Promise.all(others);
	for (const agent of agents) agent.destroy();
	await stop(server);
	return [Math.round(times.length / seconds), Math.round(times.sort((a, b) => a - b)[500] * 1000), Math.round((times.length + saturated) / seconds)];
}

// Set BENCH_DIR to a tmpfs directory to isolate scheduling from disk flush latency.
let sequence = 0;
const scratch = process.env.BENCH_DIR && mkdtempSync(join(process.env.BENCH_DIR, "admission-"));
const bins = process.argv.slice(2);
assert.equal(bins.length, 2);
prepare();
try {
	for (const ingest of [false, true]) for (const pressure of [0, -8, 8]) {
		// Negative pressure puts all clients on the same tenant.
		const results = bins.map(() => []);
		for (let i = 0; i < 9; i++) for (const n of (i % 2 ? [1, 0] : [0, 1])) {
			const result = await pair(bins[n], ingest, pressure);
			results[n].push(result);
			console.log(ingest ? "ingest" : "query", pressure, bins[n], ...result);
		}
		for (const [n, runs] of results.entries()) {
			const stats = runs[0].map((_, j) => {
				const sorted = runs.map((r) => r[j]).sort((a, b) => a - b);
				return `${sorted[4]} (${sorted[0]}–${sorted[8]})`;
			});
			console.log("median (range), probe/s, p50 µs, total/s", ingest ? "ingest" : "query", pressure, bins[n], ...stats);
		}
	}
} finally {
	clean();
	if (scratch) rmSync(scratch, { recursive: true, force: true });
}
