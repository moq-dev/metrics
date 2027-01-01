// What an application would write. `check.mjs` bundles it and runs the result.
import { createMetricsClient } from "@moq/metrics";

const client = await createMetricsClient({});
globalThis.bundledDestination = await client.destination("tenant", "requests");
