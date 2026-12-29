import assert from "node:assert/strict";
import { load as loadGC } from "../.tmp/crates/metrics_core/js/index.mjs";
import { load as loadLLVM } from "../.tmp/crates/metrics_core/wasm32/index.mjs";

for (const load of [loadGC, loadLLVM]) {
	const api = await load();
	const { metrics_core: core, types } = api;
	const call = (fn, ...args) => {
		try {
			return fn(...args.map(arg => typeof arg === "string" ? api.copy(new TextEncoder().encode(arg)) :
				arg instanceof Uint8Array ? api.copy(arg) : arg));
		} finally {
			api.end();
		}
	};
	const option = (type, value) => {
		const result = types[`Option_${type}`].split(value);
		return result.tag === "Some" ? result.fields._0 : null;
	};
	for (const bits of [0n, 1n, 2n, 3n, 4n, 1n << 63n, (1n << 63n) + 1n, 0x7fefffffffffffffn]) {
		const finite = option("metrics_core_number_Finite", core.Finite.from_bits(bits));
		const value = core.Finite.get(finite);
		assert.equal(core.Finite.bits(option("metrics_core_number_Finite", core.Finite.new(value))), bits);
	}
	for (const value of [NaN, Infinity, -Infinity]) {
		assert.equal(option("metrics_core_number_Finite", core.Finite.new(value)), null);
	}
	for (const name of ["", "a//b", "*", "a/..", "a/.", ".overflow", "**", "a\\q", "a\u0085"]) {
		assert.equal(call(core.boundary_prefix, name, name), false);
	}
	assert.equal(call(core.boundary_prefix, "a\\", "a\\/b"), false);
	assert.equal(call(core.boundary_prefix, "a\\\\", "a\\\\/b"), true);
	const direct = option("metrics_core_scope_ScopeSelector", call(core.ScopeSelector.new, core.ScopeKind.make("Direct", {}), "a"));
	assert.equal(call(core.ScopeSelector.matches, direct, "a/b\\/c", false), true);
	assert.equal(call(core.ScopeSelector.matches, direct, "a/b/c", false), false);
	assert.equal(call(core.ScopeSelector.matches, direct, "a", true), true);
	for (const x of [0n, -1n, 1n, 64n, -65n, -(1n << 63n), (1n << 63n) - 1n]) {
		const n = core.zigzag(x);
		assert.equal(core.unzigzag(n), x);
		const bytes = api.copyBytes(option("Vec_u8", core.encode_varint(n)));
		const got = core.Varint.split(option("metrics_core_varint_Varint", call(core.decode_varint, bytes))).fields;
		assert.equal(got.value, n);
		assert.equal(got.length, BigInt(bytes.length));
	}
	for (const bad of [[128, 0], [255], Array(10).fill(255)]) {
		assert.equal(option("metrics_core_varint_Varint", call(core.decode_varint, Uint8Array.from(bad))), null);
	}
}
console.log("metrics_core WebAssembly contracts passed");
