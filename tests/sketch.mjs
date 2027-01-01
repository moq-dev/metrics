import assert from "node:assert/strict";
import { load } from "../.tmp/crates/metrics_sketch/wasm32/index.mjs";
import { Script, bits, replay } from "./common/parity.mjs";

const api = await load();
api.arena(() => {
	const { metrics_core: { Finite, NonNegativeFinite }, metrics_sketch: { ExpHistogram: H, BucketRun, Scale, BucketLimit, Bounds, SketchError, bucket_index }, types } = api;
	const optionFinite = types.Option_metrics_core_number_Finite;
	const result = (type, value, expected) => {
		const { tag, fields } = types[`Result_${type}_metrics_sketch_mapping_SketchError`].split(value);
		assert.equal(tag, expected ? "Err" : "Ok");
		if (expected) assert.equal(SketchError.split(fields._0).tag, expected);
		else return fields._0;
	};
	const unit = (value, expected) => result("unit", value, expected);
	const histogramResult = (value, expected) => result("metrics_sketch_exp_ExpHistogram", value, expected);
	const scaleOf = (value, expected) => result("metrics_sketch_mapping_Scale", Scale.new(value), expected);
	const capacity = (value, expected) => result("metrics_sketch_mapping_BucketLimit", BucketLimit.new(value), expected);
	const some = (type, value) => {
		const result = type.split(value);
		assert.equal(result.tag, "Some");
		return result.fields._0;
	};
	const finite = value => some(optionFinite, Finite.new(value));
	const threshold = value => some(types.Option_metrics_core_number_NonNegativeFinite, NonNegativeFinite.new(value));
	const make = (scale, cap = 160) => H.new(scaleOf(scale), capacity(cap));
	const observe = (h, x, n = 1n) => unit(H.observe(h, finite(x), n));
	const estimate = (h, q, expected) => result("Option_metrics_core_number_Finite", H.quantile(h, finite(q)), expected);
	const quantile = (h, q) => Finite.get(some(optionFinite, estimate(h, q)));
	const index = (value, scale) => bucket_index(finite(value), scaleOf(scale));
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
	assert.equal(index(1, 8), -1);
	assert.equal(optionFinite.split(Finite.new(NaN)).tag, "None");

	const tiny = Number.MIN_VALUE;
	for (const [scale, i, below] of [[3, 1, 0x3ff172b83c7d517an], [8, 4, 0x3ff02c9a3e778060n], [20, 21, 0x3ff0000e8e629660n]]) {
		const view = new DataView(new ArrayBuffer(8));
		view.setBigUint64(0, below);
		assert.equal(index(view.getFloat64(0), scale), i - 1);
		view.setBigUint64(0, below + 1n);
		assert.equal(index(view.getFloat64(0), scale), i);
	}
	for (const sign of [-1, 1]) {
		for (const scale of [-4, 0, 1, 8, 20]) {
			for (const bits of [1, 2, 3, 4]) {
				const x = sign * bits * tiny;
				const offset = Math.ceil(Math.log2(Math.abs(x)) * 2 ** scale) - 1;
				assert.equal(index(x, scale), offset);
				const h = make(scale);
				observe(h, x);
				unit(H.fold_zero(h, threshold(0)));
				const empty = make(-4);
				unit(H.merge(h, empty));
				unit(H.merge(empty, h));
				for (const got of [h, empty]) {
					assert.equal(Scale.get(H.scale(got)), scale);
					assert.equal(H.zero_count(got), 0n);
					assert.deepEqual(runs(got, sign < 0), [[offset, 1n]]);
					assert.equal(quantile(got, 0.5), x);
				}
				assert.equal(H.count(histogramResult(H.sub_delta(empty, h))), 0n);
				const wider = make(scale);
				unit(H.fold_zero(wider, threshold(tiny)));
				unit(H.merge(wider, h));
				unit(H.fold_zero(h, threshold(tiny)));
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
	const delta = histogramResult(H.sub_delta(current, previous));
	assert.equal(H.count(delta), 6n);
	unit(H.downscale(current, scaleOf(0)));
	for (const negative of [true, false]) {
		assert.deepEqual(runs(current, negative), [[-1075, 1n], [-1074, 1n], [-1073, 2n]]);
		assert.deepEqual(runs(delta, negative), [[-1074, 1n], [-1073, 2n]]);
	}
	const zeros = make(0);
	unit(H.fold_zero(zeros, threshold(tiny)));
	observe(zeros, 0);
	histogramResult(H.sub_delta(previous, zeros), "Reset");
	const reset = make(0);
	unit(H.fold_zero(reset, threshold(tiny)));
	observe(reset, 1, 2n);
	histogramResult(H.sub_delta(reset, previous), "Reset");

	for (const scale of [-5, 21]) scaleOf(scale, "InvalidScale");
	for (const limit of [0, 161]) capacity(limit, "InvalidCapacity");
	assert.equal(types.Option_metrics_core_number_NonNegativeFinite.split(NonNegativeFinite.new(-1)).tag, "None");
	assert.equal(NonNegativeFinite.get(threshold(-0)), 0);
	const empty = make(0);
	assert.equal(optionFinite.split(estimate(empty, 0.5)).tag, "None");
	for (const rank of [-1, 2]) estimate(empty, rank, "InvalidQuantile");
	unit(H.downscale(empty, scaleOf(1)), "InvalidScale");
	unit(H.fold_zero(zeros, threshold(0)), "InvalidThreshold");
	const full = make(-4, 1);
	observe(full, 1);
	unit(H.observe(full, finite(2), 1n), "Full");
	assert.deepEqual(runs(full, false), [[-1, 1n]]);
	unit(H.observe(full, finite(Number.MAX_VALUE), 2n), "Overflow");
	assert.equal(H.count(full), 1n);

	const bounds = (lo, hi, expected) => result("metrics_sketch_exp_Bounds", Bounds.new(finite(lo), finite(hi)), expected);
	const imported = (offset, count = 1n, sum = 0, pair = null) => {
		const optional = types.Option_metrics_sketch_exp_Bounds;
		return H.from_runs(scaleOf(0), capacity(160), threshold(0), 0n,
			types.Slice_metrics_sketch_exp_BucketRun.make(count === 0n ? [] : [BucketRun.make({offset, count})]), types.Slice_metrics_sketch_exp_BucketRun.make([]),
			count, finite(sum), pair === null ? optional.make("None", {}) : optional.make("Some", {_0: pair}));
	};
	bounds(2, 1, "InvalidBounds");
	histogramResult(imported(-1, 0n, 1), "InvalidBounds");
	histogramResult(imported(-1, 0n, 0, bounds(0, 0)), "InvalidBounds");
	histogramResult(imported(-1, 1n, 1, bounds(0.5, 1)), "InvalidBounds");
	histogramResult(imported(-1, 1n, 1, bounds(1, 2)), "InvalidBounds");
	assert.equal(quantile(histogramResult(imported(-1, 1n, 1, bounds(1, 1))), 0.5), 1);
	const big = histogramResult(imported(-1, 2n, Number.MAX_VALUE));
	const small = histogramResult(imported(-1, 1n, -Number.MAX_VALUE));
	histogramResult(H.sub_delta(big, small), "Overflow");
	histogramResult(H.sub_delta(small, big), "Reset");
	// As many observations on both sides leave none, whatever their sums come to.
	const none = histogramResult(H.sub_delta(small, histogramResult(imported(-1, 1n, Number.MAX_VALUE))));
	assert.equal(H.count(none), 0n);
	assert.ok(Object.is(Finite.get(H.sum(none)), 0));
	assert.equal(quantile(histogramResult(imported(-1075)), 0.5), tiny);
	histogramResult(imported(2147483647), "InvalidRuns");
	// The last midpoint 1 - 2^-53 makes the exact power overflow.
	const high = histogramResult(imported(1023, 1n << 52n));
	assert.equal(quantile(high, 1), Number.MAX_VALUE);
	assert.ok(quantile(high, 0.5) < Number.MAX_VALUE);
});

const { metrics_core: core, metrics_sketch: own, types } = api;
const { ExpHistogram, Scale, BucketLimit } = own;
const option = (type, value) => {
	const { tag, fields } = types[`Option_${type}`].split(value);
	return tag === "Some" ? fields._0 : null;
};
const result = (type, value) => {
	const { tag, fields } = types[`Result_${type}_metrics_sketch_mapping_SketchError`].split(value);
	return tag === "Ok" ? { ok: fields._0 } : { error: own.SketchError.split(fields._0).tag };
};
const dump = (h) => {
	const number = (value) => bits(core.Finite.get(value));
	const bound = (value) => {
		const got = option("metrics_core_number_Finite", value);
		return got === null ? "none" : number(got);
	};
	const side = (name) => Array.from({ length: Number(ExpHistogram[`${name}_len`](h)) }, (_, at) => {
		const run = option("metrics_sketch_exp_BucketRun", ExpHistogram[`${name}_run`](h, BigInt(at)));
		const { offset, count } = own.BucketRun.split(run).fields;
		return `${offset}:${count}`;
	}).join(",");
	return [
		Scale.get(ExpHistogram.scale(h)), BucketLimit.get(ExpHistogram.max_buckets(h)),
		bits(core.NonNegativeFinite.get(ExpHistogram.zero_threshold(h))), ExpHistogram.zero_count(h), ExpHistogram.count(h),
		number(ExpHistogram.sum(h)), bound(ExpHistogram.min(h)), bound(ExpHistogram.max(h)),
		`[${side("positive")}]`, `[${side("negative")}]`,
	].join(" ");
};
replay(api, "metrics_sketch", {
	script: (input) => {
		const script = new Script(input);
		const scale = () => result("metrics_sketch_mapping_Scale", Scale.new((script.byte() % 25) - 4)).ok;
		const make = () => ExpHistogram.new(scale(), result("metrics_sketch_mapping_BucketLimit", BucketLimit.new(1 + (script.byte() % 160))).ok);
		const pair = [make(), make()];
		let answer = "";
		while (!script.done) {
			const code = script.byte() % 7;
			let got;
			if (code < 2) {
				const value = option("metrics_core_number_Finite", core.Finite.new(script.float()));
				const weight = BigInt(script.byte());
				if (value === null) { answer += "none "; continue; }
				got = result("unit", ExpHistogram.observe(pair[code], value, weight));
			} else if (code === 2) {
				got = result("unit", ExpHistogram.merge(pair[0], pair[1]));
			} else if (code === 3) {
				got = result("unit", ExpHistogram.downscale(pair[0], scale()));
			} else if (code === 4) {
				const threshold = option("metrics_core_number_NonNegativeFinite", core.NonNegativeFinite.new(script.float()));
				if (threshold === null) { answer += "none "; continue; }
				got = result("unit", ExpHistogram.fold_zero(pair[0], threshold));
			} else if (code === 5) {
				got = result("metrics_sketch_exp_ExpHistogram", ExpHistogram.sub_delta(pair[0], pair[1]));
				if ("ok" in got) pair[1] = got.ok;
			} else {
				const rank = option("metrics_core_number_Finite", core.Finite.new(script.byte() / 200));
				got = result("Option_metrics_core_number_Finite", ExpHistogram.quantile(pair[0], rank));
				if ("ok" in got) {
					const estimate = option("metrics_core_number_Finite", got.ok);
					answer += estimate === null ? "empty " : `${bits(core.Finite.get(estimate))} `;
				}
			}
			answer += `${got.error ?? "ok"} `;
		}
		return answer + pair.map((h) => `${dump(h)};`).join("");
	},
});
console.log("metrics_sketch wasm32 contracts passed");
