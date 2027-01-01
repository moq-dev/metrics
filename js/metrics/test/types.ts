import type { Connection, Origin } from "@moq/net";
import type { MetricsConnection } from "../src/types.js";

declare const session: Connection;
const metricsConnection: MetricsConnection = session;
void metricsConnection;
declare const origin: Origin.Reader;
const originConnection: MetricsConnection = origin;
void originConnection;
