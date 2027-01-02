import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load } from "../.tmp/crates/metrics_query/wasm32/index.mjs";
import { hex, replay } from "./common/parity.mjs";

const encoder = new TextEncoder();
const vectors = readFileSync(new URL("./metrics_query_vectors.txt", import.meta.url), "utf8").trim().split("\n");

function query(api) {
	const { metrics_query: own, types } = api;
	const lend = (s) => api.copy(encoder.encode(s));
	const result = (type, value) => {
		const { tag, fields } = types["Result_" + type + "_metrics_query_ast_QueryError"].split(value);
		if (tag === "Ok") return fields._0;
		throw new Error(own.QueryError.split(fields._0).tag);
	};
	const grant = (text) => {
		const { tag, fields } = types.Result_metrics_query_cases_Grant_metrics_core_scope_CoreError.split(own.Grant.parse(lend(text)));
		assert.equal(tag, "Ok");
		return fields._0;
	};
	const scope = (text) => {
		const { tag, fields } = types.Result_metrics_core_scope_Scope_metrics_core_scope_CoreError.split(api.metrics_core.Scope.parse(lend(text)));
		assert.equal(tag, "Ok");
		return fields._0;
	};
	const pair = (value) => {
		const { broadcast, track } = own.QueryTrack.split(result("metrics_query_canonical_QueryTrack", value)).fields;
		return { broadcast: types.String.split(broadcast), track: types.String.split(track) };
	};
	const parse = (text) => result("metrics_query_ast_Plan", own.parse(lend(text)));
	const authorized = (text, g) => result("metrics_query_ast_AuthorizedPlan", own.parse_authorized_binding(lend(text), g));
	return {
		grant,
		scope,
		encode: (text) => {
			const vec = result("Vec_u8", own.encode_plan(parse(text)));
			return Buffer.from(types.Vec_u8.split(vec));
		},
		decodeEncode: ({broadcast, track}, g) => {
			const plan = result("metrics_query_ast_AuthorizedPlan", own.decode_track_binding(lend(broadcast), lend(track), g));
			const vec = result("Vec_u8", own.authorized_encode(plan));
			return Buffer.from(types.Vec_u8.split(vec));
		},
		canonical: (bytes, g) => {
			const vec = result("Vec_u8", own.canonical_round_trip_binding(api.copy(bytes), g));
			return Buffer.from(types.Vec_u8.split(vec));
		},
		authorized,
		authorizedEncode: (plan) => {
			const vec = result("Vec_u8", own.authorized_encode(plan));
			return Buffer.from(types.Vec_u8.split(vec));
		},
		authorizedName: (plan) => {
			return pair(own.authorized_name(plan));
		},
		authorizedLabelMatch: (plan, key, value) => own.authorized_label_match(plan, lend(key), lend(value)),
		track: (text) => {
			return pair(own.name_plan(parse(text)));
		},
		matchesScope: (text, g, s, overflow) => own.authorized_matches_scope(authorized(text, g), s, overflow),
		matches: (text, key, value) => own.labels_case(parse(text), lend(key), lend(value)),
		check: (signal, rate, aggregate) => result("unit", own.check_signal_operator(signal, rate, aggregate)),
	};
}

