import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load as loadGC } from "../.tmp/crates/metrics_query/js/index.mjs";
import { load as loadLLVM } from "../.tmp/crates/metrics_query/wasm32/index.mjs";

const encoder = new TextEncoder();
const grant = "cdn/p1";
const vectors = readFileSync(new URL("./metrics_query_vectors.txt", import.meta.url), "utf8").trim().split("\n");

function query(api) {
	const { metrics_query: own, types } = api;
	const lend = (s) => api.copy(encoder.encode(s));
	const result = (type, value) => {
		const { tag, fields } = types["Result_" + type + "_metrics_query_ast_QueryError"].split(value);
		if (tag === "Ok") return fields._0;
		const error = own.QueryError.split(fields._0).tag;
		fields._0[Symbol.dispose]();
		throw new Error(error);
	};
	const plan = (value) => result("metrics_query_ast_Plan", value);
	return {
		parse: (text) => plan(own.parse(lend(text), lend(grant))),
		decode: (track) => plan(own.decode_track(lend(track), lend(grant))),
		encode: (p) => {
			const vec = result("Vec_u8", own.encode_plan(p));
			const bytes = Buffer.from(types.Vec.split(vec));
			vec[Symbol.dispose]();
			return bytes;
		},
		hash: (p) => result("u64", own.hash_plan(p)),
		track: (p) => {
			const name = result("String", own.name_plan(p));
			const text = types.String.split(name);
			name[Symbol.dispose]();
			return text;
		},
		scope: (p, path, overflow) => own.matches_plan(p, lend(grant), lend(path), overflow),
		matches: (p, key, value) => own.labels_case(p, lend(key), lend(value)),
	};
}

for (const load of [loadGC, loadLLVM]) {
	const api = await load();
	const q = query(api);
	try {
		assert.equal(api.metrics_query.query_cases(api.copy(new Uint8Array())), 0);
		for (const line of vectors) {
			const at = line.indexOf(" ");
			const expected = Buffer.from(line.slice(0, at), "hex");
			const text = line.slice(at + 1);
			const p = q.parse(text);
			assert.deepEqual(q.encode(p), expected, text);
			const hash = expected.reduce((h, b) => BigInt.asUintN(64, (h ^ BigInt(b)) * 0x100000001b3n), 0xcbf29ce484222325n);
			assert.equal(q.hash(p), hash);
			const name = q.track(p);
			// Every vector's prefix length fits in one varint byte.
			const end = 3 + expected[2];
			const prefix = expected.subarray(3, end).toString();
			const payload = Buffer.concat([expected.subarray(0, 2), expected.subarray(end)]);
			assert.equal(name, prefix + "/.metrics/q/" + payload.toString("base64url"));
			const decoded = q.decode(name);
			assert.deepEqual(q.encode(decoded), expected);
			assert.equal(q.hash(decoded), hash);
			assert.equal(q.track(decoded), name);
			assert.throws(() => q.decode(name.replace(grant, "cdn/p2")), /Unauthorized/);
			decoded[Symbol.dispose]();
			p[Symbol.dispose]();
			api.end();
		}

		const first = q.parse("metrics('cdn/p1/**') | where region=='eu' | sum by (region, country) | rate(10s) | topk(10,value)");
		const second = q.parse("metrics ( 'cdn/p1/**' )|where region\u00a0== 'eu'|rate (10000ms)|sum\u2003by (country,region\u00a0)|topk ( 10, value )");
		assert.deepEqual(q.encode(first), q.encode(second));
		assert.equal(q.track(first), q.track(second));
		assert.equal(q.hash(first), q.hash(second));
		first[Symbol.dispose]();
		second[Symbol.dispose]();

		const direct = q.parse("metrics('cdn/p1/*')");
		assert.equal(q.scope(direct, grant, true), true);
		assert.equal(q.scope(direct, "cdn/p1/room", true), false);
		assert.equal(q.scope(direct, "cdn/p1/room\\/a", false), true);
		direct[Symbol.dispose]();

		const events = q.parse("events('cdn/p1')|where kind=='moq.session.failed'|where region in ('us','eu','e🌍','eu')|where region~='e?'");
		assert.equal(q.matches(events, "region", "eu"), true);
		assert.equal(q.matches(events, "region", "e🌍"), true);
		assert.equal(q.matches(events, "region", "us"), false);
		assert.equal(q.matches(events, "region", "en"), false);
		assert.equal(q.matches(events, "missing", "eu"), false);
		events[Symbol.dispose]();

		assert.throws(() => q.parse("metrics('cdn/p2/**')"), /Unauthorized/);
		assert.throws(() => q.parse("metrics('cdn/p1')|where region ~ 'eu.*'"), /Invalid/);
		assert.throws(() => q.parse("events('cdn/p1')|sum"), /Invalid/);
		assert.throws(() => q.parse("metrics('cdn/p1')|rate(8d)"), /Limit/);
	} finally {
		api.end();
	}
}

console.log("metrics_query v2 Rust/WASM contract passed");
