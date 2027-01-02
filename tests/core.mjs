import assert from "node:assert/strict";
import { load } from "../.tmp/crates/metrics_core/wasm32/index.mjs";
import { replay } from "./common/parity.mjs";

const api = await load();
api.arena(() => {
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
	const coreResult = (type, value) => {
		const result = types[`Result_${type}_metrics_core_scope_CoreError`].split(value);
		return result.tag === "Ok"
			? { ok: true, value: result.fields._0 }
			: { ok: false, error: core.CoreError.split(result.fields._0).tag };
	};
	const required = (type, value) => {
		const result = coreResult(type, value);
		assert.equal(result.ok, true);
		return result.value;
	};
	for (const bits of [0n, 1n, 2n, 3n, 4n, 1n << 63n, (1n << 63n) + 1n, 0x7fefffffffffffffn]) {
		const finite = option("metrics_core_number_Finite", core.Finite.from_bits(bits));
		const value = core.Finite.get(finite);
		assert.equal(core.Finite.bits(option("metrics_core_number_Finite", core.Finite.new(value))), bits);
	}
	for (const value of [NaN, Infinity, -Infinity]) {
		assert.equal(option("metrics_core_number_Finite", core.Finite.new(value)), null);
	}
	assert.equal(option("metrics_core_hash_HashSeed", core.HashSeed.new(0n, 0n)), null);
	const hashPair = () => {
		const seed = option("metrics_core_hash_HashSeed", core.HashSeed.new(0x0123456789abcdefn, 0xfedcba9876543210n));
		return call(core.SeededState.pair, core.SeededState.new(seed), "a", "bc");
	};
	assert.equal(hashPair(), hashPair());
	const { NonNegativeFinite: magnitude, Grant, ReadGrant, Scope, ScopeSelector, PrincipalRole, TimeRange, DataQuality } = core;
	const direct = required("metrics_core_scope_ScopeSelector", call(ScopeSelector.new, core.ScopeKind.make("Direct", {}), "a"));
	const fromNumber = x => option("metrics_core_number_NonNegativeFinite", magnitude.new(x));
	const fromBits = x => option("metrics_core_number_NonNegativeFinite", magnitude.from_bits(x));
	for (const x of [NaN, Infinity, -Infinity, -1, -Number.MIN_VALUE]) assert.equal(fromNumber(x), null);
	for (const bits of [0x8000000000000001n, 0x7ff0000000000000n, 0x7ff0000000000001n]) assert.equal(fromBits(bits), null);
	for (const x of [0, -0, Number.MIN_VALUE, Number.MAX_VALUE]) assert.equal(magnitude.get(fromNumber(x)), Math.abs(x));
	assert.equal(magnitude.bits(fromBits(1n << 63n)), 0n);
	assert.equal(magnitude.bits(fromNumber(-0)), 0n);

	const scope = path => {
		const result = coreResult("metrics_core_scope_Scope", call(Scope.parse, path));
		return result.ok ? result.value : null;
	};
	for (const [path, overflow, expected] of [
		["a/b\\/c", false, true], ["a/b/c", false, false], ["a", true, true], ["aa/b", false, false],
	]) {
		assert.equal(call(ScopeSelector.matches, direct, path, overflow), expected);
		assert.equal(ScopeSelector.matches_scope(direct, scope(path), overflow), expected);
	}
	const grant = path => {
		const result = coreResult("metrics_core_bindings_Grant", call(Grant.parse, path));
		return result.ok ? result.value : null;
	};
	const selector = path => {
		const result = coreResult("metrics_core_scope_ScopeSelector",
			call(ScopeSelector.new, core.ScopeKind.make("Recursive", {}), path));
		return result.ok ? result.value : null;
	};
	for (const path of ["", "*", ".metrics", ".metrics/a", "a/.metrics", "tenant/.metrics/q/evil"]) {
		assert.equal(coreResult("metrics_core_scope_Scope", call(Scope.parse, path)).error, "Invalid");
		assert.equal(call(core.valid_scope, path), false);
		assert.equal(coreResult("metrics_core_bindings_Grant", call(Grant.parse, path)).error, "Invalid");
		assert.equal(coreResult("metrics_core_scope_ScopeSelector",
			call(ScopeSelector.new, core.ScopeKind.make("Recursive", {}), path)).error, "Invalid");
	}
	const root = Grant.root();
	assert.equal(Grant.allows_root_overflow(root), true);
	for (const [prefix, path, expected] of [
		["a", "a", true], ["a", "a/b", true], ["a/b", "a", false], ["a", "ab", false],
		["a", "a\\/b", false], ["a\\/b", "a\\/b/中", true], ["root", ".self", false],
	]) {
		const g = grant(prefix);
		const s = scope(path);
		const sel = selector(path);
		assert.equal(types.str.split(ScopeSelector.prefix(sel)), path);
		assert.equal(Grant.allows_root_overflow(g), false);
		assert.equal(Grant.allows(g, s), expected);
		assert.equal(Grant.allows_selector(g, sel), expected);
		assert.equal(Grant.allows(root, s), true);
		assert.equal(Grant.allows_selector(root, sel), true);
	}
	for (const [path, system] of [
		[".self", true], [".self/cam", true], [".selfish", false], [".self\\/cam", false],
		["acme/.self", false], ["acme/.hidden/cam", false], ["acme/.metrics2", false],
	]) {
		const s = scope(path);
		const sel = selector(path);
		assert.equal(Scope.is_system_scope(s), system);
		for (const role of ["Tenant", "Relay", "System"]) {
			assert.equal(call(PrincipalRole.allows_read, PrincipalRole.make(role, {}), s), role === "System" || !system);
			const rg = option("metrics_core_bindings_ReadGrant", ReadGrant.new(grant(path), PrincipalRole.make(role, {})));
			assert.equal(rg !== null, role === "System" || !system);
		}
		assert.equal(option("metrics_core_bindings_ReadGrant", ReadGrant.new(Grant.root(), PrincipalRole.make("Tenant", {}))), null);
		const relayRoot = option("metrics_core_bindings_ReadGrant", ReadGrant.new(Grant.root(), PrincipalRole.make("Relay", {})));
		const systemRoot = option("metrics_core_bindings_ReadGrant", ReadGrant.new(Grant.root(), PrincipalRole.make("System", {})));
		assert.equal(ReadGrant.allows_system(relayRoot), false);
		assert.equal(ReadGrant.allows_system(systemRoot), true);
		assert.equal(ReadGrant.allows(relayRoot, s), !system);
		assert.equal(ReadGrant.allows_selector(relayRoot, sel), !system);
		assert.equal(call(ReadGrant.allows_prom_scope, relayRoot, path), !system);
		assert.equal(ReadGrant.allows(systemRoot, s), true);
		assert.equal(ReadGrant.allows_selector(systemRoot, sel), true);
		assert.equal(call(ReadGrant.allows_prom_scope, systemRoot, path), true);
		const tenantAcme = option("metrics_core_bindings_ReadGrant", ReadGrant.new(grant("acme"), PrincipalRole.make("Tenant", {})));
		assert.equal(call(ReadGrant.allows_prom_scope, tenantAcme, path), true);
		assert.equal(call(core.valid_scope, path), true);
		for (const [name, reserved] of [["moq", true], ["moq.", true], ["moq.session", true], ["moqs", false]]) {
			const allows = role => call(PrincipalRole.allows_write, PrincipalRole.make(role, {}), s, name);
			assert.equal(allows("Tenant"), !system && !reserved);
			assert.equal(allows("Relay"), !system);
			assert.equal(allows("System"), true);
		}
	}
	for (const key of ["name", "kind", "_", "_x", "a__b"]) assert.equal(call(core.valid_peer_label_key, key, 4n), true);
	for (const key of ["", "__", "__id", "\n", "longer"]) assert.equal(call(core.valid_peer_label_key, key, 4n), false);
	assert.equal(call(core.valid_peer_label_key, "é", 1n), false);

	const closed = (a, b) => option("metrics_core_time_TimeRange", TimeRange.closed(a, b));
	const max = (1n << 64n) - 1n;
	assert.equal(closed(1n, 1n), null);
	assert.equal(closed(max, 0n), null);
	const range = closed(1n, max);
	const live = TimeRange.live(max);
	assert.equal(TimeRange.start_ms(range), 1n);
	assert.equal(option("u64", TimeRange.end_ms(range)), max);
	assert.equal(option("u64", TimeRange.end_ms(live)), null);
	assert.equal(TimeRange.contains(range, 0n), false);
	assert.equal(TimeRange.contains(range, 1n), true);
	assert.equal(TimeRange.contains(range, max - 1n), true);
	assert.equal(TimeRange.contains(range, max), false);
	assert.equal(TimeRange.contains(live, max), true);
	assert.equal(TimeRange.overlaps(range, live), false);
	assert.equal(TimeRange.overlaps(live, range), false);
	assert.equal(TimeRange.overlaps(range, closed(0n, 1n)), false);
	assert.equal(TimeRange.overlaps(range, TimeRange.live(max - 1n)), true);
	assert.equal(TimeRange.overlaps(live, live), true);

	const quality = bits => option("metrics_core_quality_DataQuality", DataQuality.from_bits(bits));
	assert.equal(quality(32), null);
	let combined = DataQuality.exact();
	assert.equal(DataQuality.bits(combined), 0);
	for (const [i, flag] of [DataQuality.overflow_folded, DataQuality.overflow_excluded, DataQuality.cardinality_shed,
		DataQuality.late_or_lagged, DataQuality.type_mismatch_skipped].entries()) {
		assert.equal(DataQuality.bits(flag()), 1 << i);
		combined = DataQuality.union(combined, flag());
	}
	assert.equal(DataQuality.bits(combined), 31);
	assert.equal(DataQuality.bits(DataQuality.union(combined, quality(17))), 31);
	assert.equal(DataQuality.is_exact(DataQuality.exact()), true);
	assert.equal(DataQuality.is_exact(DataQuality.overflow_folded()), false);
	assert.equal(DataQuality.contains(combined, quality(17)), true);
	assert.equal(DataQuality.contains(DataQuality.overflow_folded(), quality(17)), false);
	assert.equal(DataQuality.contains(combined, DataQuality.exact()), true);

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
});

