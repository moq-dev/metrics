import assert from "node:assert/strict";

const loaders = [
	(await import("../.tmp/js/index.mjs")).load,
	(await import("../.tmp/wasm32/index.mjs")).load,
];

for (const load of loaders) {
	const api = await load();
	const optionFinite = "Option_metrics_sketch_exp_FiniteF64";
	const some = (type, value) => {
		const result = api.types[type].split(value);
		assert.equal(result.tag, "Some");
		return result.fields._0;
	};
	const finite = (value) => some(optionFinite, api.metrics_sketch.FiniteF64.new(value));
	const histogram = api.metrics_sketch.ExpHistogram.new(8, 160);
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
	const quantile = some(optionFinite, api.metrics_sketch.ExpHistogram.quantile(histogram, finite(0.5)));
	assert.ok(Number.isFinite(api.metrics_sketch.FiniteF64.get(quantile)));
	assert.equal(api.metrics_sketch.bucket_index(finite(1), 8), -1);
	const invalid = api.types[optionFinite].split(api.metrics_sketch.FiniteF64.new(Number.NaN));
	assert.equal(invalid.tag, "None");
}

console.log("metrics_sketch Rust/WASM contract passed");