const api = await load();
api.arena(() => {
	const q = query(api);
	const g = q.grant("cdn/p1");
	for (const line of vectors) {
		const at = line.indexOf(" ");
		const expected = Buffer.from(line.slice(0, at), "hex");
		const text = line.slice(at + 1);
		assert.deepEqual(q.encode(text), expected, text);
		assert.equal(expected[0], 3);
		const name = q.track(text);
		assert.deepEqual(q.decodeEncode(name, g), expected);
		assert.deepEqual(q.canonical(expected, g), expected);
	}

	assert.equal(q.matchesScope("metrics('cdn/p1/**','bytes')|sum", g, q.scope("cdn/p1/child"), false), true);
	assert.equal(q.matchesScope("events('cdn/p10/**')", api.metrics_query.Grant.root(), q.scope("cdn/p10"), false), true);
	assert.throws(() => q.authorized("events('cdn/p10/**')", g), /Unauthorized/);
	assert.equal(q.matchesScope("events('overflow(cdn/p1/live)')", g, q.scope("cdn/p1/live"), true), true);
	assert.equal(q.matchesScope("events('overflow(cdn/p1/live)')", g, q.scope("cdn/p1/live"), false), false);
	const all = api.metrics_query.Grant.root;
	assert.equal(q.matchesScope("events('overflow(foo')", all(), q.scope("overflow(foo"), false), true);
	assert.equal(q.matchesScope("events('overflow(foo')", all(), q.scope("overflow(foo"), true), false);
	for (const rank of ["0.", "1."]) {
		assert.throws(() => q.encode(`metrics('cdn/p1','bytes')|increase(1s)|histogram_quantile(${rank})`), /Invalid/);
	}
	assert.throws(() => q.encode("metrics('cdn/p1','bytes')|sum by (x)|rate(1s)"), /Invalid/);
	assert.throws(() => q.encode("metrics('cdn/p1','bytes')|topk(1,value)|sum by (x)"), /Invalid/);
	assert.throws(() => q.encode(`events('cdn/p1')|where x=='${"''".repeat(513)}'`), /Limit/);
	assert.throws(() => q.encode("events('cdn/p1')|where x in ('a')"), /NonCanonical/);
	assert.throws(() => q.encode("events('cdn/p1')|stale 30s"), /Invalid/);
	assert.throws(() => q.encode("metrics('cdn/p1','bytes')|increase(1s)|histogram_quantile(1.000001)"), /Invalid/);
	assert.throws(() => q.matchesScope("metrics('cdn/p2/**','bytes')|sum", g, q.scope("cdn/p2/child"), false), /Unauthorized/);
	assert.throws(() => q.encode("metrics('cdn/p1/**')|sum"), /Invalid/);
	assert.throws(() => q.encode("metrics('cdn/p1/**','bytes')|sum|topk(1,value)"), /Invalid/);
	assert.throws(() => q.encode("metrics('cdn/p1/**','bytes')|where x in ('a','a')|sum"), /NonCanonical/);
	assert.throws(() => q.encode("metrics('cdn/p1/**','bytes')|where x!='a'|where x!='b'|where x=='b'|sum"), /Invalid/);
	assert.throws(() => q.encode("metrics('cdn/p1/**','bytes')|rate(999ms)|sum"), /Invalid/);
	assert.doesNotThrow(() => q.encode("events('cdn/p1')|count|every 1m|stale 2m"));
	assert.throws(() => q.encode("events('cdn/p1')|count|every 1m|stale 50s"), /Invalid/);
	assert.equal(q.matches("events('cdn/p1')|where name!='x'", "missing", "y"), false);
	assert.equal(q.matches("events('cdn/p1')|where x~='e?*'", "x", "e😊"), true);
	assert.equal(q.matches("events('cdn/p1')|where x~='e?*'", "x", "e"), false);
	assert.throws(() => q.encode("metrics('cdn/p1/**','bytes')|where __internal=='x'|sum"), /Invalid/);

	const authorized = q.authorized("metrics('cdn/p1/**','bytes')|where name=='pod'|sum", g);
	assert.deepEqual(q.authorizedEncode(authorized), q.encode("metrics('cdn/p1/**','bytes')|where name=='pod'|sum"));
	assert.equal(q.authorizedName(authorized).broadcast, ".metrics/cdn/p1");
	assert.match(q.authorizedName(authorized).track, /^q\//);
	for (const [scope, fits] of [["a".repeat(4087), true], ["a".repeat(4088), false], ["a".repeat(4096), false], [Array(31).fill("x").join("/"), true], [Array(32).fill("x").join("/"), false], ["a\\/.metrics/b", true]]) {
		const text = "events('" + scope + "')";
		const bytes = q.encode(text);
		assert.deepEqual(q.canonical(bytes, all()), bytes);
		if (!fits) assert.throws(() => q.track(text), /Limit/);
		else {
			const pair = q.track(text);
			assert.deepEqual(pair, { broadcast: ".metrics/" + scope, track: q.track("events('a')").track });
			assert.deepEqual(q.decodeEncode(pair, all()), bytes);
		}
	}
	assert.equal(q.authorizedLabelMatch(authorized, "name", "pod"), true);
	assert.equal(q.authorizedLabelMatch(authorized, "name", "other"), false);
	assert.equal(api.metrics_query.authorized_matches_scope(authorized, q.scope("cdn/p1/child"), false), true);
	assert.throws(() => q.authorized("metrics('cdn/p2/**','bytes')|sum", g), /Unauthorized/);

	q.check(api.metrics_query.SignalKind.make("Counter", {}), api.metrics_query.RateOp.make("Rate", { window_ms: 1000n }), api.metrics_query.AggregateOp.make("Sum", {}));
	assert.throws(() => q.check(api.metrics_query.SignalKind.make("Gauge", {}), api.metrics_query.RateOp.make("Rate", { window_ms: 1000n }), api.metrics_query.AggregateOp.make("Sum", {})), /TypeMismatch/);
	assert.throws(() => q.encode("metrics('cdn/p1/**','bytes')|histogram_quantile(0.99)"), /TypeMismatch/);

	const noncanonical = q.encode("events('cdn/p1')|where x in ('a','b')");
	noncanonical[noncanonical.length - 1] = 0x61;
	assert.throws(() => q.canonical(noncanonical, g), /NonCanonical/);

	assert.equal(api.metrics_query.query_cases(api.copy(new Uint8Array())), 0);
});

const { metrics_query: own, types } = api;
/** The value inside, or the name of the error. */
const attempt = (type, value, then) => {
	const { tag, fields } = types[`Result_${type}_metrics_query_ast_QueryError`].split(value);
	return tag === "Ok" ? then(fields._0) : own.QueryError.split(fields._0).tag;
};
const bytes = (value) => attempt("Vec_u8", value, (it) => hex(types.Vec_u8.split(it)));
const authorized = (value) => attempt("metrics_query_ast_AuthorizedPlan", value, (plan) => bytes(own.authorized_encode(plan)));
const cdn = () => query(api).grant("cdn/p1");
replay(api, "metrics_query", {
	plan: (input) => authorized(own.decode_plan_binding(api.copy(input), cdn())),
	track: (input) => {
		const at = input.indexOf(0xff);
		return authorized(own.decode_track_binding(api.copy(input.subarray(0, at)), api.copy(input.subarray(at + 1)), cdn()));
	},
	text: (input) => attempt("metrics_query_ast_Plan", own.parse_bytes(api.copy(input)), (plan) => bytes(own.encode_plan(plan))),
});

console.log("metrics_query v3 Rust/WASM contract passed");
