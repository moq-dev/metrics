// Exercise the authenticated writer over TLS. All protobuf field numbers here
// are from io.prometheus.write.v2, independently of the server's decoder.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { test } from "node:test";
import { connect } from "node:tls";
import { zstdCompressSync } from "node:zlib";
import { answer, call, fresh, health, read, start, stop } from "./host.mjs";

const path = "/api/v1/write";
const media = "application/x-protobuf;proto=io.prometheus.write.v2.Request";
const version = "x-prometheus-remote-write-version";
const headers = { "content-type": media, "content-encoding": "snappy", [version]: "2.0.0" };
const send = (server, body, extra = {}, token = "writer") => call(server, "POST", path, { token, body, headers: { ...headers, ...extra } });
const write = (server, data, token) => send(server, zstdCompressSync(data), { "content-encoding": "zstd" }, token);
const capture = (name) => Buffer.from(readFileSync(new URL(`../metrics_prom/${name}.hex`, import.meta.url), "utf8").trim(), "hex");

function written(reply, status, samples, histograms = 0) {
	assert.equal(reply.status, status, reply.text);
	for (const [what, n] of Object.entries({ samples, histograms, exemplars: 0 })) {
		assert.equal(reply.headers[`x-prometheus-remote-write-${what}-written`], String(n), reply.text);
	}
	if (status === 204) assert.equal(reply.text, "");
}

function varint(n) {
	if (n === -1) return [...Array(9).fill(255), 1];
	const bytes = [];
	for (; n >= 128; n = Math.floor(n / 128)) bytes.push(128 + n % 128);
	return [...bytes, n];
}
const bytes = (field, data) => [field * 8 + 2, ...varint(data.length), ...data];
const number = (field, n) => [field * 8, ...varint(n)];
const fixed = (value, field = 1) => {
	const data = Buffer.alloc(8);
	if (typeof value === "bigint") data.writeBigUInt64LE(value);
	else data.writeDoubleLE(value);
	return [field * 8 + 1, ...data];
};
function request(...series) {
	const names = ["", "__name__", "moq_scope"];
	const index = new Map(names.map((name, i) => [name, i]));
	const symbol = (text) => {
		if (!index.has(text)) index.set(text, names.push(text) - 1);
		return index.get(text);
	};
	const records = series.flatMap(({ name, scope, points, kind = 2, native = kind === 3, exemplars = false, tags = {} }) => {
		const labels = [1, symbol(name)];
		if (scope) labels.push(2, symbol(scope));
		for (const [key, value] of Object.entries(tags)) labels.push(symbol(key), symbol(value));
		const data = points.flatMap(([time, value, start]) => native
			? bytes(3, [...typeof value === "bigint" ? fixed(value, 3) : [...number(1, value), ...number(6, value)], ...number(15, time)])
			: bytes(2, [...fixed(value), ...number(2, time), ...number(3, start ?? 0)]));
		return bytes(5, [...bytes(1, labels.flatMap(varint)), ...data, ...bytes(5, number(1, kind)), ...exemplars ? bytes(4, []) : []]);
	});
	return Buffer.from([...names.flatMap((s) => bytes(4, Buffer.from(s))), ...records]);
}

// Inspect only trusted output from the pinned Prometheus, before forwarding it.
function inspect(block) {
	let at = 0;
	const read = () => {
		let n = 0;
		for (let weight = 1; ; weight *= 128) {
			const byte = block.readUInt8(at++);
			n += weight * (byte & 127);
			if (byte < 128) return n;
		}
	};
	const size = read();
	const out = [];
	while (at < block.length) {
		const tag = block[at++];
		let n = tag >> 2;
		if (!(tag & 3)) {
			if (n >= 60) {
				const width = n - 59;
				n = block.readUIntLE(at, width);
				at += width;
			}
			out.push(...block.subarray(at, at + n + 1));
			at += n + 1;
		} else {
			const width = [0, 1, 2, 4][tag & 3];
			const offset = block.readUIntLE(at, width) + (width === 1 ? (tag & 224) << 3 : 0);
			at += width;
			for (let i = width === 1 ? (n & 7) + 4 : n + 1; i; i--) out.push(out.at(-offset));
		}
	}
	assert.equal(out.length, size);
	return Buffer.from(out);
}

