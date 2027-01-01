// The native `moq-metrics` as its operators and peers see it: a process, its files, its signals and its TLS port.
//
// `soak` is the only source of samples until the relay ingest is mounted. Each of its samples is a function of a series and
// a tick, so everything that an answer should have is computed here again, from nothing that the server says.
import assert from "node:assert/strict";
import { chmodSync, existsSync, mkdirSync, readdirSync, renameSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { connect as connectPlain } from "node:net";
import { join } from "node:path";
import { after, before, describe, test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { connect } from "node:tls";
import { CERTS, HOME, LEVELS, LOAD, answer, ask, call, clean, credentials, fresh, growth, health, identity, load, prepare, read, refuses, run, sha256, start, stop, ticks, until } from "./metrics_server/host.mjs";

before(prepare);
after(clean);

const QUICK = ["--flush-ms", "1000", "--hot-ms", "120000", "--compact-every-ms", "700"];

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
			[2, { "ring-bytes": "1000" }, /limits/],
			[2, { "tier3-endpoint": "https://localhost" }, /object storage/],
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

	test("credentials change while it runs, and a broken file changes nothing", async () => {
		const own = fresh("certs");
		mkdirSync(own);
		for (const name of ["server.pem", "server.key", "clients.pem"]) writeFileSync(join(own, name), read(name));
		const put = (text) => (writeFileSync(join(own, "new"), text), renameSync(join(own, "new"), join(own, "auth.json")));
		put(JSON.stringify(credentials));
		const args = ["serve", "--listen", "127.0.0.1:0", "--data-dir", fresh("data"), "--cert-dir", own, "--durability", "frame-log"];
		const again = await run(args);
		const status = async () => (await call(again, "GET", "/health", { token: "operator" })).status;
		assert.equal(await status(), 200);
		put("{");
		await until("the complaint", () => again.said.includes("can't use auth.json"));
		assert.equal(await status(), 200);
		put(JSON.stringify({ ...credentials, revoked: [...credentials.revoked, sha256("operator")] }));
		await until("the revocation", async () => (await status()) === 403);
		// One digest in place of a list revokes nobody else, and lets nobody in again.
		const complaints = () => again.said.split("can't use auth.json").length;
		const before = complaints();
		put(JSON.stringify({ ...credentials, revoked: sha256("operator") }));
		await until("the next complaint", () => complaints() > before);
		assert.equal(await status(), 403);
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
		const blocks = () => ["soak0", "soak1"].flatMap((tenant) => readdirSync(join(data, "blocks", tenant, "raw")).filter((name) => name.endsWith(".blk")));
		await until("the first flush", () => existsSync(join(data, "blocks/soak1/raw")));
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
			assert.match(body.track, new RegExp(`^${scope}/\\.metrics/q/[A-Za-z0-9_-]+$`));
			const want = growth(tenant);
			assert.deepEqual(body.series.map((series) => series.labels.region).sort(), Object.keys(want).sort());
			for (const { labels, points } of body.series) {
				assert.equal(points.length, (to - from) / 1000);
				for (const [at, value] of points) assert.equal(value, want[labels.region] * 10, `${labels.region} at ${at}`);
			}
		}
		const all = await ticks(server, from, to);
		assert.equal(all.length, (to - from) / LOAD.every);
		// What it says of itself went the same way, and is only the operator's.
		const own = "metrics('.self', 'server.samples') | increase(1m) | sum";
		const body = await until("its own metrics", async () => {
			const body = await answer(server, own, Math.floor(Date.now() / 1000) * 1000 - 1000);
			return body.series.length > 0 && body;
		});
		assert.ok(body.series[0].points.at(-1)[1] >= LOAD.series);
		assert.equal((await ask(server, own, from, to, { token: "reader" })).status, 403);

		// A stop leaves nothing in the log, and the same answer after it.
		const kept = await answer(server, LEVELS, from, to);
		await stop(server);
		assert.deepEqual(readdirSync(join(server.data, "log")).filter((name) => name.endsWith(".log")), []);
		const again = await start("serve", server.data, ...QUICK);
		assert.deepEqual(await answer(again, LEVELS, from, to), kept);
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
		const from = Math.ceil((Date.now() + 1200) / 1000) * 1000;
		await sleep(from + 4300 - Date.now());
		const to = from + 4000;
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
		await sleep(1500);
		const later = Math.floor((Date.now() - 300) / 1000) * 1000;
		assert.ok(later > to);
		assert.equal((await ticks(two, from, later)).length, (later - from) / LOAD.every);
		await stop(two);
	});

	test("a process that stood still stores all of before and goes on", async () => {
		const server = await start("soak", fresh("data"), "--max-clock-step-ms", "1500", "--max-clock-drift-ms", "200", "--hot-ms", "120000", "--flush-ms", "60000", ...load());
		const from = Math.floor(Date.now() / 1000) * 1000;
		await sleep(1500);
		const known = await ticks(server, from, Date.now() + 1);
		assert.equal((await health(server)).flushes, 0);
		server.child.kill("SIGSTOP");
		await sleep(2500);
		server.child.kill("SIGCONT");
		const after = await until("the clock", async () => {
			const { status, body } = await call(server, "GET", "/health", { token: "operator" });
			return status === 200 && body.clock_jumps > 0 && body;
		});
		assert.equal(after.clock_jumps, 1);
		assert.ok(after.flushes >= 1, "the jump was over before all was stored");
		await sleep(1000);
		const back = new Set(await ticks(server, from, Date.now() + 1));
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
		symlinkSync(outside, join(data, "blocks"));
		assert.match(await refuses(1, args(data)), /can't bring back the store/);
		rmSync(join(data, "blocks"));
		// A link to a file beside it is fine, so it was the place and not the link.
		await stop(await run(args(data)));
	});

	test("too many series are folded or refused, and no answer hides that", async () => {
		const many = { series: 3000, tenants: 1, every: 200 };
		const limits = ["--max-series", "128", "--max-series-per-scope", "64", "--max-children-per-prefix", "8"];
		const server = await start("soak", fresh("data"), ...limits, ...load(many));
		await sleep(2500);
		const to = Math.floor((Date.now() - 400) / 1000) * 1000;
		const body = await answer(server, "metrics('soak0/**', 'frames') | increase(1s) | sum", to - 1000, to);
		assert.equal(body.quality.exact, false);
		assert.ok(body.quality.flags.length > 0);
		assert.ok(body.quality.scopes.every(({ scope }) => scope === "soak0" || scope.startsWith("soak0/")), JSON.stringify(body.quality));
		const { series } = await health(server);
		assert.ok(series < 3000);
		await stop(server);
	});
});
