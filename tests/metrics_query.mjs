import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load as loadGC } from "../.tmp/js/index.mjs";
import { load as loadLLVM } from "../.tmp/wasm32/index.mjs";

const encoder = new TextEncoder();
const grant = "cdn/p1";

function query(api, text) {
	const own = api.metrics_query;
	const result = own.parse(api.copy(encoder.encode(text)), api.copy(encoder.encode(grant)));
	const split = api.types.Result_metrics_query_ast_Plan_metrics_query_ast_QueryError.split(result);
	if (split.tag === "Err") {
		const error = own.QueryError.split(split.fields._0).tag;
		split.fields._0[Symbol.dispose]();
		throw new Error(`${error}: ${text}`);
	}
	return split.fields._0;
}

function resultTag(api, value) {
	const split = api.types.Result_Vec_u8_metrics_query_ast_QueryError.split(value);
	if (split.tag === "Err") return { error: api.metrics_query.QueryError.split(split.fields._0).tag };
	const bytes = api.types.Vec.split(split.fields._0);
	split.fields._0[Symbol.dispose]();
	return bytes;
}

function canonical(api, text) {
	const plan = query(api, text);
	try {
		return resultTag(api, api.metrics_query.encode_plan(plan));
	} finally {
		api.end();
	}
}

for (const load of [loadGC, loadLLVM]) {
	const api = await load();
	const first = "metrics('cdn/p1/**') | where region == 'eu' | where name == 'egress_bytes' | sum by (protocol, region) | every 1s";
	const second = "metrics('cdn/p1/**') | where name == 'egress_bytes' | where region == 'eu' | sum by (region, protocol) | every 1s";
	assert.deepEqual(canonical(api, first), canonical(api, second));

	const own = api.metrics_query;
	const named = query(api, first);
	const trackResult = own.name_plan(named);
	const track = api.types.Result_String_metrics_query_ast_QueryError.split(trackResult);
	assert.equal(track.tag, "Ok");
	assert.match(api.types.String.split(track.fields._0), /^cdn\/p1\/\.metrics\/q\//);
	track.fields._0[Symbol.dispose]();
	api.end();

	const unauthorized = own.parse(api.copy(encoder.encode("metrics('cdn/p2/**') | sum")), api.copy(encoder.encode(grant)));
	const denied = api.types.Result_metrics_query_ast_Plan_metrics_query_ast_QueryError.split(unauthorized);
	assert.equal(denied.tag, "Err");
	assert.equal(own.QueryError.split(denied.fields._0).tag, "Unauthorized");
	denied.fields._0[Symbol.dispose]();
	api.end();

	api.end();
}

console.log("metrics_query Rust/WASM contract passed");