async function listen(server) {
	server.listen(0, "127.0.0.1");
	await once(server, "listening");
	return `127.0.0.1:${server.address().port}`;
}

// The scrape includes a valid counter with an observable start and an invalid
// gauge. Forward the actual send, including its Snappy block and metadata.
async function prometheus() {
	const server = await start("serve", fresh("live"));
	const created = Math.floor((await health(server)).now_ms / 1000) - 10;
	const target = createServer((_, res) => {
		res.setHeader("Content-Type", "application/openmetrics-text;version=1.0.0;charset=utf-8");
		res.end(`# TYPE demo counter\ndemo_total 42\ndemo_created ${created}\n# TYPE invalid gauge\ninvalid +Inf\n# EOF\n`);
	});
	const address = await listen(target);
	const { promise, resolve, reject } = Promise.withResolvers();
	const receiver = createServer(async (req, res) => {
		try {
			const chunks = [];
			for await (const part of req) chunks.push(part);
			const block = Buffer.concat(chunks);
			assert.equal(req.url, path);
			assert.equal(req.method, "POST");
			assert.equal(req.headers[version], "2.0.0");
			assert.equal(req.headers["content-type"], media);
			assert.equal(req.headers["content-encoding"], "snappy");
			assert.equal(req.headers.authorization, "Bearer writer");
			const data = inspect(block);
			assert.ok(data.includes(Buffer.from("demo_total")));
			assert.ok(data.includes(Buffer.from(number(3, created * 1000))), "counter start");
			assert.ok(data.includes(Buffer.from(bytes(5, number(1, 1)))), "counter metadata");
			const reply = await call(server, req.method, req.url, { body: block, headers: req.headers });
			written(reply, 400, 1);
			assert.equal(reply.body.drops.invalid_value, 1);
			res.writeHead(reply.status, reply.headers).end(reply.text);
			resolve(data);
		} catch (error) {
			res.writeHead(400).end();
			reject(error);
		}
	});
	const endpoint = await listen(receiver);
	const config = fresh("prometheus");
	writeFileSync(config, `global:
  scrape_interval: 1s
  scrape_timeout: 1s
scrape_configs:
  - job_name: test
    static_configs:
      - targets: ['${address}']
remote_write:
  - url: http://${endpoint}${path}
    authorization: {credentials: writer}
    protobuf_message: io.prometheus.write.v2.Request
    queue_config: {batch_send_deadline: 10ms, max_shards: 1}
    write_relabel_configs:
      - {source_labels: [__name__], regex: demo_total|invalid, action: keep}
`);
	const child = spawn("prometheus", ["--enable-feature=st-storage,metadata-wal-records", "--web.listen-address=127.0.0.1:0", "--storage.tsdb.path=" + fresh("tsdb"), "--config.file=" + config]);
	let logs = "";
	child.stderr.on("data", (s) => logs += s);
	child.on("error", reject);
	const closed = once(child, "close");
	closed.then(() => reject(new Error(logs)));
	let raw;
	try {
		raw = await promise;
	} finally {
		child.kill("SIGKILL");
		await closed;
		receiver.close();
		target.close();
	}
	written(await write(server, raw), 400, 1);
	const now = (await health(server)).now_ms;
	const result = await answer(server, "metrics('soak0', 'demo_total') | increase(1m) | sum | every 1s", created * 1000, now + 1001);
	assert.ok(result.series.flatMap((s) => s.points).some(([, n]) => n === 42), JSON.stringify(result));
	await stop(server);
}

