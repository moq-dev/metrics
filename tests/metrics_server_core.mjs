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

replay(api, "metrics_server_core", {
	conversation,
	request: (bytes) => shown(own.http_case(api.copy(bytes)), string),
	settings: (bytes) => shown(own.config_case(api.copy(bytes)), (said) => types.str.split(said)),
	credentials: (bytes) => shown(own.auth_case(api.copy(bytes), text("root")), String),
	jws: (bytes) => shown(own.jws_case(api.copy(bytes), text("test")), (value) => {
		const parts = decoder.decode(bytes).split(".");
		assert.equal(parts.length, 3);
		const [head, payload, signature] = parts.map((encoded) => {
			const raw = Buffer.from(encoded, "base64url");
			assert.equal(raw.toString("base64url"), encoded);
			return raw;
		});
		const header = JSON.parse(head);
		assert.equal(header.kid, "test");
		assert.equal(header.alg, "EdDSA");
		assert.deepEqual(Object.keys(header).filter((key) => !["alg", "kid", "typ"].includes(key)), []);
		if ("typ" in header) assert.equal(header.typ, "JWT");
		const claims = JSON.parse(payload);
		assert.ok(claims && typeof claims === "object" && !Array.isArray(claims));
		assert.equal(signature.length, 64);
		const expected = Buffer.concat([Buffer.from(parts.slice(0, 2).join(".")), signature]);
		const actual = Buffer.from(types.Vec_u8.split(value));
		assert.deepEqual(actual, expected);
		return actual.toString("base64url");
	}),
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
	const server = inner(own.Server.new(text(SETTINGS), text(AUTH), NOW, 0n));
	const now = NOW / 1000n;
	assert.equal(own.fresh(10n, 1009n), true);
	assert.equal(own.fresh(10n, 1010n), false);
	assert.equal(own.Server.valid_lifetime(server, NOW, 0n, now, now + 1n), true);
	assert.equal(own.Server.valid_lifetime(server, NOW + 1000n, 1000n, now, now + 1n), false);
	const wall = NOW - 30_000n;
	for (const t of [0n, 100n, 200n]) {
		assert.equal(api.split(own.Server.observe(server, wall + t, t)).tag, "Unconfirmed");
		assert.equal(own.Server.valid_lifetime(server, wall + t, t, 0n, now + 1n), false);
	}
	inner(own.Server.resume(server, wall + 200n, 200n));
	assert.equal(own.Server.valid_lifetime(server, wall + 200n, 200n, 0n, now + 1n), false);
});
console.log("metrics_server_core wasm32 contract passed");
