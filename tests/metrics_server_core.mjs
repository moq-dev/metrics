import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load } from "../.tmp/crates/metrics_server_core/wasm32/index.mjs";
import { replay } from "./common/parity.mjs";

const api = await load();
const { metrics_server_core: own, types } = api;
const decoder = new TextDecoder();
const NOW = 1_700_000_000_000n;

/** What an `Option` or `Result` has, or nothing. */
const inner = (value) => {
	const { tag, fields } = api.split(value);
	if (tag === "Some" || tag === "Ok") return fields[0];
	return tag === "None" ? null : assert.fail(api.split(fields[0]).tag);
};
const shown = (value, of) => {
	const got = inner(value);
	return got === null ? "nothing" : of(got);
};
const string = (value) => types.String.split(value);
const word = (bytes, at) => new DataView(bytes.buffer, bytes.byteOffset).getBigUint64(at * 8, true);

/** Every value of a document, as `Document` counts them. */
const count = (value) => 1 + (value !== null && typeof value === "object" ? Object.values(value).reduce((sum, item) => sum + count(item), 0) : 0);

const SETTINGS = "listen 127.0.0.1:4443\ndata-dir data\ncert-dir certs\ndurability frame-log\nring-bytes 8388608\nmax-series 64\nmax-series-per-scope 32\nmax-children-per-prefix 16\nmax-points-per-series 1100\nmax-events-per-scope 1100\nmax-emitters 4";
/** The credentials of the Rust suite. */
const AUTH = readFileSync(new URL("./metrics_server_core.rs", import.meta.url), "utf8").match(/AUTH: &str = r#"([^]*?)"#;/)[1];
const text = (value) => api.copy(new TextEncoder().encode(value));

/** A place in memory has other sizes here, so the bytes that the ring has are left out, and with them the length. */
const sized = (answer) => answer.replace(/content-length: \d+(?=[^]*"ring_bytes")/, "content-length: ?").replace(/"ring_bytes":\d+/, '"ring_bytes":?');

/** Starts a server, sends it a frame and then the requests that Rust sent its own. */
function conversation(bytes) {
	const server = inner(own.Server.new(text(SETTINGS), text(AUTH), NOW, 0n));
	const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
	const parts = [];
	for (let at = 0; at < bytes.length; at += 4 + parts.at(-1).length) parts.push(bytes.slice(at + 4, at + 4 + view.getUint32(at, true)));
	inner(own.Server.push(server, 1n, text(""), api.copy(parts[0])));
	return parts.slice(1).map((request) => {
		const { tag, fields } = api.split(own.Server.respond(server, api.copy(request)));
		if (tag !== "Ok") return "error";
		const answer = inner(fields[0]);
		return answer === null ? "more" : sized(decoder.decode(types.Vec_u8.split(answer).slice()));
	}).join("\n");
}

api.arena(() => {
	const server = inner(own.Server.new(text(SETTINGS), text(AUTH), NOW, 0n));
	for (const [scope, fits] of [["x".repeat(4087), true], ["x".repeat(4088), false], ["x".repeat(4096), false], [Array(31).fill("a").join("/"), true], [Array(32).fill("a").join("/"), false], ["a\\/.metrics/b", true]]) {
		const body = JSON.stringify({ query: "metrics('" + scope + "','hits')|sum", start_ms: Number(NOW), end_ms: Number(NOW) + 1000 });
		const request = "POST /v1/query HTTP/1.1\r\nhost: x\r\nauthorization: Bearer root\r\ncontent-length: " + body.length + "\r\n\r\n" + body;
		const response = inner(inner(own.Server.respond(server, text(request))));
		const [head, json] = decoder.decode(types.Vec_u8.split(response)).split("\r\n\r\n");
		assert.match(head, /^HTTP\/1.1 200 /);
		const answer = JSON.parse(json);
		assert.equal(Object.hasOwn(answer, "broadcast"), fits);
		assert.equal(Object.hasOwn(answer, "track"), fits);
		if (fits) {
			assert.equal(answer.broadcast, ".metrics/" + scope);
			assert.match(answer.track, /^q\/[\w-]+$/);
		}
	}
});

replay(api, "metrics_server_core", {
	conversation,
	admission(bytes) {
		const queue = own.Admission.new(2n, 6n, 2n, 4n, 4n);
		const bodies = own.Admission.new(0n, 12n, 4n, 12n, 4n);
		const results = [];
		for (let i = 0; i < bytes.length; i += 2) {
			const op = bytes[i], id = BigInt(bytes[i + 1]);
			results.push(op < 3 ? inner(own.Admission.submit(queue, text(String(op)))) : op === 3 ? own.Admission.dispatch(queue)
				: op === 5 ? inner(own.Admission.reserve(bodies, text(String(id % 3n)), id % 5n)) : op === 6 ? Number(own.Admission.release(bodies, id))
				: Number(op === 4 ? own.Admission.finish(queue, id, 1n) : own.Admission.release(queue, id)));
		}
		return results.join(",");
	},
	request: (bytes) => shown(own.http_case(api.copy(bytes)), string),
	settings: (bytes) => shown(own.config_case(api.copy(bytes)), (said) => types.str.split(said)),
	credentials: (bytes) => shown(own.auth_case(api.copy(bytes), text("root")), String),
	json: (bytes) => {
		const got = shown(own.json_case(api.copy(bytes)), String);
		// What it takes is what JavaScript takes, and has as many values. It refuses a name that comes twice, for one.
		if (got !== "nothing") assert.equal(got, String(count(JSON.parse(decoder.decode(bytes)))));
		return got;
	},
	text: (bytes) => {
		const got = shown(own.text_case(api.copy(bytes)), string);
		assert.equal(JSON.parse(got), new TextDecoder("utf-8", { ignoreBOM: true }).decode(bytes));
		return got;
	},
	float: (bytes) => {
		const bits = word(bytes, 0);
		const got = shown(own.float_case(bits), string);
		// JavaScript prints the fewest digits too.
		const value = new Float64Array(new BigUint64Array([bits]).buffer)[0];
		if (Number.isFinite(value)) assert.equal(String(Number(got)), String(value));
		return got;
	},
	clock: (bytes) => String(own.clock_case(word(bytes, 0), word(bytes, 1), word(bytes, 2), word(bytes, 3))),
});
api.arena(() => assert.equal(own.served_case(api.copy(new Uint8Array())), true));
api.arena(() => {
	assert.equal(own.fresh(10n, 1009n), true);
	assert.equal(own.fresh(10n, 1010n), false);
});
console.log("metrics_server_core wasm32 contract passed");
