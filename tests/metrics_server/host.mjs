// A `moq-metrics` with certificates and credentials of its own, and what its load should have come to.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { request } from "node:https";
import { join, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

const BIN = resolve(process.env.MOQ_METRICS_BIN ?? ".tmp/crates/metrics_server/moq-metrics");
mkdirSync(".tmp/crates/metrics_server", { recursive: true });
export const HOME = mkdtempSync(resolve(".tmp/crates/metrics_server/run-"));
export const CERTS = join(HOME, "certs");
const running = new Set();

export const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
const certificateHash = (name) => sha256(execFileSync("openssl", ["x509", "-in", join(CERTS, `${name}.pem`), "-outform", "DER"]));

function openssl(...args) {
	execFileSync("openssl", args, { cwd: CERTS, stdio: "pipe" });
}
const KEY = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes"];
function authority(name) {
	openssl("req", "-x509", ...KEY, "-keyout", `${name}.key`, "-out", `${name}.pem`, "-days", "2", "-subj", `/CN=${name}`);
}
function leaf(name, by) {
	writeFileSync(join(CERTS, "names.txt"), "subjectAltName=DNS:localhost,IP:127.0.0.1");
	openssl("req", ...KEY, "-keyout", `${name}.key`, "-out", `${name}.csr`, "-subj", `/CN=${name}`);
	openssl("x509", "-req", "-in", `${name}.csr`, "-CA", `${by}.pem`, "-CAkey", `${by}.key`, "-CAcreateserial", "-out", `${name}.pem`, "-days", "2", "-extfile", "names.txt");
}

const credential = (token, role, subscribe, push, scope) => ({ token_sha256: sha256(token), role, subscribe, push, ...(scope && { scope }) });
export let credentials;

/** Makes the certificates and credentials. */
export function prepare() {
	mkdirSync(CERTS);
	authority("root");
	authority("clients");
	authority("strangers");
	leaf("server", "root");
	leaf("relay", "clients");
	leaf("revoked", "clients");
	leaf("stranger", "strangers");
	credentials = {
		credentials: [
			credential("operator", "system", true, true),
			credential("reader", "tenant", true, false, "soak0"),
			credential("other-reader", "tenant", true, false, "soak1"),
			credential("writer", "tenant", false, true, "soak0"),
			credential("sub-writer", "tenant", false, true, "soak0/api"),
			credential("other-writer", "tenant", false, true, "soak1"),
			credential("lost", "tenant", true, true, "soak0"),
			{ certificate_sha256: certificateHash("relay"), role: "relay", subscribe: true, push: true },
			{ certificate_sha256: certificateHash("revoked"), role: "relay", subscribe: true, push: true },
		],
		revoked: [certificateHash("revoked"), sha256("lost")],
	};
	writeFileSync(join(CERTS, "auth.json"), JSON.stringify(credentials));
}

export function clean() {
	for (const child of running) child.kill("SIGKILL");
	rmSync(HOME, { recursive: true, force: true });
}

let names = 0;
export const fresh = (what) => join(HOME, `${what}${names++}`);

/** Runs the program, by way of another one that gives it other limits if there is one. */
function launch(args, env, [by, ...before] = [], binary = BIN) {
	const child = spawn(by ?? binary, by ? [...before, binary, ...args] : args, { stdio: ["ignore", "pipe", "pipe"], env: by ? { PATH: process.env.PATH, ...env } : env });
	running.add(child);
	return child;
}

/** Runs the server until it says that it is ready. */
export async function start(command, data, ...more) {
	return run([command, "--listen", "127.0.0.1:0", "--data-dir", data, "--cert-dir", CERTS, "--durability", "frame-log", ...more], data);
}
export async function populated(args, data) {
	return run(args, data, undefined, resolve(".tmp/crates/metrics_server/fixture"));
}
export async function run(args, data, by, binary) {
	const child = launch(args, {}, by, binary);
	const server = { child, data, said: "" };
	server.ended = new Promise((done) => child.on("close", (code, signal) => (running.delete(child), done({ code, signal, said: server.said }))));
	const ready = new Promise((done) => {
		for (const pipe of [child.stdout, child.stderr]) {
			pipe.on("data", (text) => {
				server.said += text;
				const port = /ready on port (\d+)/.exec(server.said);
				if (port) done(Number(port[1]));
			});
		}
	});
	server.port = await Promise.race([ready, server.ended.then(({ code, said }) => assert.fail(`ended with ${code}: ${said}`))]);
	return server;
}

/** Runs one that has to refuse, and gives what it says. */
export async function refuses(status, args, env = {}, by) {
	const child = launch(args, env, by);
	let said = "";
	for (const pipe of [child.stdout, child.stderr]) pipe.on("data", (text) => (said += text));
	const code = await new Promise((done) => child.on("close", done));
	running.delete(child);
	assert.equal(code, status, said);
	assert.ok(!said.includes("ready"), said);
	return said;
}

export async function stop(server) {
	server.child.kill("SIGTERM");
	const { code, said } = await server.ended;
	assert.equal(code, 0, said);
	assert.match(said, /stored everything/);
}

export const read = (name) => readFileSync(join(CERTS, name));
export const identity = (name) => (name ? { cert: read(`${name}.pem`), key: read(`${name}.key`) } : {});

export function call(server, method, path, { token, client, body, headers: extra = {} } = {}) {
	return new Promise((done, fail) => {
		const headers = { ...(token && { authorization: `Bearer ${token}` }), ...(body !== undefined && { "content-length": Buffer.byteLength(body) }), ...extra };
		const sent = request({ host: "127.0.0.1", port: server.port, method, path, headers, ca: read("root.pem"), servername: "localhost", agent: false, ...identity(client) }, (response) => {
			let text = "";
			response.on("data", (part) => (text += part));
			response.on("end", () => done({ status: response.statusCode, body: text ? JSON.parse(text) : null, text, headers: response.headers }));
		});
		sent.on("error", fail);
		sent.end(body);
	});
}

export const ask = (server, query, start_ms, end_ms, who = { token: "operator" }) => call(server, "POST", "/v1/query", { ...who, body: JSON.stringify({ query, start_ms, end_ms }) });
export async function answer(server, query, start_ms, end_ms) {
	const { status, body, text } = await ask(server, query, start_ms, end_ms);
	assert.equal(status, 200, text);
	return body;
}
export async function health(server) {
	return (await call(server, "GET", "/health", { token: "operator" })).body;
}

/** Waits for something that has to come, with a bound that only a broken server reaches. */
export async function until(what, is) {
	for (const end = Date.now() + 60_000; ; await sleep(50)) {
		const found = await is();
		if (found) return found;
		assert.ok(Date.now() < end, `waited in vain for ${what}`);
	}
}

export const LOAD = { series: 200, tenants: 2, every: 100 };
export const load = ({ series, tenants, every, readers = 0 } = LOAD, seconds = 3600) => ["--soak-series", series, "--soak-tenants", tenants, "--soak-every-ms", every, "--soak-seconds", seconds, "--soak-readers", readers].map(String);
const REGIONS = ["eu", "us", "ap", "sa"];
const regionOf = (series, { tenants } = LOAD) => REGIONS[Math.floor(series / tenants) % 4];
const seriesOf = (tenant, { series, tenants } = LOAD) => Array.from({ length: series }, (_, at) => at).filter((at) => at % tenants === tenant);

/** What the counters of a tenant grow by at each tick, by region. */
export function growth(tenant, of = LOAD) {
	const sums = {};
	for (const series of seriesOf(tenant, of)) if (regionOf(series, of) !== "sa") sums[regionOf(series, of)] = (sums[regionOf(series, of)] ?? 0) + (series % 7) + 1;
	return sums;
}
const levelAt = (tenant, tick, of = LOAD) => seriesOf(tenant, of).filter((at) => regionOf(at, of) === "sa").reduce((sum, at) => sum + ((tick + at) % 100), 0);
const levels = (tenant, of = LOAD) => seriesOf(tenant, of).filter((at) => regionOf(at, of) === "sa").length;

/** The levels of the ticks in a range. Each step has only the samples of its own tick. */
export const LEVELS = "metrics('soak0/**', 'load') | raw | sum | every 100ms | stale 100ms";
export const COUNTS = LEVELS.replace("sum", "count");
const points = (body) => new Map(body.series.flatMap((series) => series.points));

/** All ticks that a server has, each of which has to be whole and right. */
export async function ticks(server, from, to, of = LOAD) {
	const sums = points(await answer(server, LEVELS, from, to));
	// More may have come since the first one.
	const counts = points(await answer(server, COUNTS, from, to));
	for (const [at, sum] of sums) {
		assert.equal(counts.get(at), levels(0, of), `part of the tick at ${at} is missing`);
		assert.equal(sum, levelAt(0, at / of.every, of), `the levels at ${at}`);
	}
	return [...sums.keys()];
}