const { metrics_core: core, types } = api;
const present = (type, value) => {
	if (type === "metrics_core_scope_Scope") {
		const result = types[`Result_${type}_metrics_core_scope_CoreError`].split(value);
		return result.tag === "Ok" ? result.fields._0 : null;
	}
	const result = types[`Option_${type}`].split(value);
	return result.tag === "Some" ? result.fields._0 : null;
};
replay(api, "metrics_core", {
	scope: (input) => {
		const scope = present("metrics_core_scope_Scope", core.Scope.parse(api.copy(input)));
		return scope === null ? "none" : `${core.Scope.is_system_scope(scope)} ${types.str.split(core.Scope.as_str(scope))}`;
	},
	hash: (input) => {
		const view = new DataView(input.buffer, input.byteOffset, input.byteLength);
		const [key0, key1, number] = [0, 8, 16].map((at) => view.getBigUint64(at, true));
		const state = core.SeededState.new(present("metrics_core_hash_HashSeed", core.HashSeed.new(key0, key1)));
		const at = 25 + input[24];
		const [first, second, rest] = [input.slice(25, at), input.slice(at), input.slice(25)].map((part) => api.copy(part));
		const hashes = [
			core.SeededState.pair(state, first, second),
			core.SeededState.prefix(state, number, second),
			core.SeededState.emitter(state, number),
			core.SeededState.symbol(state, rest),
			core.SeededState.bytes(state, rest),
		];
		return `[${hashes.join(", ")}] ${core.SeededState.epoch(state, number)}`;
	},
	varint: (input) => {
		const got = present("metrics_core_varint_Varint", core.decode_varint(api.copy(input)));
		if (got === null) return "none";
		const { value, length } = core.Varint.split(got).fields;
		return `${value} ${length}`;
	},
});
console.log("metrics_core wasm32 contracts passed");
