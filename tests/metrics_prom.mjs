import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load } from "../.tmp/crates/metrics_prom/wasm32/index.mjs";
import { hex, replay } from "./common/parity.mjs";

const encoder = new TextEncoder();
const NOW_MS = 1767000061000n;
const LIMIT = 16;

const api = await load();
const { metrics_prom: own, metrics_wire: wire, metrics_core: core, types } = api;

const option = (type, value) => {
	const { tag, fields } = types[`Option_${type}`].split(value);
	return tag === "Some" ? fields._0 : null;
};
const text = (value) => types.str.split(option("str", value));
const range = (count) => Array.from({ length: count }, (_, index) => index);

/** The decoded request, or the name of its error. */
function decode(format, input, { grant = "tenant", role = "Tenant" } = {}) {
	const parsed = grant === null ? own.Grant.root() : option("metrics_prom_bindings_Grant", own.Grant.parse(api.copy(encoder.encode(grant))));
	const made = types.Result_metrics_wire_model_RunId_metrics_wire_model_WireError.split(wire.RunId.new(77n));
	assert.equal(made.tag, "Ok");
	const peer = [parsed, core.PrincipalRole.make(role, {}), api.copy(encoder.encode("tenant/service")), made.fields._0, 5n];
	const result = format === null
		? own.decode_prw2(api.copy(input), ...peer, LIMIT)
		: own.decode_text(api.copy(input), own.TextFormat.make(format, {}), ...peer, NOW_MS, LIMIT);
	const { tag, fields } = types.Result_metrics_prom_collect_Decoded_metrics_prom_auth_PromError.split(result);
	return tag === "Ok" ? fields._0 : own.PromError.split(fields._0).tag;
}

/** What `answer` of the Rust suite says of a request: what was left out, where, and the frames. */
function answer(decoded) {
	if (typeof decoded === "string") return decoded;
	const { Decoded } = own;
	const { fields: drops } = own.DropCounts.split(Decoded.drops(decoded));
	const scopes = range(Decoded.quality_count(decoded)).map((at) => {
		const quality = option("metrics_core_quality_DataQuality", Decoded.quality(decoded, at));
		return ` ${text(Decoded.quality_scope(decoded, at))}:${core.DataQuality.bits(quality)}`;
	});
	const frames = range(Decoded.batch_count(decoded)).map((at) => {
		const { tag, fields } = types.Result_Vec_u8_metrics_prom_auth_PromError.split(own.encode_batch(decoded, at));
		assert.equal(tag, "Ok");
		return hex(types.Vec_u8.split(fields._0));
	});
	const losses = `invalid=${drops.invalid_value} negative=${drops.negative_counter} time=${drops.timestamp} unsupported=${drops.unsupported}`;
	return `${losses} labels=${drops.labels} starts=${Decoded.starts_discarded(decoded)}${scopes.join("")}|${frames.join(",")}`;
}

// Who may write what has to hold here without the help of any recorded answer.
api.arena(() => {
	const line = (labels) => encoder.encode(`{${labels}} 1\n`);
	const ask = (labels, peer) => answer(decode("Prometheus", line(labels), peer)).split("|")[0];
	const fine = "invalid=0 negative=0 time=0 unsupported=0 labels=0 starts=0";
	assert.equal(ask('"up"'), fine);
	assert.equal(ask('"up",moq_scope="tenant/other"'), fine);
	assert.equal(ask('"up",moq_scope="tenants"'), "Unauthorized");
	assert.equal(ask('"moq.x"'), "Unauthorized");
	assert.equal(ask('"moq.x"', { role: "Relay" }), fine);
	assert.equal(ask('"up",moq_scope=".self/node"', { grant: null, role: "Relay" }), "Unauthorized");
	assert.equal(ask('"up",moq_scope=".self/node"', { grant: null, role: "System" }), fine);
});

const vmagent = readFileSync(new URL("./metrics_prom/vmagent.hex", import.meta.url), "utf8").trim();
api.arena(() => assert.equal(decode(null, new Uint8Array(Buffer.from(vmagent, "hex"))), "Unsupported"));

replay(api, "metrics_prom", {
	openmetrics: (input) => answer(decode("OpenMetrics", input)),
	prometheus: (input) => answer(decode("Prometheus", input)),
	prw2: (input) => answer(decode(null, input)),
});

console.log("metrics_prom wasm32 contract passed");
