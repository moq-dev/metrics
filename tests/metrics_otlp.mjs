import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { load } from "../.tmp/crates/metrics_otlp/wasm32/index.mjs";
import { hex, replay } from "./common/parity.mjs";

const encoder = new TextEncoder();
const api = await load();
const { types, metrics_core: core, metrics_otlp: own, metrics_wire: wire } = api;

const option = (type, value) => {
	const { tag, fields } = types[`Option_${type}`].split(value);
	return tag === "Some" ? fields._0 : null;
};
const attempt = (type, value, then) => {
	const { tag, fields } = types[`Result_${type}_metrics_otlp_report_OtlpError`].split(value);
	return tag === "Ok" ? then(fields._0) : own.OtlpError.split(fields._0).tag;
};
const counts = (drops) => {
	const { fields } = own.Drops.split(drops);
	return ["invalid_value", "negative_counter", "timestamp", "metadata", "kind", "histogram", "budget"].map((it) => fields[it]).join(",");
};
const text = (value) => {
	const lent = option("str", value);
	return lent === null ? null : types.str.split(lent);
};

/** The same lines as `dump` of the Rust suite. */
function dump(result) {
	return attempt("metrics_otlp_export_Export", result, (it) => {
		const { Export } = own;
		const drops = counts(Export.drops(it));
		const lines = [`${Export.point_count(it)} ${drops} ${Export.bounds_dropped(it)} ${Export.attributes_omitted(it)} ${Export.sums_omitted(it)}`];
		for (let index = 0; index < Export.scope_count(it); index++) {
			const quality = core.DataQuality.bits(option("metrics_core_quality_DataQuality", Export.scope_quality(it, index)));
			const lost = counts(option("metrics_otlp_report_Drops", Export.scope_drops(it, index)));
			lines.push(`${text(Export.scope(it, index))} ${quality} ${lost}`);
		}
		for (let index = 0; index < Export.batch_count(it); index++) {
			const { tag, fields } = types.Result_Vec_u8_metrics_wire_model_WireError.split(Export.encode_batch(it, index));
			assert.equal(tag, "Ok");
			lines.push(hex(types.Vec_u8.split(fields._0)));
		}
		lines.push(attempt("Vec_u8", Export.protobuf_response(it), (bytes) => hex(types.Vec_u8.split(bytes))));
		lines.push(attempt("String", Export.json_response(it), (value) => types.String.split(value)));
		return lines.join("\n");
	});
}

const lend = (value) => api.copy(encoder.encode(value));
const runId = () => {
	const { tag, fields } = types.Result_metrics_wire_model_RunId_metrics_wire_model_WireError.split(wire.RunId.new(1n));
	assert.equal(tag, "Ok");
	return fields._0;
};
const principal = (grant, role, base) => {
	const made = core.PrincipalRole.make(role, {});
	const value = grant === null ? own.Principal.root(made, lend(base)) : own.Principal.scoped(lend(grant), made, lend(base));
	const { tag, fields } = types.Result_metrics_otlp_principal_Principal_metrics_otlp_report_OtlpError.split(value);
	return tag === "Ok" ? fields._0 : own.OtlpError.split(fields._0).tag;
};
const json = (body, who) => dump(own.decode_json(lend(JSON.stringify(body)), who, runId(), 7n));
const gauge = (name, scope) => ({
	resourceMetrics: [{
		resource: { attributes: scope ? [{ key: "metrics.scope", value: { stringValue: scope } }] : [] },
		scopeMetrics: [{ metrics: [{ name, gauge: { dataPoints: [{ timeUnixNano: "5000000", asInt: "9007199254740993" }] } }] }],
	}],
});

api.arena(() => {
	const tenant = principal("tenant", "Tenant", "tenant/app");
	assert.match(json(gauge("load"), tenant), /^1 0,0,0,0,0,0,0 0 0 0\ntenant\/app 0 0,0,0,0,0,0,0\n4d573031/);
	assert.match(json(gauge("load", "tenant/other"), tenant), /\ntenant\/other 0 /);
	assert.equal(json(gauge("load", "other"), tenant), "Unauthorized");
	assert.equal(json(gauge("load", "tenant/../other"), tenant), "InvalidScope");
	assert.equal(json(gauge("moq.bytes"), tenant), "Unauthorized");
	assert.match(json(gauge("moq.bytes"), principal("tenant", "Relay", "tenant/app")), /^1 /);
	assert.match(json(gauge("load", ".self/disk"), principal(null, "System", "tenant")), /\n\.self\/disk 0 /);
	assert.equal(principal("tenant", "Tenant", "other"), "Unauthorized");
	assert.equal(json([], tenant), "Malformed");
	assert.equal(dump(own.decode_protobuf(api.copy(new Uint8Array(4 * 1024 * 1024 + 1)), tenant, runId(), 7n)), "Limit");
	const explicit = {
		resourceMetrics: [{
			scopeMetrics: [{
				scope: { name: "meter", version: "1" },
				metrics: [{ name: "latency", histogram: { aggregationTemporality: 1, dataPoints: [{
					startTimeUnixNano: "1000000000000000", timeUnixNano: "1000005000000000", count: "3",
					bucketCounts: [1, 1, 1], explicitBounds: [1, 2], sum: -1,
				}] } }],
			}],
		}],
	};
	const decoded = attempt("metrics_otlp_export_Export", own.decode_json(lend(JSON.stringify(explicit)), tenant, runId(), 7n), (it) => it);
	assert.equal(own.Export.rejected_data_points(decoded), 0n);
	assert.equal(own.Export.sums_omitted(decoded), 1);
	assert.equal(own.Export.batch_count(decoded), 1);
});

api.arena(() => {
	const tenant = principal("tenant", "Tenant", "tenant/app");
	const body = JSON.stringify(gauge("load"));
	assert.equal(dump(own.decode_json(lend(body.replace('"9007199254740993"', '"9\\u003007199254740993"')), tenant, runId(), 7n)),
		dump(own.decode_json(lend(body), tenant, runId(), 7n)));
	// Each point yields 125 finite buckets, +Inf, count and sum. The last
	// expansion fits exactly, provided the unsupported sum cost no samples.
	const point = {
		timeUnixNano: "5000000", count: "0", sum: 0,
		explicitBounds: Array.from({ length: 125 }, (_, i) => i), bucketCounts: Array(126).fill("0"),
	};
	const metrics = [
		{ name: "unsupported", sum: { dataPoints: [{}] } },
		{ name: "wide", histogram: { aggregationTemporality: 2, dataPoints: Array(2048).fill(point) } },
		{ name: "sibling", gauge: { dataPoints: [{ timeUnixNano: "5000000", asInt: "1" }] } },
	];
	const input = JSON.stringify({ resourceMetrics: [{ scopeMetrics: [{ metrics }] }] });
	const decoded = attempt("metrics_otlp_export_Export", own.decode_json(lend(input), tenant, runId(), 7n), (it) => it);
	assert.equal(counts(own.Export.drops(decoded)), "0,0,0,0,1,0,1");
	assert.equal(own.Export.rejected_data_points(decoded), 2n);
});

for (const line of readFileSync(new URL("../rattle/metrics_otlp/mir/cases.txt", import.meta.url), "utf8").trim().split("\n")) {
	const [name, input, answer] = line.split(" ");
	api.arena(() => assert.equal(own[name](api.copy(new Uint8Array(Buffer.from(input, "hex")))), BigInt(answer), line));
}

replay(api, "metrics_otlp", { export: (input) => dump(own.tenant_case(api.copy(input))) });

console.log("metrics_otlp wasm32 contract passed");