export function remoteWrite() {
	test("two maximum PRW2 uploads leave other namespaces available", async () => {
		const server = await start("serve", fresh("uploads"), "--workers", "1");
		const peers = [];
		for (const token of ["writer", "sub-writer"]) {
			const socket = connect({ host: "127.0.0.1", port: server.port, ca: read("root.pem"), servername: "localhost" });
			await once(socket, "secureConnect");
			socket.write(`POST ${path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer ${token}\r\nContent-Type: ${media}\r\nContent-Encoding: snappy\r\n${version}: 2.0.0\r\nContent-Length: ${8 << 20}\r\n\r\nx`);
			peers.push(socket);
		}
		const t = (await health(server)).now_ms;
		const data = request({ name: "allowed", points: [[t, 1]] });
		assert.equal((await write(server, data)).status, 503);
		written(await write(server, data, "other-writer"), 204, 1);
		for (const socket of peers) socket.destroy();
		await stop(server);
	});
	test("Prometheus 3.x sends a bad gauge beside a counter. A zstd replay counts once", prometheus);
	test("negotiation, limits, authorization and PRW1 refuse before writing", async () => {
		const server = await start("serve", fresh("negative"));
		const data = capture("vmagent");
		for (const value of ["0.1.0", "1.0.0", "2.0", "2.0.0, 2.0.0", "", "3.0.0"]) {
			assert.equal((await send(server, data, { [version]: value })).status, 415);
		}
		assert.equal((await call(server, "POST", path, { token: "writer", body: data, headers: { "content-type": media, "content-encoding": "snappy" } })).status, 415);
		assert.equal((await write(server, data)).status, 415);
		for (const type of ["application/x-protobuf", media + ";proto=bad", "text/plain"]) {
			assert.equal((await send(server, data, { "content-type": type })).status, 415);
		}
		assert.equal((await send(server, data, { "content-encoding": "gzip" })).status, 415);
		assert.equal((await send(server, Buffer.from(varint((8 << 20) + 1)))).status, 413);
		assert.equal((await write(server, Buffer.alloc((8 << 20) + 1))).status, 413);
		written(await send(server, Buffer.from([4, 1, 0])), 400, 0);
		for (const [scope, name] of [["soak1", "hits"], [".self", "hits"], ["soak0", "moq.hits"]]) {
			const points = [[Date.now(), 1]];
			written(await write(server, request({ name: "valid", points }, { name, scope, points })), 403, 0);
		}
		assert.equal((await health(server)).samples, 0);
		await stop(server);
	});
	test("idle summary quantiles and absent series do not discard their neighbours", async () => {
		const server = await start("serve", fresh("idle"));
		const t = Math.floor((await health(server)).now_ms / 1000) * 1000;
		const raw = request(
			{ name: "idle", kind: 5, tags: { quantile: "0.5" }, points: [[t, NaN]] },
			{ name: "missing", kind: 0, points: [[t, 0x7ff0000000000002n]] },
			{ name: "present", points: [[t, 13]] },
		);
		for (const reply of [await write(server, raw), await write(server, raw)]) {
			written(reply, 204, 3);
			assert.equal(reply.headers["x-moq-no-value-samples"], "1");
		}
		const gauge = await answer(server, "metrics('soak0', 'present') | raw | sum | every 1s", t, t + 1);
		assert.deepEqual(gauge.series.flatMap((s) => s.points), [[t, 13]]);
		assert.deepEqual(gauge.quality.flags, []);
		await stop(server);
	});
	test("the default Prometheus send size fits label-heavy container metrics", async () => {
		const server = await start("serve", fresh("containers"));
		const t = (await health(server)).now_ms;
		const common = Object.fromEntries(Array.from({ length: 13 }, (_, i) => [`label_${i}`, "x".repeat(36)]));
		const raw = request(...Array.from({ length: 2000 }, (_, i) => ({
			name: "container_memory_usage_bytes",
			points: [[t, i]],
			tags: { ...common, id: "/docker/" + String(i).padStart(64, "0"), image: "sha256:" + "a".repeat(64), name: "container-" + i },
		})));
		written(await write(server, raw), 204, 2000);
		assert.equal((await health(server)).samples, 2000);
		await stop(server);
	});
	test("non-finite values and negative counters are counted, stale markers end the series", async () => {
		const server = await start("serve", fresh("drops"));
		const t = Math.floor((await health(server)).now_ms / 1000) * 1000;
		const points = [[t - 2000, 3], [t - 1000, 0x7ff0000000000002n]];
		const reply = await write(server, request({ name: "g", points }, { name: "bad", kind: 1, points: [[t, NaN], [t, Infinity], [t, -Infinity], [t, -1]] }));
		written(reply, 400, 2);
		assert.equal(reply.body.drops.rolled_back, undefined);
		assert.equal((await health(server)).samples, 2);
		assert.equal(reply.body.drops.invalid_value, 3);
		assert.equal(reply.body.drops.negative_counter, 1);
		const gauge = await answer(server, "metrics('soak0', 'g') | raw | sum | every 1s | stale 30s", t - 2000, t + 1);
		assert.deepEqual(gauge.series.flatMap((s) => s.points), [[t - 2000, 3]]);
		const histogram = request({ name: "latency", kind: 3, points: [[t, 2]], exemplars: true });
		for (const reply of [await write(server, histogram), await write(server, histogram)]) {
			written(reply, 400, 0, 1);
			assert.equal(reply.body.drops.exemplars, 1);
		}
		const mixed = request(
			{ name: "latency", kind: 3, points: [[t + 1, 3], [t + 3600000, 5]] },
			{ name: "latency", kind: 3, native: false, points: [[t + 3600000, 0x7ff0000000000002n]] },
			{ name: "latency", kind: 3, points: [[t + 3600000, 0x7ff0000000000002n]] },
			{ name: "ok", points: [[t, 11]] },
		);
		for (const reply of [await write(server, mixed), await write(server, mixed)]) {
			written(reply, 400, 1, 1);
			assert.equal(reply.body.drops.future, 3);
		}
		const past = { name: "archived", kind: 3, points: [[t - 3600000, 4]] };
		written(await write(server, request(past)), 204, 0, 1);
		const overlap = await write(server, request(past, { name: "recent", points: [[t, 9]] }));
		written(overlap, 400, 1);
		assert.equal(overlap.body.drops.late, 1);
		const future = await write(server, request({ name: "future", points: [[t + 3600000, 4]] }));
		written(future, 400, 0);
		assert.equal(future.body.drops.future, 1);
		const bad = await write(server, request({ name: "negative", kind: 1, points: [[t, -1]] }));
		written(bad, 400, 0);
		assert.equal(bad.body.drops.negative_counter, 1);
		await stop(server);
	});
	test("parser losses keep their own scopes and intervals through queries and recovery", async () => {
		const dir = fresh("marked");
		let server = await start("serve", dir);
		const t = Math.floor((await health(server)).now_ms / 1000) * 1000 - 2000;
		const past = t - 3600000;
		const scope = "soak0/api";
		const data = request(
			{ scope, name: "level", points: [[past, 1], [t, 2]] },
			{ scope, name: "broken", points: [[past + 1000, Infinity], [past, -Infinity]] },
			{ scope, name: "x".repeat(257), points: [[t, 42]] },
			{ scope: "soak0/web", name: "other", kind: 1, points: [[t, -1]] },
		);
		const mismatch = ["type_mismatch_skipped"];
		const shed = ["cardinality_shed"];
		const native = async (name, time, flags) => {
			const result = await answer(server, `metrics('${name}', 'level') | raw | sum | every 1s | stale 1s`, time, time + 1);
			assert.deepEqual(result.quality.flags, flags, JSON.stringify(result));
			assert.deepEqual(result.quality.scopes.map((s) => s.scope), flags.length ? [name] : []);
		};
		const prom = async (name, time, flags, token = "reader") => {
			const params = new URLSearchParams({ query: `level{moq_scope="${name}"}`, time: time / 1000 });
			const result = await call(server, "GET", "/api/v1/query?" + params, { token });
			assert.equal(result.status, 200, result.text);
			assert.deepEqual(result.body.warnings ?? [], flags, result.text);
		};
		const check = async () => {
			for (const read of [native, prom]) {
				await read(scope, past - 1000, []);
				await read(scope, past, mismatch);
				await read(scope, past + 1000, mismatch);
				await read(scope, past + 302000, []);
				await read(scope, t, shed);
				await read("soak0/web", t, mismatch);
				for (const name of ["soak0", "soak0/api/child", "soak0/other"]) await read(name, t, []);
			}
			await prom(scope, t, [], "other-reader");
			const interval = { start: t / 1000 - 1, end: t / 1000 };
			for (const [filter, flags] of [
				['moq_scope!="soak0/web"', shed],
				['moq_scope!~"soak0/(web|test)"', shed],
				['moq_scope=~"soak0/.*",moq_scope!="soak0/api"', mismatch],
				['moq_scope=~"soak0/(api|test)"', shed],
				['moq_scope!~"soak0/(web|api)"', []],
			]) {
				const query = `level{${filter}}`;
				for (const [route, args] of [
					["query", { query, time: t / 1000 }],
					["query_range", { query, ...interval, step: 1 }],
					["series", { "match[]": query, ...interval }],
				]) {
					const path = "/api/v1/" + route + "?" + new URLSearchParams(args);
					const result = await call(server, "GET", path, { token: "reader" });
					assert.equal(result.status, 200, result.text);
					assert.deepEqual(result.body.warnings ?? [], flags, path + " " + result.text);
				}
			}
		};
		for (const reply of [await write(server, data), await write(server, data)]) written(reply, 400, 2);
		assert.equal((await health(server)).unflushed_records, 1);
		await check();
		await stop(server);
		server = await start("serve", dir);
		written(await write(server, data), 400, 0);
		await check();
		await stop(server);
	});
	test("outlying and invalid drop timestamps use the collector clock", async () => {
		const server = await start("serve", fresh("clock"));
		const t = Math.floor((await health(server)).now_ms / 1000) * 1000;
		const data = request(
			{ name: "good", points: [[t, 1]] },
			{ name: "bad", points: [[-1, 1], [0, Infinity], [t + 3600000, Infinity]] },
		);
		const reply = await write(server, data);
		written(reply, 400, 1);
		assert.equal(reply.body.drops.timestamp, 1);
		assert.equal(reply.body.drops.invalid_value, 2);
		const query = "metrics('soak0', 'good') | raw | sum | every 1s | stale 1s";
		const end = Math.ceil((await health(server)).now_ms / 1000) * 1000 + 1;
		assert.deepEqual((await answer(server, query, t, end)).quality.flags.sort(), ["late_or_lagged", "type_mismatch_skipped"]);
		for (const when of [t - 3600000, t + 3600000]) {
			assert.deepEqual((await answer(server, query, when, when + 1)).quality.flags, []);
		}
		await stop(server);
	});
	test("the loss scope budget applies before appending and equal intervals share a footer", async () => {
		const dir = fresh("loss-budget");
		const server = await start("serve", dir);
		const t = Math.floor((await health(server)).now_ms / 1000) * 1000;
		const good = { name: "good", points: [[t, 7]] };
		const loss = Array.from({ length: 1025 }, (_, i) => ({
			scope: "soak0/bad" + i, name: "bad", points: [[t, Infinity], [t, -Infinity]],
		}));
		written(await write(server, request(good, ...loss)), 413, 0);
		assert.equal((await health(server)).unflushed_records, 0);
		loss.pop();
		const raw = request(good, ...loss);
		for (const reply of [await write(server, raw), await write(server, raw)]) {
			written(reply, 400, 1);
			assert.equal(reply.body.drops.invalid_value, 2048);
		}
		const result = await answer(server, "metrics('soak0/**', 'good') | raw | sum | every 1s", t, t + 1);
		assert.equal(result.quality.scopes.length, 1024);
		assert.deepEqual(new Set(result.quality.scopes.map((s) => s.scope)), new Set(loss.map((s) => s.scope)));
		await stop(server);
		const blocks = readdirSync(dir + "/blocks", { recursive: true }).filter((name) => name.endsWith(".blk"));
		assert.equal(blocks.length, 2);
	});
	test("loss matching and PromQL evaluation share one work budget", async () => {
		const server = await start("serve", fresh("matcher-budget"));
		const time = Math.floor((await health(server)).now_ms / 1000) - 2;
		const scope = "soak0/" + "x".repeat(90);
		const points = [[time * 1000, 1]];
		const rows = Array.from({ length: 1024 }, (_, i) => ({
			name: "level", scope, tags: { id: String(i) }, points,
		}));
		written(await write(server, request(...rows)), 204, rows.length);
		// All 33 repetitions stay active until the end of each scope.
		// Either set of 1,024 matches fits alone. Their union exceeds 2^24.
		const check = async (metric, status) => {
			const query = `sum(${metric}{moq_scope!~"${".*".repeat(33)}z"})`;
			for (const [route, args] of [
				["query", { query, time }],
				["query_range", { query, start: time - 1, end: time, step: 1 }],
			]) {
				const result = await call(server, "GET", "/api/v1/" + route + "?" + new URLSearchParams(args), { token: "reader" });
				assert.equal(result.status, status, result.text);
				if (status === 422) assert.equal(result.body.error, "limit");
			}
		};
		await check("level", 200);
		const loss = rows.map((_, i) => ({ scope: scope + i, name: "bad", points: [[time * 1000, Infinity]] }));
		written(await write(server, request({ name: "other", points }, ...loss)), 400, 1);
		await check("absent_metric", 200);
		await check("level", 422);
		await stop(server);
	});
	test("invalid-only sends leave no log records, series or blocks", async () => {
		const dir = fresh("garbage");
		const server = await start("serve", dir);
		const t = (await health(server)).now_ms;
		const files = () => ["log", "blocks"].flatMap((sub) => {
			const path = dir + "/" + sub;
			return readdirSync(path, { recursive: true }).sort().map((file) => [file, statSync(path + "/" + file).size]);
		});
		const before = files();
		for (let i = 0; i < 32; i++) {
			const points = Array.from({ length: 256 }, (_, j) => [t - j, Infinity]);
			const reply = await write(server, request({ scope: "soak0/junk" + i, name: "bad", points }));
			written(reply, 400, 0);
			assert.equal(reply.body.drops.invalid_value, points.length);
		}
		const state = await health(server);
		for (const field of ["samples", "series", "unflushed_records"]) assert.equal(state[field], 0, field);
		const result = await answer(server, "metrics('soak0/**', 'bad') | raw | sum", t - 1000, t + 1);
		assert.deepEqual(result.quality.flags, []);
		assert.deepEqual(files(), before);
		await stop(server);
	});
	test("a standing series limit commits valid siblings and preserves the loss mark", async () => {
		const dir = fresh("series");
		let server = await start("serve", dir, "--max-series-per-scope", "1");
		const t = Math.floor((await health(server)).now_ms / 1000) * 1000;
		written(await write(server, request({ name: "known", points: [[t - 1000, 1]] })), 204, 1);
		const raw = request(
			{ name: "excess", kind: 3, points: [[t, 2]] },
			{ name: "known", points: [[t, 42]] },
			{ name: "other", points: [[t, 3]] },
		);
		for (const reply of [await write(server, raw), await write(server, raw)]) {
			written(reply, 400, 1);
			assert.equal(reply.body.drops.cardinality, 2);
		}
		const check = async () => {
			const gauge = await answer(server, "metrics('soak0', 'known') | raw | sum | every 1s", t, t + 1);
			assert.deepEqual(gauge.series.flatMap((s) => s.points), [[t, 42]]);
			assert.ok(gauge.quality.flags.includes("cardinality_shed"), JSON.stringify(gauge));
		};
		await check();
		await stop(server);
		server = await start("serve", dir);
		written(await write(server, raw), 204, 0);
		await check();
		await stop(server);
	});
	test("byte pressure beats permanent drops and rolls back history before a lost reply and restart", async () => {
		const dir = fresh("atomic");
		// Size from the empty tables on this ABI. Only the last live series
		// need room in the ring, after more than a batch of history.
		const probe = await start("serve", fresh("size"));
		const budget = (await health(probe)).ring_bytes + 4096;
		await stop(probe);
		let server = await start("serve", dir, "--ring-bytes", String(budget));
		const t = Math.floor((await health(server)).now_ms / 1000) * 1000 - 1000;
		const raw = request(
			{ name: "old", kind: 1, points: [[t - 3601000, 100], [t - 3600000, 107]] },
			{ name: "level", points: Array.from({ length: 1050 }, (_, i) => [t - 3601050 + i, i]) },
			{ name: "last", kind: 1, points: [[t - 1000, 101], [t, 106]] },
			{ name: "bad", kind: 1, points: [[t, -1]] },
			{ name: "ahead", points: [[t + 3600000, 4]] },
			...Array.from({ length: 100 }, (_, i) => ({ name: "pressure_" + i, points: [[t, i]] })),
		);
		const refused = await write(server, raw);
		written(refused, 429, 0);
		assert.equal(refused.body.drops.negative_counter, 1);
		assert.equal(refused.body.drops.future, 1);
		assert.ok(refused.body.drops.bytes > 0);
		assert.equal(refused.body.drops.rolled_back + refused.body.drops.bytes, 1154);
		const empty = await health(server);
		for (const field of ["samples", "series", "unflushed_records", "bytes_dropped", "future_dropped"]) assert.equal(empty[field], 0, field);
		const increases = async (name, when) => (await answer(server, `metrics('soak0', '${name}') | increase(5s) | sum | every 1s`, when, when + 1)).series.flatMap((s) => s.points);
		const flags = async () => (await answer(server, "metrics('soak0', 'last') | increase(5s) | sum | every 1s", t, t + 1)).quality.flags;
		assert.deepEqual(await flags(), []);
		assert.deepEqual(await increases("old", t - 3600000), []);
		await stop(server);
		server = await start("serve", dir);
		// Break the connection once a response is buffered, without consuming it.
		const lost = connect({ host: "127.0.0.1", port: server.port, ca: read("root.pem"), servername: "localhost" });
		await once(lost, "secureConnect");
		const body = zstdCompressSync(raw);
		lost.write(`POST ${path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer writer\r\nContent-Type: ${media}\r\nContent-Encoding: zstd\r\n${version}: 2.0.0\r\nContent-Length: ${body.length}\r\n\r\n`);
		lost.write(body);
		await once(lost, "readable");
		lost.destroy();
		// A query seals staged history. Keep the log unsealed through the crash.
		const replay = await write(server, raw);
		written(replay, 400, 1154);
		assert.equal(replay.body.drops.negative_counter, 1);
		assert.equal(replay.body.drops.future, 1);
		assert.equal((await health(server)).unflushed_records, 1);
		server.child.kill("SIGKILL");
		await server.ended;
		server = await start("serve", dir);
		const recovered = await write(server, raw);
		written(recovered, 400, 0);
		assert.equal(recovered.body.drops.negative_counter, 1);
		assert.ok((await flags()).includes("type_mismatch_skipped"));
		assert.deepEqual(await increases("old", t - 3600000), [[t - 3600000, 7]]);
		assert.deepEqual(await increases("last", t), [[t, 5]]);
		await stop(server);
	});
}
