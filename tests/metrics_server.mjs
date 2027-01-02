// The native `moq-metrics` as its operators and peers see it: a process, its files, its signals and its TLS port.
//
// Each soak sample is a function of a series and a tick. Ingest tests send native frames over TLS.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { once } from "node:events";
import { chmodSync, closeSync, constants, existsSync, mkdirSync, openSync, readdirSync, readFileSync, renameSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { connect as connectPlain } from "node:net";
import { join } from "node:path";
import { after, before, describe, test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { connect } from "node:tls";
import { CERTS, HOME, LEVELS, LOAD, answer, ask, call, clean, credentials, fresh, growth, health, identity, load, populated, prepare, read, refuses, run, sha256, start, stop, ticks, until } from "./metrics_server/host.mjs";

import { dashboard, encodeFrames, lossMarks, wideHistogram } from "./metrics_server/promql.mjs";
import { storage } from "./metrics_server/storage.mjs";

import { fixture, rawFrame } from "./metrics_server/zstd.mjs";
import { isolation } from "./metrics_server/isolation.mjs";

before(prepare);
after(clean);
describe("storage", storage);
describe("admission", isolation);

const QUICK = ["--flush-ms", "1000", "--hot-ms", "120000", "--compact-every-ms", "700"];

async function paused(server, path, body, token) {
	const socket = connect({ host: "127.0.0.1", port: server.port, ca: read("root.pem"), servername: "localhost" });
	await once(socket, "secureConnect");
	socket.write(`POST ${path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer ${token}\r\nContent-Length: ${body.length}\r\nConnection: close\r\n\r\n${body}`);
	const [head] = await once(socket, "data");
	socket.pause();
	assert.match(head.toString(), /^HTTP\/1.1 200 OK/);
	const length = Number(/content-length: (\d+)/.exec(head)[1]);
	assert.ok(length > 16 * 2 ** 20 && length <= 32 * 2 ** 20, String(length));
	return { socket, length, received: head.length - head.indexOf("\r\n\r\n") - 4 };
}

async function revokeDuringDelivery(server, own, path, body) {
	// The header has already gone out. The kernel can still deliver bytes it
	// accepted before revocation, but the worker must discard the rest.
	const draining = await paused(server, path, body, "reader");
	writeFileSync(join(own, "next"), JSON.stringify({ ...credentials, revoked: [...credentials.revoked, sha256("reader")] }));
	renameSync(join(own, "next"), join(own, "auth.json"));
	await until("revocation during TLS delivery", () => server.said.includes("read auth.json again"));
	const closed = new Promise((resolve) => draining.socket.once("close", resolve));
	draining.socket.on("data", (chunk) => draining.received += chunk.length);
	draining.socket.on("error", (error) => assert.equal(error.code, "ECONNRESET"));
	draining.socket.resume();
	await closed;
	assert.ok(draining.received < draining.length);
	assert.equal((await call(server, "POST", path, { token: "reader", body })).status, 403);
}

describe("moq-metrics", { concurrency: true }, () => {
	test("nothing starts that isn't safe", { concurrency: true }, async (t) => {
		const good = { listen: "127.0.0.1:0", "data-dir": fresh("data"), "cert-dir": CERTS, durability: "frame-log" };
		const args = (change) => ["serve", ...Object.entries({ ...good, ...change }).filter(([, value]) => value !== null).flatMap(([name, value]) => [`--${name}`, value])];
		for (const [status, change, said] of [
			[2, { durability: null }, /durability/],
			[2, { durability: "none" }, /no such value/],
			[2, { durability: "ha-micro-block" }, /ha-confirmed/],
			[2, { "hot-ms": "60000", "flush-ms": "60000" }, /flush-ms has to be less/],
			[2, { "hot-ms": "900000", "raw-ms": "800000" }, /retention/],
			[2, { "max-series": "0" }, /limits/],
			[2, { "ring-bytes": "1000" }, /max-push-tenants=64, max-emitters=1024, ring-bytes=1000/],
			[2, { "max-push-tenants": "0" }, /max-push-tenants.*positive.*0/],
			[2, { "max-push-tenants": "invalid" }, /max-push-tenants.*invalid/],
			[2, { "max-push-tenants": "4294967295" }, /max-push-tenants=4294967295, max-emitters=1024, ring-bytes=268435456/],
			[2, { "tier3-endpoint": "https://localhost" }, /object storage/],
			[2, { "allow-unconfined-net": "yes" }, /no such value/],
			[2, { "allow-unconfined-net": "true", "tier3-bucket": "archive" }, /object storage/],
			[2, { colour: "blue" }, /isn't known/],
			[2, { listen: "nobody.invalid:0" }, /listen/],
			[1, { "cert-dir": join(HOME, "nowhere") }, /cert-dir/],
			[1, { auth: "nothing.json" }, /auth/],
			[2, { key: "relay.key" }, /belong together/],
			[1, { "client-authority": "nothing.pem" }, /client-authority/],
			[2, { "client-authority": "auth.json" }, /PEM/],
		]) {
			await t.test(JSON.stringify(change), async () => assert.match(await refuses(status, args(change)), said));
		}
		await t.test("arguments", async () => {
			for (const given of [[], ["run"], ["serve", "listen"], ["serve", "--listen"], ["soak", "--soak-series", "0"]]) assert.match(await refuses(2, given), /usage/);
			// The environment has what the arguments leave out.
			assert.match(await refuses(2, args({ durability: null }), { MOQ_METRICS_DURABILITY: "ha-micro-block" }), /ha-confirmed/);
		});
		// None of them has left anything where a store would be.
		assert.equal(existsSync(join(good["data-dir"], "blocks")) && readdirSync(join(good["data-dir"], "blocks")).length > 0, false);
	});

	test("a templated Prometheus dashboard on the ring and blocks", dashboard);
	test("range queries report only attributable loss over HTTPS", lossMarks);

	test("each peer gets what its credentials allow", async () => {
		const server = await start("soak", fresh("data"), ...load());
		await until("samples", async () => (await health(server)).samples > 0);
		const now = Date.now();
		const query = (scope) => JSON.stringify({ query: `metrics('${scope}/**', 'frames') | increase(1s) | sum`, start_ms: now - 10_000 });
		const [own, other] = [query("soak0"), query("soak1")];
		for (const [method, path, who, want] of [
			["GET", "/health", {}, 401],
			["POST", "/v1/query", { body: own }, 401],
			["POST", "/api/v1/write", { body: "x" }, 401],
			["GET", "/health", { token: "unknown" }, 401],
			["POST", "/v1/query", { token: "unknown", body: own }, 401],
			["POST", "/v1/query", { token: "reader", body: own }, 200],
			["POST", "/v1/query", { token: "reader", body: other }, 403],
			["POST", "/api/v1/write", { token: "reader", body: "x" }, 403],
			["POST", "/api/v1/import/prometheus", { token: "reader", body: "x" }, 403],
			["POST", "/v1/metrics", { token: "reader", body: "x" }, 403],
			["GET", "/health", { token: "reader" }, 403],
			["POST", "/v1/query", { token: "writer", body: own }, 403],
			["POST", "/api/v1/write", { token: "writer", body: "x" }, 501],
			["POST", "/v1/query", { token: "lost", body: own }, 403],
			["GET", "/health", { token: "operator" }, 200],
			["POST", "/v1/query", { client: "relay", body: other }, 200],
			["GET", "/health", { client: "relay" }, 403],
			// No token helps a certificate that was revoked.
			["POST", "/v1/query", { client: "revoked", body: own }, 403],
			["GET", "/health", { client: "revoked", token: "operator" }, 403],
		]) {
			const { status, text } = await call(server, method, path, who);
			assert.equal(status, want, `${method} ${path} ${JSON.stringify(who)}: ${text}`);
			if (status !== 200) assert.ok(!text.includes("points"), text);
		}
		await assert.rejects(call(server, "GET", "/health", { client: "stranger", token: "operator" }));
		await stop(server);
	});

	test("a malformed edit keeps the old policy but an unreadable file expires it", async () => {
		const own = fresh("certs");
		mkdirSync(own);
		for (const name of ["server.pem", "server.key", "clients.pem"]) writeFileSync(join(own, name), read(name));
		const put = (text) => (writeFileSync(join(own, "new"), text), renameSync(join(own, "new"), join(own, "auth.json")));
		const args = ["serve", "--listen", "127.0.0.1:0", "--data-dir", fresh("data"), "--cert-dir", own, "--durability", "frame-log", "--max-push-tenants", "10"];
		const extra = Array.from({ length: 8 }, (_, n) => ({
			token_sha256: sha256("extra" + n), role: "tenant", scope: "extra" + n, push: true,
		}));
		const policy = (n, revoked = credentials.revoked) => JSON.stringify({ credentials: [...credentials.credentials, ...extra.slice(0, n)], revoked });
		put(policy(8));
		assert.match(await refuses(1, args), /11 push namespaces exceed max-push-tenants=10/);
		put(policy(7));
		const again = await run(args);
		const status = async () => (await call(again, "GET", "/health", { token: "operator" })).status;
		assert.equal(await status(), 200);
		put(JSON.stringify({ ...credentials, credentials: credentials.credentials.map((entry) =>
			entry.role === "tenant" ? { ...entry, scope: ".self/child" } : entry), revoked: [...credentials.revoked, sha256("operator")] }));
		await until("the complaint", () => again.said.includes("can't use auth.json"));
		assert.equal(await status(), 200);
		// A relay credential scoped to `.self` or a descendant is rejected at startup and on live reload.
		for (const badScope of [".self", ".self/child"]) {
			const badRelay = JSON.stringify({ ...credentials, credentials: credentials.credentials.map((entry) =>
				entry.role === "relay" && !credentials.revoked.includes(entry.certificate_sha256)
					? { ...entry, scope: badScope } : entry), revoked: [...credentials.revoked, sha256("operator")] });
			const badDir = fresh("bad-relay-certs");
			mkdirSync(badDir);
			for (const name of ["server.pem", "server.key", "clients.pem"]) writeFileSync(join(badDir, name), read(name));
			writeFileSync(join(badDir, "auth.json"), badRelay);
			assert.match(await refuses(1, ["serve", "--listen", "127.0.0.1:0", "--data-dir", fresh("bad-relay-data"),
				"--cert-dir", badDir, "--durability", "frame-log"]), /can't use auth/);
			// Restore the last valid policy so the reload thread clears its malformed latch and logs the next rejection.
			const restoredBefore = again.said.split("can use auth.json again").length;
			put(policy(7));
			await until("valid policy restored", () => again.said.split("can use auth.json again").length > restoredBefore);
			const complaintsBefore = again.said.split("can't use auth.json").length;
			put(badRelay);
			await until(`relay ${badScope} reload rejected`, () => again.said.split("can't use auth.json").length > complaintsBefore);
			assert.equal(await status(), 200);
		}
		const revoke = [...credentials.revoked, sha256("operator")];
		put(policy(8, revoke));
		await until("writer limit diagnostic", () => again.said.includes("11 push namespaces exceed max-push-tenants=10"));
		assert.equal(await status(), 200);
		put(policy(7, revoke));
		await until("the revocation", async () => (await status()) === 403);
		// One digest in place of a list revokes nobody else, and lets nobody in again.
		const complaints = () => again.said.split("can't use auth.json").length;
		const before = complaints();
		put(JSON.stringify({ ...credentials, revoked: sha256("operator") }));
		await until("the next complaint", () => complaints() > before);
		assert.equal(await status(), 403);
		// Losing the file during a malformed edit must log the new outage.
		assert.match(again.said, /malformed, keeping the last valid policy/);
		rmSync(join(own, "auth.json"));
		await until("read error after parse error", () => again.said.includes("errno 2, credentials expire"));
		await until("stale credentials", async () => (await status()) === 503);
		const stale = await call(again, "GET", "/health", { token: "operator" });
		assert.deepEqual(stale.body, { error: "credentials_stale" });
		const prom = await call(again, "GET", "/api/v1/query?query=1", { token: "reader" });
		assert.equal(prom.status, 503);
		assert.deepEqual(prom.body, { status: "error", errorType: "unavailable", error: "credentials_stale" });
		const outage = again.said.length;
		put(JSON.stringify(credentials));
		await until("operator restored", async () => again.said.slice(outage).includes("can use auth.json again") && (await status()) === 200);
		// Leave the FIFO in place through SIGTERM. A blocking open would never
		// report the non-regular file and the reload thread could never join.
		execFileSync("mkfifo", [join(own, "stalled")]);
		renameSync(join(own, "stalled"), join(own, "auth.json"));
		await until("FIFO refused", () => again.said.includes("errno 22, credentials expire"));
		await until("FIFO cannot renew access", async () => (await status()) === 503);
		await stop(again);
	});

	test("a peer without a known certificate gets nowhere if one is required", async () => {
		const server = await start("serve", fresh("data"), "--require-client-certificate", "true");
		await assert.rejects(call(server, "GET", "/health", { token: "operator" }));
		await assert.rejects(call(server, "GET", "/health", { token: "operator", client: "stranger" }));
		assert.equal((await call(server, "GET", "/health", { token: "operator", client: "relay" })).status, 403);
		await assert.rejects(new Promise((done, fail) => connect({ host: "127.0.0.1", port: server.port, ca: read("root.pem"), servername: "localhost", maxVersion: "TLSv1.2", ...identity("relay") }, done).on("error", fail)));
		await stop(server);
	});

	test("the port takes requests in any pieces, and nothing that isn't one", async () => {
		const server = await start("serve", fresh("data"));
		const talk = (parts, { pause = 0, plain = false } = {}) =>
			new Promise((done) => {
				let heard = "";
				const options = { host: "127.0.0.1", port: server.port, ca: read("root.pem"), servername: "localhost" };
				const socket = plain ? connectPlain(options) : connect(options);
				socket.on("data", (bytes) => (heard += bytes.toString("latin1")));
				socket.on("error", () => {});
				socket.on("close", () => done(heard));
				socket.on(plain ? "connect" : "secureConnect", async () => {
					for (const part of parts) {
						if (socket.destroyed) break;
						socket.write(part);
						if (pause) await sleep(pause);
					}
				});
			});
		const get = (more = "") => `GET /health HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer operator\r\n${more}\r\n`;
		const last = get("Connection: close\r\n");
		const count = (heard) => heard.split("HTTP/1.1 200 OK").length - 1;
		assert.equal(count(await talk([...last], { pause: 1 })), 1, "one byte at a time");
		assert.equal(count(await talk([get().repeat(50) + last])), 51, "many at once");
		// The first TLS read is capped at the header budget. The rest must still be
		// drained from OpenSSL when it already buffered the body.
		assert.equal((await call(server, "GET", "/health", { token: "operator", body: "x".repeat(20_000) })).status, 200);
		assert.match(await talk([`GET / HTTP/1.1\r\nx: ${"y".repeat(20_000)}`]), /^HTTP\/1.1 431 /);
		assert.match(await talk(["GET / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"]), /^HTTP\/1.1 501 /);
		assert.ok(!(await talk([last], { plain: true })).includes("HTTP/"), "without TLS");
		// One that never ends its request is let go of, while others are served.
		const slow = talk(["GET /health HTTP/1.1\r\n", ...Array(40).fill("x: y\r\n")], { pause: 500 });
		const crowd = await Promise.all(Array.from({ length: 200 }, () => call(server, "GET", "/health", { token: "operator" })));
		assert.ok(crowd.every(({ status }) => status === 200));
		assert.equal(await slow, "");
		await stop(server);
	});

	test("a blocked range read leaves another query and health running on one socket worker", async () => {
		const data = fresh("data");
		const seed = await start("soak", data, ...load(LOAD, 0));
		await until("the sample", async () => (await health(seed)).samples > 0);
		await stop(seed);
		const own = fresh("certs");
		mkdirSync(own);
		for (const name of ["server.pem", "server.key", "clients.pem", "auth.json"]) writeFileSync(join(own, name), read(name));
		const server = await run(["serve", "--listen", "127.0.0.1:0", "--data-dir", data, "--cert-dir", own, "--durability", "frame-log", "--workers", "1"], data);
		// A read of this block cannot complete until we open the other end. No timing race with a fast disk.
		const raw = join(data, "blocks/soak0/raw");
		const file = join(raw, readdirSync(raw).find((name) => name.endsWith(".blk")));
		renameSync(file, file + ".saved");
		execFileSync("mkfifo", [file]);
		const end = Date.now() + 1000;
		const blocked = ask(server, LEVELS, end - 60_000, end, { token: "reader" });
		const pinned = await until("a pinned reader", async () => {
			const state = await health(server);
			return state.readers === 1 && state;
		});
		// Keep the FIFO closed across the ten-second peer deadline, a sweep and a self-metrics tick.
		const tick = await until("a self-report while the reader waits", async () => {
			const state = await health(server);
			return state.now_ms > pinned.now_ms + 11_000 && state.samples > pinned.samples && state;
		});
		const gauge = await answer(server, "metrics('.self', 'server.readers') | raw | sum | every 100ms | stale 1s", pinned.now_ms, tick.now_ms + 100);
		assert.ok(gauge.series.some(({ points }) => points.some(([, value]) => value === 1)));
		const other = await answer(server, LEVELS.replace("soak0", "soak1"), end - 60_000, end);
		assert.ok(other.series.length);
		assert.equal((await health(server)).readers, 1);
		const unblock = () => until("the file to be open", () => {
			try {
				closeSync(openSync(file, constants.O_WRONLY | constants.O_NONBLOCK));
				return true;
			} catch (error) {
				if (error.code !== "ENXIO") throw error;
				return false;
			}
		});
		await unblock();
		assert.equal((await blocked).status, 503);
		assert.equal((await health(server)).readers, 0);

		// Occupy both readers across a credential change. Neither an outstanding
		// snapshot nor a request waiting in the queue may use the revoked grant.
		const request = () => ask(server, LEVELS, end - 60_000, undefined, { token: "reader" });
		const certificate = () => call(server, "GET", "/api/v1/metadata", { client: "relay" });
		const active = [request(), certificate()];
		await until("both readers", async () => (await health(server)).readers === 2);
		// A client deadline must fire even while both readers are pinned.
		const expired = await call(server, "GET", "/api/v1/query?query=1&timeout=1ms", { token: "reader" });
		assert.equal(expired.status, 503);
		assert.deepEqual(expired.body, { status: "error", errorType: "timeout", error: "timeout" });
		const queued = call(server, "GET", "/api/v1/query?query=frames", { token: "reader" });
		const relay = credentials.credentials.find((entry) => entry.role === "relay" && entry.certificate_sha256);
		writeFileSync(join(own, "next"), JSON.stringify({ ...credentials, revoked: [...credentials.revoked, sha256("reader"), relay.certificate_sha256] }));
		renameSync(join(own, "next"), join(own, "auth.json"));
		// Revoke access while both readers are still blocked. Waiting until the
		// FIFO opens would allow a stalled disk to defeat the one-second deadline.
		try {
			const results = await Promise.race([Promise.all([...active, queued]), sleep(1000).then(() => null)]);
			assert.ok(results, "access survived the one-second revocation interval");
			const pending = results.pop();
			assert.deepEqual(results[1].body, { status: "error", errorType: "unavailable", error: "credentials_changed" });
			assert.equal(pending.body.status, "error");
			for (const response of results) {
				assert.equal(response.status, 503);
				assert.equal(response.body.error, "credentials_changed");
			}
			// If the socket arrived after reload, the fresh lookup refuses it directly.
			assert.ok(pending.status === 403 || (pending.status === 503 && pending.body.error === "credentials_changed"));
			assert.equal((await health(server)).readers, 2);
		} finally {
			await unblock();
		}
		assert.equal((await request()).status, 403);
		assert.equal((await certificate()).status, 403);
		await until("the pins released", async () => (await health(server)).readers === 0);
		renameSync(file + ".saved", file);
		const warm = await answer(server, LEVELS, end - 60_000, end);
		assert.ok(warm.series.length);
		// The next range needs only the cached directory and compressed pages.
		renameSync(file, file + ".saved");
		try {
			writeFileSync(file, "");
			assert.deepEqual((await answer(server, LEVELS, end - 60_000, end)).series, warm.series);
		} finally {
			renameSync(file + ".saved", file);
		}
		await stop(server);
	});

	test("native ingest preserves exponential histograms and ends a gauge before it goes stale", async () => {
		const server = await start("serve", fresh("data"));
		const time = Math.floor((await health(server)).now_ms / 1000) * 1000;
		const frames = await encodeFrames(time, (add, sdk, histogram) => {
			// Scale -1 gives the middle observation a (1, 4] bucket with geometric midpoint 2.
			add("soak0/api", "duration", {}, "DeltaHistogram", () => histogram(Float64Array.of(0.5, 1.5, 8), -1), [2]);
			add("soak0/api", "load", {}, "GaugeInt", (_, i) => i === 0 ?
				sdk.BatchValue.make("GaugeInt", { _0: 7n }) : sdk.BatchValue.make("EndOfSeries", {}), [2, 1]);
		});
		for (const { frame, samples } of frames) {
			const reply = await call(server, "POST", "/v1/ingest", { token: "writer", body: frame,
				headers: { "content-type": "application/octet-stream", "x-moq-emitter-id": "api" } });
			assert.equal(reply.status, 200, reply.text);
			assert.equal(reply.body.accepted_samples, samples);
			assert.equal(reply.body.dropped_samples, 0);
		}
		const read = (metric, op) => answer(server, `metrics('soak0/**', '${metric}') | ${op} | every 1s | stale 30s`, time - 2000, time + 1);
		const duration = await read("duration", "increase(5s) | histogram_quantile(0.5)");
		assert.equal(duration.series[0].kind, "histogram");
		assert.deepEqual(duration.series[0].points, [[time - 2000, 2], [time - 1000, 2], [time, 2]]);
		const load = await read("load", "raw | sum");
		assert.equal(load.series[0].kind, "gauge");
		assert.deepEqual(load.series[0].points, [[time - 2000, 7]]);
		await stop(server);
	});

	test("an atomic ingest too large for an empty ring asks the sender to split it", async () => {
		const sizing = await start("serve", fresh("data"));
		const { ring_bytes } = await health(sizing);
		await stop(sizing);
		// Leave room for the initial four points, but no growth of the pinned series.
		const server = await start("serve", fresh("data"), "--ring-bytes", String(ring_bytes + 512));
		const time = (await health(server)).now_ms;
		const push = async (ages) => {
			const [{ frame }] = await encodeFrames(time, (add, sdk) => {
				add("soak0/api", "requests", {}, "DeltaCounterInt", () => sdk.BatchValue.make("CounterInt", { _0: 1n }), ages);
			});
			return call(server, "POST", "/v1/ingest", { token: "writer", body: frame,
				headers: { "content-type": "application/octet-stream", "x-moq-emitter-id": "api" } });
		};
		const refused = await push([4, 3, 2, 1, 0]);
		assert.equal(refused.status, 413, refused.text);
		assert.deepEqual(refused.body, { error: "envelope_too_large" });
		const split = await push([4, 3, 2, 1]);
		assert.equal(split.status, 200, split.text);
		assert.equal(split.body.accepted_samples, 4);
		await stop(server);
	});

	test("native ingest is authenticated and deduplicated", async () => {
		const data = fresh("data");
		const retention = ["--workers", "1", "--raw-ms", "2000000000000", "--minute-ms", "3000000000000", "--hour-ms", "4000000000000"];
		const server = await start("serve", data, ...retention);
		// Use the SDK fixture so the TLS path exercises a real sample, while the second
		// push verifies the store's durable request deduplication.
		const frame = Buffer.from(readFileSync(new URL("./fixtures/metrics_sdk_batch.hex", import.meta.url), "utf8").trim(), "hex");
		const headers = { "content-type": "application/x-moq-metrics-v4", "x-moq-emitter-id": "worker-a" };
		const push = (on, body = frame, token = "operator", extra = {}) => call(on, "POST", "/v1/ingest", { token, body, headers: { ...headers, ...extra } });
		const accepted = await push(server);
		assert.equal(accepted.status, 200);
		assert.ok(accepted.body.accepted_samples > 0);
		assert.ok(accepted.body.accepted_events > 0);
		const duplicate = await push(server);
		assert.equal(duplicate.status, 200);
		assert.equal(duplicate.body.duplicate, true);
		const denied = await call(server, "POST", "/v1/ingest", { token: "reader", body: frame, headers });
		assert.equal(denied.status, 403);
		const crossTenant = await push(server, frame, "writer");
		assert.equal(crossTenant.status, 403);

		// The fixture has Delta series. They require an explicit emitter identity.
		const missingEmitter = await call(server, "POST", "/v1/ingest", { token: "operator", body: frame, headers: { "content-type": headers["content-type"] } });
		assert.equal(missingEmitter.status, 400);

		// Keep the wire shape valid while changing the dictionary scope and metric name
		// to exercise both tenant and reserved-name authorization over TLS.
		const reserved = Buffer.from(frame);
		Buffer.from("soak0/servicex").copy(reserved, 24);
		Buffer.from("moq.foo0").copy(reserved, 39);
		const reservedResponse = await push(server, reserved, "writer");
		assert.equal(reservedResponse.status, 403);

		// A compressed frame is admitted after bounded decoding. A frame that expands
		// beyond the decoded cap is rejected before wire decoding.
		const frameB = Buffer.from(frame);
		frameB[21] += 1;
		const send = (bytes, token = "operator") => push(server, bytes, token, { "content-encoding": "zstd", "x-moq-emitter-id": "worker-zstd" });
		const stream = fixture("stream");
		const compressed = await send(stream);
		assert.equal(compressed.status, 200, compressed.text);
		assert.ok(compressed.body.accepted_samples > 0);
		// All encodings carry the very same envelope, including across frame boundaries.
		for (const body of [fixture("batch"), Buffer.concat([rawFrame(frameB.subarray(0, 80)), rawFrame(frameB.subarray(80))])]) {
			const replay = await send(body);
			assert.equal(replay.status, 200, replay.text);
			assert.equal(replay.body.duplicate, true);
		}
		assert.equal((await send(stream, "writer")).status, 403);
		const corrupt = Buffer.from(stream);
		corrupt[corrupt.length - 1] ^= 1;
		assert.equal((await send(corrupt, "reader")).status, 403);
		const dictionary = Buffer.concat([stream.subarray(0, 4), Buffer.of(5, stream[5], 1), stream.subarray(6)]);
		for (const body of [corrupt, dictionary, stream.subarray(0, -1), Buffer.concat([stream, Buffer.of(0)])]) {
			const bad = await send(body);
			assert.equal(bad.status, 400, bad.text);
			assert.equal(bad.body.error, "invalid_zstd");
		}
		const wide = rawFrame(frameB);
		wide[5] = 144; // 256 MiB, above snek_zstd's 128 MiB window.
		// A two-byte raw block in a frame declaring one byte. The shared decoder
		// reports the same limit error for exceeding the frame size or the route cap.
		const understated = Buffer.from("28b52ffd8038010000001100000102", "hex");
		for (const body of [wide, understated, fixture("bomb"), Buffer.concat(Array(5).fill(fixture("multi-block")))]) {
			const expanded = await send(body);
			assert.equal(expanded.status, 413, expanded.text);
			assert.equal(expanded.body.error, "decoded_body_too_large");
		}

		// Authorization happens on the head. The anonymous peer sends no body at all,
		// yet receives its refusal for a body larger than the query cap.
		const headOnly = await new Promise((done, fail) => {
			const socket = connect({ host: "127.0.0.1", port: server.port, ca: read("root.pem"), servername: "localhost" });
			socket.once("error", fail);
			socket.once("secureConnect", () => socket.write("POST /v1/ingest HTTP/1.1\r\nHost: x\r\nContent-Type: application/x-moq-metrics-v4\r\nContent-Length: 131073\r\n\r\n"));
			socket.once("data", (part) => { done(part.toString()); socket.destroy(); });
		});
		assert.match(headOnly, /^HTTP\/1\.1 401 /);

		// Round-trip the native frame through the query endpoint, including a metric
		// and an event. Distinct Delta emitters use distinct request frames and retry
		// their exact bytes without double counting.
		const requests = await answer(server, "metrics('tenant/service/**', 'requests') | increase(1s) | sum", 0, 2_000);
		assert.ok(requests.series.length > 0);
		const events = await answer(server, "events('tenant/service/**')", 0, 2_000);
		assert.ok(events.events.some((event) => event.kind === "requests"));
		const requestTotal = (body) => body.series.flatMap((series) => series.points).reduce((sum, point) => sum + point[1], 0);
		const beforeWorkerB = requestTotal(requests);
		const workerB = await push(server, frame, "operator", { "x-moq-emitter-id": "worker-b" });
		assert.equal(workerB.status, 200);
		assert.ok(workerB.body.accepted_samples > 0);
		assert.equal(workerB.body.duplicate, undefined);
		const afterWorkerB = await answer(server, "metrics('tenant/service/**', 'requests') | increase(1s) | sum", 0, 2_000);
		assert.ok(requestTotal(afterWorkerB) > beforeWorkerB);
		const workerBDuplicate = await push(server, frame, "operator", { "x-moq-emitter-id": "worker-b" });
		assert.equal(workerBDuplicate.body.duplicate, true);
		const afterWorkerBRetry = await answer(server, "metrics('tenant/service/**', 'requests') | increase(1s) | sum", 0, 2_000);
		assert.equal(requestTotal(afterWorkerBRetry), requestTotal(afterWorkerB));

		// A previously seen batch id from the same emitter is stale even when the
		// request digest is different. Keep the varint framing valid while advancing
		// the emitter past the store's stale window.
		const withBatchId = (source, batchId) => {
			const encoded = [];
			do {
				let byte = batchId & 0x7f;
				batchId >>>= 7;
				if (batchId !== 0) byte |= 0x80;
				encoded.push(byte);
			} while (batchId !== 0);
			return Buffer.concat([source.subarray(0, 21), Buffer.from(encoded), source.subarray(22)]);
		};
		for (let batchId = 5; batchId <= 132; batchId++) {
			const advanced = await push(server, withBatchId(frame, batchId), "operator", { "x-moq-emitter-id": "worker-a" });
			assert.equal(advanced.status, 200, advanced.text);
		}
		const staleFrame = withBatchId(frame, 0);
		const stale = await push(server, staleFrame, "operator", { "x-moq-emitter-id": "worker-a" });
		assert.equal(stale.status, 409, stale.text);

		// A committed request survives a crash and remains a durable duplicate after
		// restart, without a second deduplication layer in the HTTP server.
		server.child.kill("SIGKILL");
		await server.ended;
		const restarted = await start("serve", data, ...retention);
		const afterCrash = await push(restarted);
		assert.equal(afterCrash.status, 200);
		assert.equal(afterCrash.body.duplicate, true);
		await stop(restarted);
	});

	test("slow TLS readers share a byte budget and give it back", async () => {
		// A paused client can still drain a whole 9 MB reply into a 16 MiB Linux TCP send buffer.
		// Keep 600 gauges visible for 2,000 steps so each reply exceeds that buffer.
		const own = fresh("certs");
		mkdirSync(own);
		for (const name of ["server.pem", "server.key", "clients.pem", "auth.json"]) writeFileSync(join(own, name), read(name));
		const server = await run(["soak", "--listen", "127.0.0.1:0", "--data-dir", fresh("data"), "--cert-dir", own, "--durability", "frame-log", "--workers", "1", ...load({ series: 2400, tenants: 1, every: 100 }, 0)]);
		const state = await until("the gauges", async () => {
			const state = await health(server);
			return state.samples >= 2400 && state;
		});
		const start_ms = Math.ceil(state.now_ms / 100) * 100 + 100;
		const query = "metrics('soak0/**', 'load') | raw | sum by (instance) | every 100ms | stale 5m";
		const body = JSON.stringify({ query, start_ms, end_ms: start_ms + 200_000 });
		const slow = () => paused(server, "/v1/query", body, "reader");
		// Retain four 32 MiB replies globally. Three for this tenant leave
		// room for both an evaluation and the completed panels still draining.
		const sockets = await Promise.all([slow(), slow(), slow(), paused(server, "/v1/query", body, "operator")]);
		const small = () => ask(server, LEVELS, start_ms - 1000, start_ms, { token: "reader" });
		const panels = await Promise.all(Array.from({ length: 8 }, small));
		for (const panel of panels) assert.equal(panel.status, 200);
		// Four retained for this tenant leave exactly one evaluation.
		sockets.push(await slow());
		assert.equal((await small()).status, 200);
		// With 5 * 32 MiB retained, another 64 MiB would exceed the tenant allowance.
		sockets.push(await slow());
		const busy = await call(server, "GET", "/api/v1/query?query=1", { token: "reader" });
		assert.equal(busy.status, 503);
		assert.deepEqual(busy.body, { status: "error", errorType: "unavailable", error: "query_busy" });
		const refused = await small();
		assert.equal(refused.status, 503);
		assert.equal(refused.body.error, "query_busy");
		const other = { token: "other-reader" };
		// With 192 MiB retained across both slow grants, a tiny earlier
		// answer can transiently occupy the last slot. Queue every panel.
		const neighbours = await Promise.all(Array.from({ length: 8 }, () =>
			ask(server, LEVELS.replace("soak0", "soak1"), start_ms - 1000, start_ms, other)));
		for (const panel of neighbours) assert.equal(panel.status, 200, panel.text);
		assert.equal((await call(server, "GET", "/api/v1/query?query=1", other)).status, 200);
		assert.equal((await health(server)).status, "ok");
		for (const { socket } of sockets) socket.destroy();
		await until("a released reservation", async () => (await small()).status === 200);
		await revokeDuringDelivery(server, own, "/v1/query", body);
		assert.equal((await small()).status, 403);
		assert.equal((await ask(server, LEVELS, start_ms - 1000, start_ms)).status, 200);
		await stop(server);
	});

	test("revocation cuts off a PromQL range already draining over TLS", async () => {
		const own = fresh("certs");
		mkdirSync(own);
		for (const name of ["server.pem", "server.key", "clients.pem", "auth.json"]) writeFileSync(join(own, name), read(name));
		const data = fresh("prom");
		const t = Math.floor(Date.now() / 1000) - 10;
		await wideHistogram(data, t * 1000);
		const server = await populated(["serve", "--listen", "127.0.0.1:0", "--data-dir", data, "--cert-dir", own, "--durability", "frame-log"]);
		const body = new URLSearchParams({ query: "duration", start: t, end: t + 6.399, step: "1ms" }).toString();
		await revokeDuringDelivery(server, own, "/api/v1/query_range", body);
		assert.equal((await health(server)).status, "ok");
		await stop(server);
	});

	test("peers that say nothing leave descriptors for the store", async () => {
		const few = (most) => ["sh", "-c", `ulimit -n ${most} && exec "$0" "$@"`];
		const data = fresh("data");
		const args = (command, ...more) => [command, "--listen", "127.0.0.1:0", "--data-dir", data, "--cert-dir", CERTS, "--durability", "frame-log", ...more];
		assert.match(await refuses(1, args("serve"), {}, few(40)), /limit of open files is too low.*40/);
		const server = await run(args("soak", "--flush-ms", "200", "--hot-ms", "120000", "--compact-every-ms", "300", ...load()), data, few(100));
		assert.match(server.said, /at most 52 connections at once/);
		let left = 0;
		const crowd = Array.from({ length: 300 }, () => connectPlain({ host: "127.0.0.1", port: server.port }).on("error", () => {}).on("close", () => left++).resume());
		await until("the crowd", () => left >= 240);
		// Compaction may take some of them away meanwhile.
		const directories = ["soak0", "soak1"].map((tenant) => join(data, "blocks", tenant, "raw"));
		const blocks = () => directories.flatMap((dir) => readdirSync(dir).filter((name) => name.endsWith(".blk")));
		await until("the first flush of both tenants", () => directories.every(existsSync));
		const seen = new Set(blocks());
		const before = seen.size;
		await until("three more flushes", () => blocks().forEach((name) => seen.add(name)) ?? seen.size > before + 6);
		for (const socket of crowd) socket.destroy();
		const { status, body } = await until("a place", () => call(server, "GET", "/health", { token: "operator" }).catch(() => null));
		assert.equal(status, 200);
		assert.equal(body.last_error, null);
		await stop(server);
	});

	test("old blocks go even if no new one can be made", async () => {
		const data = fresh("data");
		const settings = ["--flush-ms", "200", "--hot-ms", "120000", "--raw-ms", "120001", "--compact-every-ms", "200"];
		// One tick each, of which the first is soon older than raw blocks are kept.
		const tick = (ago) => ["--soak-ago-seconds", String(ago), ...load({ series: 4, tenants: 1, every: 1000 }, 0)];
		const names = (tier) => (existsSync(join(data, "blocks/soak0", tier)) ? readdirSync(join(data, "blocks/soak0", tier)) : []).filter((name) => name.endsWith(".blk"));
		const first = await start("soak", data, ...settings, ...tick(112));
		const [old] = await until("a rollup", () => names("1m").length > 0 && names("raw"));
		await stop(first);
		chmodSync(join(data, "blocks/soak0/1m"), 0o555);
		const server = await start("soak", data, ...settings, ...tick(70));
		await until("the failure", async () => (await health(server)).last_error);
		await until("the end of the old block", () => !names("raw").includes(old));
		assert.equal(names("raw").length, 1);
		assert.equal(names("1m").length, 1);
		chmodSync(join(data, "blocks/soak0/1m"), 0o755);
		await until("the next rollup", () => names("1m").length > 1);
		await stop(server);
	});

	test("answers are right over the live window, blocks and merged blocks", async () => {
		const began = Date.now();
		// A minute is only rolled up once it is over, so this starts with some that are.
		const server = await start("soak", fresh("data"), ...QUICK, "--soak-ago-seconds", "100", ...load());
		await until("merged blocks", async () => (await health(server)).compactions > 1);
		await until("the present", async () => (await ticks(server, Date.now() - 1000, Date.now())).length > 0);
		// All steps whose window began after the first tick.
		const from = Math.ceil((began - 98_000) / 1000) * 1000;
		const to = Math.floor((Date.now() - 300) / 1000) * 1000;
		for (const [tenant, scope] of ["soak0", "soak1"].entries()) {
			const body = await answer(server, `metrics('${scope}/**', 'frames') | increase(1s) | sum by (region)`, from, to);
			assert.equal(body.quality.exact, true, JSON.stringify(body.quality));
			assert.equal(body.broadcast, ".metrics/" + scope);
			assert.match(body.track, /^q\/[A-Za-z0-9_-]+$/);
			const want = growth(tenant);
			assert.deepEqual(body.series.map((series) => series.labels.region).sort(), Object.keys(want).sort());
			for (const { labels, points } of body.series) {
				assert.equal(points.length, (to - from) / 1000);
				for (const [at, value] of points) assert.equal(value, want[labels.region] * 10, `${labels.region} at ${at}`);
			}
		}
		const all = await ticks(server, from, to);
		assert.equal(all.length, (to - from) / LOAD.every);
		// Only `system` may read `.self` and its descendants. `relay` reads exclude `.self` on both
		// native and Prometheus APIs (403 on explicit selectors, silent omission on unrestricted/regex/negative),
		// while `tenant` keeps 403 on native and 200 empty on Prometheus. Check both live ring and flushed blocks.
		const own = "metrics('.self', 'server.samples') | increase(1m) | sum";
		const ownDescendant = "metrics('.self/child', 'server.samples') | increase(1m) | sum";
		const ownRecursive = "metrics('.self/**', 'server.samples') | increase(1m) | sum";
		const body = await until("its own metrics", async () => {
			const body = await answer(server, own, Math.floor(Date.now() / 1000) * 1000 - 1000);
			return body.series.length > 0 && body;
		});
		assert.ok(body.series[0].points.at(-1)[1] >= LOAD.series);
		const end = (await health(server)).now_ms + 1;
		const verifySelfExclusion = async (target, phase) => {
			const rangeParams = { start: (end - 60_000) / 1000, end: end / 1000 };
			// Native /v1/query: explicit `.self` and descendants -> 403 for relay and tenant, 200 for operator.
			for (const query of [own, ownDescendant, ownRecursive]) {
				assert.equal((await ask(target, query, end - 60_000, end, { token: "reader" })).status, 403, `${phase} tenant ${query}`);
				assert.equal((await ask(target, query, end - 60_000, end, { client: "relay" })).status, 403, `${phase} relay ${query}`);
				assert.equal((await ask(target, query, end - 60_000, end, { token: "operator" })).status, 200, `${phase} system ${query}`);
			}
			// Relay still reads non-`.self` tenants over native /v1/query.
			const relayTenant = await ask(target, LEVELS, from, to, { client: "relay" });
			assert.equal(relayTenant.status, 200, `${phase}: ${relayTenant.text}`);
			assert.ok(relayTenant.body.series.length > 0, phase);

			// Prometheus instant & range queries: exact `.self` / descendant -> 403 for relay, 200 empty for tenant, 200 for system.
			for (const expr of [
				'server.samples{moq_scope=".self"}',
				'server.samples{moq_scope=".self/child"}',
				'load + server.samples{moq_scope=".self"}',
				'{moq_scope="soak0", moq_scope=".self"}',
			]) {
				const instantParams = new URLSearchParams({ query: expr, time: end / 1000 });
				const qRangeParams = new URLSearchParams({ query: expr, ...rangeParams, step: 10 });
				for (const path of ["/api/v1/query?" + instantParams, "/api/v1/query_range?" + qRangeParams]) {
					const relayRes = await call(target, "GET", path, { client: "relay" });
					assert.equal(relayRes.status, 403, `${phase} relay ${path}: ${relayRes.text}`);
					assert.equal(relayRes.body.errorType, "forbidden", relayRes.text);
					const tenantRes = await call(target, "GET", path, { token: "reader" });
					assert.equal(tenantRes.status, 200, `${phase} tenant ${path}: ${tenantRes.text}`);
					assert.deepEqual(tenantRes.body.data.result, [], tenantRes.text);
					const sysRes = await call(target, "GET", path, { token: "operator" });
					assert.equal(sysRes.status, 200, `${phase} system ${path}: ${sysRes.text}`);
				}
			}
			// Unrestricted, regex, and negative PromQL queries silently omit `.self` for relay while system sees it.
			for (const expr of [
				"server.samples",
				'server.samples{moq_scope=~".self.*"}',
				'server.samples{moq_scope=~".+"}',
				'server.samples{moq_scope!="soak0"}',
				'server.samples{moq_scope!=".self"}',
				'frames{moq_scope!=".self"}',
			]) {
				const qParams = new URLSearchParams({ query: expr, time: end / 1000 });
				const relayRes = await call(target, "GET", "/api/v1/query?" + qParams, { client: "relay" });
				assert.equal(relayRes.status, 200, `${phase} relay ${expr}: ${relayRes.text}`);
				assert.ok(relayRes.body.data.result.every((r) => !String(r.metric.moq_scope ?? "").startsWith(".self")), relayRes.text);
				if (expr === 'frames{moq_scope!=".self"}') {
					assert.ok(relayRes.body.data.result.length > 0, `${phase} relay ${expr}: ${relayRes.text}`);
				} else if (expr === "server.samples" || expr === 'server.samples{moq_scope=~".self.*"}') {
					assert.deepEqual(relayRes.body.data.result, [], `${phase} relay ${expr}`);
					const sysRes = await call(target, "GET", "/api/v1/query?" + qParams, { token: "operator" });
					assert.equal(sysRes.status, 200, sysRes.text);
					assert.ok(sysRes.body.data.result.some((r) => r.metric.moq_scope === ".self"), `${phase} system ${expr}: ${sysRes.text}`);
				}
			}

			// Metadata routes: explicit exact `.self` -> 403 for relay, 200 empty for tenant; unrestricted/regex/negative omit `.self`.
			for (const selector of ['{moq_scope=".self"}', '{moq_scope=".self/child"}']) {
				for (const route of ["/api/v1/series", "/api/v1/labels", "/api/v1/label/moq_scope/values"]) {
					const params = new URLSearchParams({ ...rangeParams, "match[]": selector });
					const relayRes = await call(target, "GET", route + "?" + params, { client: "relay" });
					assert.equal(relayRes.status, 403, `${phase} relay ${route} ${selector}: ${relayRes.text}`);
					const tenantRes = await call(target, "GET", route + "?" + params, { token: "reader" });
					assert.equal(tenantRes.status, 200, `${phase} tenant ${route} ${selector}: ${tenantRes.text}`);
					assert.equal(tenantRes.body.data.includes(".self"), false, tenantRes.text);
					const sysRes = await call(target, "GET", route + "?" + params, { token: "operator" });
					assert.equal(sysRes.status, 200, `${phase} system ${route} ${selector}: ${sysRes.text}`);
					if (selector === '{moq_scope=".self"}' && route === "/api/v1/label/moq_scope/values") {
						assert.equal(sysRes.body.data.includes(".self"), true, sysRes.text);
					}
				}
			}
			for (const [who, visible] of [[{ token: "reader" }, false], [{ client: "relay" }, false], [{ token: "operator" }, true]]) {
				for (const selector of [null, '{moq_scope=~".+"}', '{__name__=~".+", moq_scope!="soak0"}']) {
					const params = new URLSearchParams(rangeParams);
					if (selector) params.set("match[]", selector);
					const scopes = await call(target, "GET", "/api/v1/label/moq_scope/values?" + params, who);
					assert.equal(scopes.status, 200, `${phase}: ${scopes.text}`);
					assert.equal(scopes.body.data.includes(".self"), visible, `${phase} ${JSON.stringify(who)} ${selector}: ${scopes.text}`);
				}
				const names = await call(target, "GET", "/api/v1/label/__name__/values?" + new URLSearchParams(rangeParams), who);
				assert.equal(names.status, 200, names.text);
				assert.equal(names.body.data.includes("server.samples"), visible, `${phase} __name__ ${JSON.stringify(who)}: ${names.text}`);
				const meta = await call(target, "GET", "/api/v1/metadata?metric=server.samples", who);
				assert.equal(meta.status, 200, meta.text);
				assert.equal("server.samples" in meta.body.data, visible, `${phase} metadata ${JSON.stringify(who)}: ${meta.text}`);
				const series = await call(target, "GET", "/api/v1/series?" + new URLSearchParams({ ...rangeParams, "match[]": '{__name__=~"server.*"}' }), who);
				assert.equal(series.status, 200, series.text);
				assert.equal(series.body.data.some((s) => s.moq_scope === ".self"), visible, `${phase} series ${JSON.stringify(who)}: ${series.text}`);
			}
		};
		await verifySelfExclusion(server, "ring");

		// A stop leaves nothing in the log, and the same answer and `.self` exclusion after it.
		const kept = await answer(server, LEVELS, from, to);
		await stop(server);
		assert.deepEqual(readdirSync(join(server.data, "log")).filter((name) => name.endsWith(".log")), []);
		const again = await start("serve", server.data, ...QUICK);
		assert.deepEqual(await answer(again, LEVELS, from, to), kept);
		await verifySelfExclusion(again, "blocks");
		await stop(again);
	});

	test("a kill at any time loses nothing that was there", async () => {
		const data = fresh("data");
		const from = Math.floor(Date.now() / 1000) * 1000 - 80_000;
		const known = new Set();
		const settings = (ago) => ["--flush-ms", "300", "--hot-ms", "120000", "--compact-every-ms", "150", "--soak-ago-seconds", String(ago), ...load()];
		for (let round = 0; round < 8; round++) {
			// Blocks of the first ticks are merged in all rounds.
			const server = await start("soak", data, ...settings(round === 0 ? 85 : 0));
			const back = new Set(await ticks(server, from, Date.now() + 1));
			for (const at of known) assert.ok(back.has(at), `round ${round} lost the tick at ${at}`);
			// New ticks set the pace, not the clock: a busy host is only slower. Each round has another number of them, so that the
			// kills come at other points between flushes and merges.
			const want = round === 0 ? 45 : 4 + round * 2;
			const seen = await until(`${want} new ticks`, async () => {
				const seen = await ticks(server, from, Date.now() + 1);
				return seen.filter((at) => !known.has(at)).length >= want && seen;
			});
			// What a query has seen is acknowledged. The kill comes right after it.
			for (const at of seen) known.add(at);
			server.child.kill("SIGKILL");
			assert.equal((await server.ended).signal, "SIGKILL");
		}
		assert.ok(known.size > 100, `only ${known.size} ticks`);
		// All of it comes again, and what is there counts once. What never came is too old by then, and stays out.
		const server = await start("soak", data, ...settings(Math.ceil((Date.now() - from) / 1000)));
		await until("the present", async () => (await ticks(server, Date.now() - 1000, Date.now())).length > 0);
		const back = await ticks(server, from, Date.now());
		assert.ok([...known].every((at) => back.includes(at)));
		// Over whatever was missed, a total still grew by what it says.
		const seconds = back.filter((at) => at % 1000 === 0);
		const [first, last] = [seconds[0], seconds.at(-1)];
		const sums = await answer(server, "metrics('soak0/**', 'frames') | increase(1s) | sum by (region)", first + 1000, last + 1);
		for (const { labels, points } of sums.series) assert.equal(points.reduce((sum, [, value]) => sum + value, 0), ((last - first) / LOAD.every) * growth(0)[labels.region], labels.region);
		await stop(server);
	});

	test("two collectors of the same samples say the same, and one is enough", async () => {
		const [one, two] = await Promise.all([start("soak", fresh("data"), ...QUICK, ...load()), start("soak", fresh("data"), "--flush-ms", "700", "--hot-ms", "120000", "--compact-every-ms", "500", ...load())]);
		// The first cumulative sample includes the total since midnight. Both
		// collectors need a baseline before the longest (two-second) window.
		const after = Date.now();
		const baseline = await until("a shared tick", async () => {
			const end = Date.now() + 1;
			const [a, b] = await Promise.all([ticks(one, after, end), ticks(two, after, end)]);
			return a.find((at) => b.includes(at));
		});
		const from = Math.ceil((baseline + LOAD.every + 2000) / 1000) * 1000;
		const to = from + 4000;
		const caughtUp = (server, end) => until("the last tick", async () => (await ticks(server, end - LOAD.every, end)).includes(end - LOAD.every));
		await Promise.all([caughtUp(one, to), caughtUp(two, to)]);
		const questions = [
			"metrics('soak0/**', 'frames') | rate(1s) | sum by (region)",
			"metrics('soak1/**', 'frames') | increase(1s) | max by (region)",
			"metrics('soak1/*', 'load') | raw | avg by (region) | every 100ms",
			"metrics('soak0/**', 'frames') | increase(2s) | sum by (instance) | topk(3, key)",
		];
		const facts = ({ track, series, quality }) => ({ track, series, exact: quality.exact });
		const said = await Promise.all(questions.map((query) => answer(one, query, from, to)));
		said.forEach((body) => assert.ok(body.quality.exact && body.series.length > 0));
		one.child.kill("SIGKILL");
		await one.ended;
		for (const [at, query] of questions.entries()) assert.deepEqual(facts(await answer(two, query, from, to)), facts(said[at]), query);
		// The other one goes on without a gap.
		const later = Math.max(to + 1000, Math.ceil(Date.now() / 1000) * 1000 + 1000);
		await caughtUp(two, later);
		assert.ok(later > to);
		assert.equal((await ticks(two, from, later)).length, (later - from) / LOAD.every);
		await stop(two);
	});

	test("a process that stood still stores all of before and goes on", async () => {
		const server = await start("soak", fresh("data"), "--max-clock-step-ms", "1500", "--max-clock-drift-ms", "200", "--hot-ms", "120000", "--flush-ms", "60000", ...load());
		const from = Math.floor(Date.now() / 1000) * 1000;
		const known = await until("ticks before stopping", async () => {
			const seen = await ticks(server, from, Date.now() + 1);
			return seen.length >= 10 && seen;
		});
		assert.equal((await health(server)).flushes, 0);
		server.child.kill("SIGSTOP");
		await until("the process to stop", () => /^State:\s+T/m.test(readFileSync(`/proc/${server.child.pid}/status`, "utf8")));
		// Only the suspension itself has a duration. Both host clocks must pass the configured 1500 ms step.
		const stopped = process.hrtime.bigint();
		await until("a confirmed clock step", () => process.hrtime.bigint() - stopped > 1_500_000_000n);
		server.child.kill("SIGCONT");
		const after = await until("the clock", async () => {
			const { status, body } = await call(server, "GET", "/health", { token: "operator" });
			return status === 200 && body.clock_jumps > 0 && body;
		});
		assert.equal(after.clock_jumps, 1);
		assert.ok(after.flushes >= 1, "the jump was over before all was stored");
		const back = await until("ticks after resuming", async () => {
			const seen = new Set(await ticks(server, from, Date.now() + 1));
			return seen.size > known.length + 5 && seen;
		});
		for (const at of known) assert.ok(back.has(at), `the tick at ${at} is gone`);
		assert.ok(back.size > known.length + 5, "nothing came after the jump");
		await stop(server);
	});

	test("a name in its directories leads nowhere else", async () => {
		// Whatever the process may read as this user, Landlock says no to a path outside of the two directories.
		const outside = fresh("outside");
		mkdirSync(outside);
		writeFileSync(join(outside, "auth.json"), JSON.stringify(credentials));
		const own = fresh("certs");
		mkdirSync(own);
		for (const name of ["server.pem", "server.key", "clients.pem"]) writeFileSync(join(own, name), read(name));
		const args = (data) => ["serve", "--listen", "127.0.0.1:0", "--data-dir", data, "--cert-dir", own, "--durability", "frame-log"];
		symlinkSync(join(outside, "auth.json"), join(own, "auth.json"));
		assert.match(await refuses(1, args(fresh("data"))), /can't use auth: .*(permission|denied|13)/i);
		rmSync(join(own, "auth.json"));
		writeFileSync(join(own, "real.json"), JSON.stringify(credentials));
		symlinkSync("real.json", join(own, "auth.json"));
		const data = fresh("data");
		mkdirSync(data);
		// Within the data root, directory traversal itself refuses symlinks.
		symlinkSync(outside, join(data, "blocks"));
		assert.match(await refuses(1, args(data)), /can't bring back the store/);
		rmSync(join(data, "blocks"));
		// The operator can select a volume via a symlink before confinement.
		// Landlock also permits the link to real.json inside the certificate directory.
		const selected = fresh("volume");
		symlinkSync(data, selected);
		await stop(await run(args(selected)));
		assert.ok(existsSync(join(data, "log/lock")));
		await stop(await run(args(join(selected, "child"))));
		assert.ok(existsSync(join(data, "child/log/lock")));
	});

	test("Prometheus limits only count the caller's scopes", async () => {
		const loadSize = { series: 2052, tenants: 3, every: 100 };
		const server = await start("soak", fresh("data"), ...load(loadSize, 0));
		const state = await until("all tenants", async () => {
			const state = await health(server);
			return state.samples === loadSize.series && state;
		});
		const get = (token, path) => call(server, "GET", "/api/v1/" + path, { token });
		const path = "label/instance/values";
		const values = await get("reader", path);
		assert.equal(values.status, 200, values.text);
		assert.equal(values.body.data.length, 684);
		assert.ok(values.body.data.every((s) => Number(s) % 3 === 0));
		assert.equal(values.body.warnings, undefined);
		assert.equal((await get("operator", path)).status, 422);
		assert.equal((await get("operator", "query?query=frames")).status, 422);
		// Each necessary predicate must narrow the scan before the series limit.
		for (const [matcher, accepts] of [
			['instance=~"2.*"', (n) => n.startsWith("2")],
			['instance=~"0|1|2"', (n) => Number(n) <= 2],
			['instance=~"1.*0"', (n) => /^1.*0$/.test(n)],
			['moq_scope="soak0/node"', (n) => Number(n) % 3 === 0],
			['moq_scope=~"soak1/.*"', (n) => Number(n) % 3 === 1],
		]) {
			const selector = "frames{" + matcher + "}";
			for (const token of ["operator", "reader"]) {
				const expected = Array.from({ length: loadSize.series }, (_, n) => n)
					.filter((n) => Math.floor(n / 3) % 4 !== 3 && (token === "operator" || n % 3 === 0)).map(String).filter(accepts).sort();
				const result = await get(token, path + "?" + new URLSearchParams({ "match[]": selector }));
				assert.equal(result.status, 200, result.text);
				assert.deepEqual(result.body.data, expected);
				assert.equal(result.body.warnings, undefined);
				const points = await get(token, "query?" + new URLSearchParams({ query: selector }));
				assert.equal(points.status, 200, points.text);
				assert.deepEqual(points.body.data.result.map((row) => row.metric.instance).sort(), expected);
			}
		}
		// The full tenant set exceeds the HTTP result limit. Only two series match this union.
		const pair = ['frames{instance="0"}', 'load{instance="9"}'];
		const union = await get("operator", "query?query=" + encodeURIComponent(pair.join(" or ")));
		assert.equal(union.status, 200, union.text);
		assert.equal(union.body.data.result.length, 2);
		const metadata = await get("operator", path + "?" + new URLSearchParams(pair.map((q) => ["match[]", q])));
		assert.deepEqual(metadata.body.data, ["0", "9"]);
		// Each regexp fits on its own. The union must share one work budget.
		const selector = '{__name__=~"frames|load",instance=~"' + ".?".repeat(120) + '"}';
		const matches = (n) => call(server, "POST", "/api/v1/" + path, {
			token: "reader", body: new URLSearchParams(Array(n).fill(["match[]", selector])).toString(),
		});
		assert.deepEqual((await matches(1)).body, values.body);
		const expensive = await matches(32);
		assert.equal(expensive.status, 422);
		assert.equal(expensive.body.error, "limit");
		const now = Math.ceil(state.now_ms / 1000);
		// Two valid readers may each serve more than 65,536 points.
		const large = (span) => get("reader", "query_range?" + new URLSearchParams({
			query: "frames", start: now, end: now + span, step: 1, lookback_delta: "4h",
		}));
		for (const answer of await Promise.all([large(239), large(239)])) {
			assert.equal(answer.status, 200, answer.text);
			assert.equal(answer.body.data.result.length, 513);
			assert.ok(answer.body.data.result.every((row) => row.values.length === 240));
		}
		const rejected = await large(10_000);
		assert.equal(rejected.status, 422);
		assert.equal(rejected.body.error, "limit");
		await stop(server);
	});

	test("too many series are folded or refused, and no answer hides that", async () => {
		const many = { series: 3000, tenants: 1, every: 200 };
		const limits = ["--max-series", "128", "--max-series-per-scope", "64", "--max-children-per-prefix", "8"];
		const server = await start("soak", fresh("data"), ...limits, ...load(many));
		const first = Math.ceil(Date.now() / 1000) * 1000 + 1000;
		await until("the counters through the first full interval", async () => {
			const state = await health(server);
			return state.now_ms >= first && state.samples >= many.series * (1000 / many.every + 1);
		});
		const body = await answer(server, "metrics('soak0/**', 'frames') | increase(1s) | sum", first, first + 1);
		assert.equal(body.quality.exact, false);
		assert.ok(body.quality.flags.length > 0);
		assert.ok(body.quality.scopes.every(({ scope }) => scope === "soak0" || scope.startsWith("soak0/")), JSON.stringify(body.quality));
		const { series } = await health(server);
		assert.ok(series < 3000);
		for (const path of ["labels", "query?query=sum(frames)", "label/instance/values"]) {
			const reply = await call(server, "GET", "/api/v1/" + path, { token: "reader" });
			assert.equal(reply.status, 200, reply.text);
			assert.ok(reply.body.warnings.some((flag) => body.quality.flags.includes(flag)), reply.text);
		}
		await stop(server);
	});
});
