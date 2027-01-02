import type { Connection, Origin } from "@moq/net";
import type { MetricDestination, MetricsClient, MetricsConnection, TelemetryBatch, TelemetrySample } from "../src/index.js";

declare const session: Connection;
const metricsConnection: MetricsConnection = session;
void metricsConnection;
declare const origin: Origin.Reader;
const originConnection: MetricsConnection = origin;
void originConnection;

declare const client: MetricsClient;
declare const destination: MetricDestination;
const emitter = client.emitter(destination);
const ids = { runId: 1n, batchId: 2n };
const sample: TelemetrySample = { kind: "gauge", timestampMs: 3n, value: 4n };
const batch: TelemetryBatch = { ...ids, samples: [sample] };
void client.encodeBatch({ destination, ...batch });
void emitter.encode(batch);
void emitter.encode({ ...ids, ...sample });
void emitter.event({ ...ids, timestampMs: 3n, seq: 1n });
void emitter.histogram({ ...ids, timestampMs: 3n, value: await client.histogram([1]) });
void emitter.end({ ...ids, timestampMs: 3n });
// @ts-expect-error The batch must supply its identity.
void emitter.encode({ samples: [sample] });
// @ts-expect-error A nested sample has no identity of its own.
void client.encodeBatch({ destination, ...ids, samples: [{ ...sample, runId: 4n }] });
// @ts-expect-error A single-sample call still needs the batch IDs.
void emitter.gauge({ timestampMs: 3n, value: 4n });
