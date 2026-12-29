import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load as loadGC } from "../.tmp/crates/metrics_query/js/index.mjs";
import { load as loadLLVM } from "../.tmp/crates/metrics_query/wasm32/index.mjs";

const encoder = new TextEncoder();
const grant = "cdn/p1";
const fixtures = [
	"metrics('cdn/p1/**') | where name == 'egress_bytes' | sum",
	"metrics('cdn/p1/**') | where name == 'egress_bytes' | sum by (region)",
	"metrics('cdn/p1/**') | where name == 'egress_bytes' | sum by (protocol)",
	"metrics('cdn/p1/**') | where name == 'egress_bytes' | sum by (country)",
	"metrics('cdn/p1/**') | where name == 'egress_bytes' | topk(10, value) by (country)",
	"metrics('cdn/p1/broadcast/webrtc') | where name == 'egress_bytes' | sum",
	"metrics('cdn/p1/**') | where name == 'egress_bytes' | sum by (prefix(2))",
	"metrics('cdn/p1/**') | where name == 'session' | count_distinct(session)",
	"metrics('cdn/p1/**') | where name == 'egress_bytes' | sum by (outcome)",
];

function splitPlan(api, value, text) {
	const split = api.types.Result_metrics_query_ast_Plan_metrics_query_ast_QueryError.split(value);
	if (split.tag === "Err") {
		const error = api.metrics_query.QueryError.split(split.fields._0).tag;
		split.fields._0[Symbol.dispose]();
		throw new Error(`${error}: ${text}`);
	}
	return split.fields._0;
}

function parsePlan(api, text) {
	return splitPlan(
		api,
		api.metrics_query.parse(api.copy(encoder.encode(text)), api.copy(encoder.encode(grant))),
		text,
	);
}

function canonical(api, text) {
	const plan = parsePlan(api, text);
	const result = api.types.Result_Vec_u8_metrics_query_ast_QueryError.split(api.metrics_query.encode_plan(plan));
	if (result.tag === "Err") {
		const error = api.metrics_query.QueryError.split(result.fields._0).tag;
		result.fields._0[Symbol.dispose]();
		throw new Error(`${error}: encode ${text}`);
	}
	const bytes = Uint8Array.from(api.types.Vec.split(result.fields._0));
	result.fields._0[Symbol.dispose]();
	return bytes;
}

function track(api, text) {
	const result = api.types.Result_String_metrics_query_ast_QueryError.split(api.metrics_query.name_plan(parsePlan(api, text)));
	if (result.tag === "Err") {
		const error = api.metrics_query.QueryError.split(result.fields._0).tag;
		result.fields._0[Symbol.dispose]();
		throw new Error(`${error}: name ${text}`);
	}
	const value = api.types.String.split(result.fields._0);
	result.fields._0[Symbol.dispose]();
	return value;
}

const expected = [];
const vectors = readFileSync(new URL("./metrics_query_vectors.txt", import.meta.url), "utf8")
	.trim()
	.split(/\s+/)
	.map((value) => Uint8Array.from(value.match(/../g).map((byte) => Number.parseInt(byte, 16))));
assert.equal(vectors.length, fixtures.length);
for (const load of [loadGC, loadLLVM]) {
	const api = await load();
	try {
		const bytes = fixtures.map((text) => canonical(api, text));
		for (let index = 0; index < bytes.length; index += 1) assert.deepEqual(bytes[index], vectors[index], fixtures[index]);
		if (expected.length === 0) expected.push(...bytes);
		else for (let index = 0; index < bytes.length; index += 1) assert.deepEqual(bytes[index], expected[index], fixtures[index]);

		const first = fixtures[1];
		const equivalent = "metrics('cdn/p1/**') | where region == 'eu' | where name == 'egress_bytes' | sum by (protocol, region) | every 1s";
		const normalized = "metrics('cdn/p1/**') | where name == 'egress_bytes' | where region == 'eu' | sum by (region, protocol) | every 1s";
		assert.deepEqual(canonical(api, equivalent), canonical(api, normalized));

		const named = track(api, first);
		assert.match(named, /^cdn\/p1\/.metrics\/q\//);
		const decoded = splitPlan(api, api.metrics_query.decode_track(api.copy(encoder.encode(named)), api.copy(encoder.encode(grant))), named);
		const decodedBytes = api.types.Result_Vec_u8_metrics_query_ast_QueryError.split(api.metrics_query.encode_plan(decoded));
		assert.equal(decodedBytes.tag, "Ok");
		assert.deepEqual(Uint8Array.from(api.types.Vec.split(decodedBytes.fields._0)), expected[1]);
		decodedBytes.fields._0[Symbol.dispose]();

		const direct = parsePlan(api, "metrics('cdn/p1/*') | sum");
		assert.equal(api.metrics_query.matches_plan(direct, api.copy(encoder.encode(grant)), api.copy(encoder.encode("cdn/p1")), true), true);
		assert.equal(api.metrics_query.matches_plan(direct, api.copy(encoder.encode(grant)), api.copy(encoder.encode("cdn/p1/room")), true), false);

		const unauthorized = api.metrics_query.parse(api.copy(encoder.encode("metrics('cdn/p2/**') | sum")), api.copy(encoder.encode(grant)));
		const denied = api.types.Result_metrics_query_ast_Plan_metrics_query_ast_QueryError.split(unauthorized);
		assert.equal(denied.tag, "Err");
		assert.equal(api.metrics_query.QueryError.split(denied.fields._0).tag, "Unauthorized");
		denied.fields._0[Symbol.dispose]();
	} finally {
		api.end();
	}
}

console.log("metrics_query Rust/WASM contract passed");
