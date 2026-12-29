import assert from "node:assert/strict";
import { load } from "../.tmp/crates/metrics_sketch/wasm32/index.mjs";

const api = await load();
api.arena(() => {
	const { metrics_core: { Finite }, metrics_sketch: { ExpHistogram: H, BucketRun, bucket_index }, types } = api;
	const optionFinite = types.Option_metrics_core_number_Finite;
	const optionHistogram = types.Option_metrics_sketch_exp_ExpHistogram;
	const some = (type, value) => {
		const result = type.split(value);
		assert.equal(result.tag, "Some");
		return result.fields._0;
	};
	const finite = value => some(optionFinite, Finite.new(value));
	const make = scale => H.new(scale, 160);
	const observe = (h, x, n = 1n) => assert.equal(H.observe(h, finite(x), n), true);
	const quantile = (h, q) => Finite.get(some(optionFinite, H.quantile(h, finite(q))));
	const runs = (h, negative) => {
		const len = negative ? H.negative_len(h) : H.positive_len(h);
		const get = negative ? H.negative_run : H.positive_run;
		return Array.from({length: Number(len)}, (_, i) => {
			const {offset, count} = BucketRun.split(some(types.Option_metrics_sketch_exp_BucketRun, get(h, BigInt(i)))).fields;
			return [offset, count];
		});
	};

	const histogram = make(8);
	const values = [-1, 0, 0.05, 0.1, 1, 2, 5];
	for (const value of values) observe(histogram, value);
	assert.equal(H.count(histogram), 7n);
	assert.equal(H.positive_count(histogram) + H.negative_count(histogram) + H.zero_count(histogram), 7n);
	let last = -Infinity;
	for (const [rank, expected] of values.entries()) {
		const got = quantile(histogram, rank / 6);
		assert.ok(got >= last);
		// At scale 8 a bucket spans a factor of 2^(1/256).
		assert.ok(Math.abs(got - expected) <= Math.abs(expected) * (2 ** (1 / 256) - 1));
		last = got;
	}
	assert.equal(bucket_index(finite(1), 8), -1);
	assert.equal(optionFinite.split(Finite.new(NaN)).tag, "None");

	const tiny = Number.MIN_VALUE;
	for (const [scale, i, below] of [[3, 1, 0x3ff172b83c7d517an], [8, 4, 0x3ff02c9a3e778060n], [20, 21, 0x3ff0000e8e629660n]]) {
		const view = new DataView(new ArrayBuffer(8));
		view.setBigUint64(0, below);
		assert.equal(bucket_index(finite(view.getFloat64(0)), scale), i - 1);
		view.setBigUint64(0, below + 1n);
		assert.equal(bucket_index(finite(view.getFloat64(0)), scale), i);
	}
	for (const sign of [-1, 1]) {
		for (const scale of [-4, 0, 1, 8, 20]) {
			for (const bits of [1, 2, 3, 4]) {
				const x = sign * bits * tiny;
				const offset = Math.ceil(Math.log2(Math.abs(x)) * 2 ** scale) - 1;
				assert.equal(bucket_index(finite(x), scale), offset);
				const h = make(scale);
				observe(h, x);
				assert.equal(H.fold_zero(h, finite(0)), true);
				const empty = make(-4);
				assert.equal(H.merge(h, empty), true);
				assert.equal(H.merge(empty, h), true);
				for (const got of [h, empty]) {
					assert.equal(H.scale(got), scale);
					assert.equal(H.zero_count(got), 0n);
					assert.deepEqual(runs(got, sign < 0), [[offset, 1n]]);
					assert.equal(quantile(got, 0.5), x);
				}
				assert.equal(H.count(some(optionHistogram, H.sub_delta(empty, h))), 0n);
				const wider = make(scale);
				assert.ok(H.fold_zero(wider, finite(tiny)));
				assert.ok(H.merge(wider, h));
				assert.ok(H.fold_zero(h, finite(tiny)));
				const folded = offset < Math.ceil(-1073 * 2 ** scale) - 1 ? 1n : 0n;
				for (const got of [h, wider]) {
					assert.equal(H.zero_count(got), folded);
					assert.equal(H.positive_count(got) + H.negative_count(got), 1n - folded);
				}
			}
		}
	}
	const previous = make(0);
	const current = make(8);
	for (const sign of [-1, 1]) {
		observe(previous, sign * tiny);
		for (const bits of [1, 2, 3, 4]) observe(current, sign * bits * tiny);
	}
	const delta = some(optionHistogram, H.sub_delta(current, previous));
	assert.equal(H.count(delta), 6n);
	assert.ok(H.downscale(current, 0));
	for (const negative of [true, false]) {
		assert.deepEqual(runs(current, negative), [[-1075, 1n], [-1074, 1n], [-1073, 2n]]);
		assert.deepEqual(runs(delta, negative), [[-1074, 1n], [-1073, 2n]]);
	}
	const zeros = make(0);
	assert.ok(H.fold_zero(zeros, finite(tiny)));
	observe(zeros, 0);
	assert.equal(optionHistogram.split(H.sub_delta(previous, zeros)).tag, "None");
	const reset = make(0);
	assert.ok(H.fold_zero(reset, finite(tiny)));
	observe(reset, 1, 2n);
	assert.equal(optionHistogram.split(H.sub_delta(reset, previous)).tag, "None");

	const imported = (offset, count = 1n) => H.from_runs(0, 160, finite(0), 0n,
		types.Slice.make([BucketRun.make({offset, count})]), types.Slice.make([]),
		count, finite(0), optionFinite.make("None", {}), optionFinite.make("None", {}));
	assert.equal(quantile(some(optionHistogram, imported(-1075)), 0.5), tiny);
	assert.equal(optionHistogram.split(imported(2147483647)).tag, "None");
	// The last midpoint 1 - 2^-53 makes the exact power overflow.
	const high = some(optionHistogram, imported(1023, 1n << 52n));
	assert.equal(quantile(high, 1), Number.MAX_VALUE);
	assert.ok(quantile(high, 0.5) < Number.MAX_VALUE);
});
console.log("metrics_sketch wasm32 contracts passed");
