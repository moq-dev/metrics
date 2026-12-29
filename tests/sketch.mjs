import assert from "node:assert/strict";

const loaders = [
	(await import("../.tmp/crates/metrics_sketch/js/index.mjs")).load,
	(await import("../.tmp/crates/metrics_sketch/wasm32/index.mjs")).load,
];

for (const load of loaders) {
	const api = await load();
	const optionFinite = "Option_metrics_sketch_exp_FiniteF64";
	const optionHistogram = "Option_metrics_sketch_exp_ExpHistogram";
	const some = (type, value) => {
		const result = api.types[type].split(value);
		assert.equal(result.tag, "Some");
		return result.fields._0;
	};
	const finite = (value) => some(optionFinite, api.metrics_sketch.FiniteF64.new(value));
	const histogram = some(optionHistogram, api.metrics_sketch.ExpHistogram.new(8, 160));
	for (const value of [-1, 0, 0.05, 0.1, 1, 2, 5]) {
		assert.equal(api.metrics_sketch.ExpHistogram.observe(histogram, finite(value), 1n), true);
	}
	assert.equal(api.metrics_sketch.ExpHistogram.count(histogram), 7n);
	assert.equal(
		api.metrics_sketch.ExpHistogram.positive_count(histogram) +
			api.metrics_sketch.ExpHistogram.negative_count(histogram) +
			api.metrics_sketch.ExpHistogram.zero_count(histogram),
		7n,
	);
	let last = -Infinity;
	for (let rank = 0; rank < 7; rank++) {
		const quantile = some(optionFinite, api.metrics_sketch.ExpHistogram.quantile(histogram, finite(rank / 6)));
		const value = api.metrics_sketch.FiniteF64.get(quantile);
		assert.ok(Number.isFinite(value) && value >= last);
		assert.equal(Math.sign(value), Math.sign(rank - 1));
		last = value;
	}
	assert.equal(api.metrics_sketch.bucket_index(finite(1), 8), -1);
	const previous = some(optionHistogram, api.metrics_sketch.ExpHistogram.new(8, 160));
	const current = some(optionHistogram, api.metrics_sketch.ExpHistogram.new(8, 160));
	assert.equal(api.metrics_sketch.ExpHistogram.observe(previous, finite(1), 2n), true);
	assert.equal(api.metrics_sketch.ExpHistogram.observe(current, finite(1), 2n), true);
	assert.equal(api.metrics_sketch.ExpHistogram.observe(current, finite(5), 3n), true);
	assert.equal(api.metrics_sketch.ExpHistogram.merge(histogram, previous), true);
	const delta = some(optionHistogram, api.metrics_sketch.ExpHistogram.sub_delta(current, previous));
	assert.equal(api.metrics_sketch.ExpHistogram.count(delta), 3n);
	const invalid = api.types[optionFinite].split(api.metrics_sketch.FiniteF64.new(Number.NaN));
	assert.equal(invalid.tag, "None");
}

console.log("metrics_sketch Rust/WASM contract passed");
