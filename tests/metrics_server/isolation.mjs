// Exercise admission on the TLS listener. Every probe is a real, retryable Delta.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { once } from "node:events";
import { closeSync, constants, mkdirSync, openSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { connect } from "node:tls";
import { CERTS, answer, call, credentials, fresh, health, populated, read, sha256, start, stop, until } from "./host.mjs";
import { encodeFrames } from "./promql.mjs";

const maximum = 1 << 20;
const type = "application/x-moq-metrics-v4";
const headers = (emitter) => ({ "content-type": type, "x-moq-emitter-id": emitter });

async function workload(server) {
	const time = Math.floor((await health(server)).now_ms / 1000) * 1000 - 1000;
	const frames = await encodeFrames(time, (add, sdk) => {
		for (const [tenant, count] of [[0, 1n], [0, 2n], [1, 4n]]) {
			add(`soak${tenant}/api`, "hits", {}, "DeltaCounterInt", () => sdk.BatchValue.make("CounterInt", { _0: count }), [0]);
		}
	});
	const push = (index, emitter, token = index === 2 ? "other-writer" : "writer", full = false) => {
		const options = { token, body: frames[index].frame, headers: headers(emitter) };
		if (full) {
			// A standard skippable zstd frame fills the request to exactly the upload limit.
			const compressed = execFileSync("zstd", ["--quiet", "--stdout"], { input: options.body });
			const pad = Buffer.alloc(maximum - compressed.length);
			pad.writeUInt32LE(0x184d2a50);
			pad.writeUInt32LE(pad.length - 8, 4);
			options.body = Buffer.concat([compressed, pad]);
			options.headers["content-encoding"] = "zstd";
		}
		return call(server, "POST", "/v1/ingest", options);
	};
	const check = async (a) => {
		for (const [tenant, expected] of [[0, a], [1, 4]]) {
			const result = await answer(server, `metrics('soak${tenant}/**', 'hits') | increase(1s) | sum | every 1s`, time, time + 1);
			assert.deepEqual(result.series.flatMap((series) => series.points), [[time, expected]]);
		}
	};
	return { push, check, reconnect: (next) => { server = next; } };
}

function committed(response) {
	assert.equal(response.status, 200, response.text);
	assert.equal(response.body.accepted_samples, 1, response.text);
}

export function isolation() {
	test("partial uploads share one allowance across credentials and leave a maximum frame for another tenant", async () => {
		const server = await start("serve", fresh("data"), "--workers", "1");
		const { push, check } = await workload(server);
		committed(await push(0, "first"));
		const partial = async () => {
			const socket = connect({ host: "127.0.0.1", port: server.port, ca: read("root.pem"), servername: "localhost" });
			await once(socket, "secureConnect");
			socket.write(`POST /v1/ingest HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer writer\r\nContent-Type: ${type}\r\nX-Moq-Emitter-Id: slow\r\nContent-Length: ${maximum}\r\n\r\nx`);
			return socket;
		};
		const sockets = await Promise.all(Array.from({ length: 16 }, partial));
		await health(server);
		const busy = await push(1, "second", "sub-writer");
		assert.equal(busy.status, 503);
		assert.equal(busy.body.error, "ingest_busy");
		const refused = await partial();
		assert.match((await once(refused, "data"))[0].toString(), /^HTTP\/1\.1 503 /);
		refused.destroy();
		committed(await push(2, "other", "other-writer", true));
		for (const peer of sockets) peer.destroy();
		await health(server);
		assert.equal((await push(0, "first")).body.duplicate, true);
		committed(await push(1, "second", "sub-writer"));
		await check(3);
		await stop(server);
	});

	test("a full writer queue dispatches a neighbour before the backlog", async () => {
		const data = fresh("queue");
		mkdirSync(data);
		writeFileSync(join(data, "samples"), "");
		// Exercise a policy larger than the default, with a separate prefix per writer.
		const extra = Array.from({ length: 64 }, (_, i) => ({
			token_sha256: sha256("peer" + i), role: "tenant", scope: "tenant" + i, push: true,
		}));
		writeFileSync(join(CERTS, "many.json"), JSON.stringify({ ...credentials, credentials: [...credentials.credentials, ...extra] }));
		const server = await populated(["serve", "--listen", "127.0.0.1:0", "--data-dir", data, "--cert-dir", CERTS,
			"--durability", "frame-log", "--workers", "1", "--auth", "many.json", "--max-push-tenants", "67"], data);
		const { push, check } = await workload(server);
		const frames = await encodeFrames((await health(server)).now_ms, (add, sdk) => {
			for (const { scope } of extra) add(scope, "hits", {}, "DeltaCounterInt", () => sdk.BatchValue.make("CounterInt", { _0: 1n }), [0]);
		});
		const dir = join(data, "blocks/hold/raw");
		mkdirSync(dir, { recursive: true });
		const fifo = join(dir, "writer.blk");
		execFileSync("mkfifo", [fifo]);
		const held = push(0, "hold");
		await until("writer dispatched", () => server.said.includes("dispatch hold"));
		const backlog = Array.from({ length: 511 }, (_, n) => push(0, "pending" + n));
		await until("all pending jobs", () => server.said.split("enqueue pending").length === 512);
		const refused = await push(1, "second", "sub-writer");
		assert.equal(refused.status, 503);
		assert.equal(refused.body.error, "ingest_busy");
		const other = push(2, "other");
		await until("neighbour enqueued", () => server.said.includes("enqueue other"));
		const neighbours = frames.map(({ frame }, i) => call(server, "POST", "/v1/ingest", {
			token: "peer" + i, headers: headers("peer" + i), body: frame,
		}));
		await until("all neighbours enqueued", () => server.said.split("enqueue peer").length === extra.length + 1);
		closeSync(openSync(fifo, constants.O_WRONLY | constants.O_NONBLOCK));
		committed(await held);
		committed(await other);
		for (const response of await Promise.all(neighbours)) committed(response);
		for (const response of await Promise.all(backlog)) committed(response);
		const firstRound = [...server.said.matchAll(/dispatch (\w+)/g)].slice(2, 2 + extra.length).map((m) => m[1]);
		assert.deepEqual(firstRound.sort(), extra.map((_, i) => "peer" + i).sort());
		assert.deepEqual([...server.said.matchAll(/dispatch (\w+)/g)].slice(0, 2).map((m) => m[1]), ["hold", "other"]);
		assert.equal((await push(0, "pending0")).body.duplicate, true);
		committed(await push(1, "second", "sub-writer"));
		await check(514);
		await stop(server);
	});

	test("unexpired request digests keep their tenant through checkpoint recovery", async () => {
		const data = join(fresh("requests"), "tiny");
		mkdirSync(data, { recursive: true });
		writeFileSync(join(data, "samples"), "");
		const open = () => populated(["serve", "--listen", "127.0.0.1:0", "--data-dir", data, "--cert-dir", CERTS, "--durability", "frame-log"], data);
		const server = await open();
		const { push, check, reconnect } = await workload(server);
		committed(await push(0, "first"));
		assert.equal((await push(1, "second", "sub-writer")).status, 429);
		committed(await push(2, "other"));
		await stop(server);
		const recovered = await open();
		reconnect(recovered);
		assert.equal((await push(1, "second", "sub-writer")).status, 429);
		assert.equal((await push(0, "first")).body.duplicate, true);
		assert.equal((await push(2, "other")).body.duplicate, true);
		await check(1);
		await stop(recovered);
		const reopened = await start("serve", data);
		reconnect(reopened);
		committed(await push(1, "second", "sub-writer"));
		await check(3);
		await stop(reopened);
	});

	test("protected sender watermarks survive a restart and isolate new emitters", async () => {
		const data = fresh("senders");
		const server = await start("serve", data, "--max-emitters", "1");
		const { push, check, reconnect } = await workload(server);
		committed(await push(0, "first"));
		assert.equal((await push(1, "second", "sub-writer")).status, 429);
		committed(await push(2, "other"));
		assert.equal((await push(0, "first")).body.duplicate, true);
		await check(1);
		await stop(server);
		// Raise only the sender allowance. The refused write still owns no digest or batch ID.
		const reopened = await start("serve", data, "--max-emitters", "2");
		reconnect(reopened);
		committed(await push(1, "second", "sub-writer"));
		assert.equal((await push(0, "first")).body.duplicate, true);
		await check(3);
		await stop(reopened);
	});
}
