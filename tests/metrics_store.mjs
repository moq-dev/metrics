import assert from "node:assert/strict";
import { load } from "../.tmp/crates/metrics_store/wasm32/index.mjs";
const api = await load();
const own = api.metrics_store;
api.arena(() => {
  const input = api.copy(new Uint8Array());
  assert.equal(own.durability_case(input), true);
  assert.equal(own.historical_case(input), true);
  assert.equal(own.cold_case(input), true);
  assert.equal(own.cache_case(input), true);
});
console.log("metrics_store wasm32 contract passed");
