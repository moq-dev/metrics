import type { Track as MoqTrack } from "@moq/net";

/** A bit mask from metrics_core::DataQuality. Zero means exact data. */
export type DataQuality = number & { readonly __dataQuality: unique symbol };

export const DATA_QUALITY = {
  EXACT: 0 as DataQuality,
  OVERFLOW_FOLDED: 1 as DataQuality,
  OVERFLOW_EXCLUDED: 2 as DataQuality,
  CARDINALITY_SHED: 4 as DataQuality,
  LATE_OR_LAGGED: 8 as DataQuality,
  TYPE_MISMATCH_SKIPPED: 16 as DataQuality,
} as const;

export type ScopedDataQuality = ReadonlyMap<string, DataQuality>;

export interface FoldedKey {
  readonly row: number;
  readonly column: number;
}

interface DecodedFrameBase {
  readonly bytes: Uint8Array;
  readonly strings: readonly string[];
  readonly removedIds: Uint32Array;
  readonly rowMask: BigUint64Array;
  readonly foldedMask: BigUint64Array;
  readonly stringEnds: Uint32Array;
  readonly text: string;
  readonly layout: Readonly<{
    numbersAt: number;
    idsAt: number;
    removedAt: number;
    endsAt: number;
    masksAt: number;
    textAt: number;
    stringCount: number;
    textLength: number;
    rowMaskWords: number;
    keyMaskWords: number;
  }>;
  readonly isKeyframe: boolean;
  readonly quality: DataQuality;
  readonly qualityByScope: ScopedDataQuality;
  readonly sequence: bigint;
  readonly timestampMs: bigint;
  readonly rows: number;
  readonly named: number;
  readonly columns: number;
  readonly removed: number;
  readonly mismatched: number;
  readonly folded: number;
  readonly excluded: number;
  readonly foldedKeys: readonly FoldedKey[];
  /** True when this keyframe followed a dropped or delta-only prefix. */
  readonly resynced?: boolean;
}

export interface GroupDecodedFrame extends DecodedFrameBase {
  readonly kind: "groups";
  readonly numbers: Float64Array;
  readonly rowIds: Uint32Array;
}

export interface EventDecodedFrame extends DecodedFrameBase {
  readonly kind: "events";
  /** Event cursor, timestamp, emitter, run high/low halves, and sequence per row. */
  readonly numbers: BigUint64Array;
  /** First-string, label-count, and field-count triples per event row. */
  readonly eventIds: Uint32Array;
}

export type DecodedFrame = GroupDecodedFrame | EventDecodedFrame;

export interface TimedGroupHeader {
  readonly groupStartMs: bigint;
  readonly sequence: bigint;
  readonly quality: DataQuality;
  readonly isKeyframe: boolean;
  readonly kind: "groups" | "events";
}

export interface WasmMetricsFacade {
  decodeFrame(bytes: Uint8Array): DecodedFrame;
  timedGroupHeader(bytes: Uint8Array): TimedGroupHeader;
  queryTrack(query: string): string;
  queryPlan(query: string): Uint8Array;
  authorizedTrack(query: string, grant: string): string;
  wireRoundTrip(bytes: Uint8Array): Uint8Array;
  /** Throws for what isn't a scope of `metrics_core`. */
  validateScope(scope: string): void;
  /** Throws for what the wire can't carry as the name of a metric or the kind of an event. */
  validateMetricName(name: string): void;
  /** The track of a preset. Throws for a name that no preset can have, such as one with a `/`. */
  presetTrack(scope: string, name: string): string;
  encodeBatch(input: {
    runId: bigint;
    batchId: bigint;
    scope: string;
    name: string;
    labels?: readonly LabelPair[];
    samples: readonly TelemetrySample[];
  }): Uint8Array;
  histogram(values: readonly number[], scale: number, maxBuckets: number): ExponentialHistogram;
  histogramQuantile(values: readonly number[], scale: number, maxBuckets: number, quantile: number): number | undefined;
  delta(previous: number, current: number): number;
}

export interface TransportTimestamp {
  readonly value?: number;
  asMillis?(): number;
}

export interface TransportFrame {
  readonly payload: Uint8Array;
  readonly timestamp?: number | bigint | TransportTimestamp;
  readonly qualityByScope?: ScopedDataQuality;
}

export interface TrackOrdered {
  readFrame(): Promise<TransportFrame | undefined>;
  close?(abort?: Error): void;
}

export interface TrackSubscriber {
  ordered(): TrackOrdered;
  close?(abort?: Error): void;
}

export interface TrackConsumer {
  subscribe(options?: MoqTrack.Subscription): TrackSubscriber;
}

export interface BroadcastConsumer {
  track(name: string): TrackConsumer;
  close?(): void;
}

export interface MetricsOriginRequest {
  broadcast(): Promise<BroadcastConsumer>;
  close?(): void;
}

/** Structural read side of an @moq/net origin. */
export interface MetricsOriginReader {
  request(path: string): MetricsOriginRequest;
}

/** Structural getter used by @moq/net's reconnecting Connection.origin property. */
export interface MetricsOriginGetter {
  peek(): MetricsOriginReader | undefined;
}

/** Structural subset of @moq/net's Connection. */
export interface MetricsConnection {
  /** The @moq/net Session operation, or an equivalent test-double operation. */
  consumeBroadcast?(path: string): BroadcastConsumer | undefined;
  /** The @moq/net Origin.Reader operation, or an equivalent request adapter. */
  request?(path: string): MetricsOriginRequest;
  /** The current @moq/net origin getter, when this is a reconnecting Connection. */
  origin?: MetricsOriginReader | MetricsOriginGetter;
}

export interface QueryLimits {
  readonly maxFrameBytes: number;
  readonly maxFrames?: number;
}

export type QueryRange = MoqTrack.Range;

export interface QueryOptions {
  readonly signal?: AbortSignal;
  readonly maxFrameBytes?: number;
  readonly maxFrames?: number;
  readonly ranges?: QueryRange[];
  readonly subscription?: MoqTrack.Subscription;
  readonly scope?: string;
  readonly preset?: boolean;
}

export type MetricFrame = (GroupDecodedFrame | EventDecodedFrame) & {
  readonly scope: string;
  readonly transportTimestampMs?: number | bigint | undefined;
}

export interface QuerySubscription {
  unsubscribe(): void;
  readonly closed: Promise<{ readonly error?: unknown }>;
}

export interface PublishTransport {
  publish(destination: MetricDestination, payload: Uint8Array): void | Promise<void>;
}

export interface MetricDestination {
  readonly scope: string;
  readonly name: string;
  readonly __destination: unique symbol;
}

interface SampleBase {
  readonly runId: bigint;
  readonly batchId: bigint;
  readonly timestampMs: bigint;
  /** Labels of this sample alone, beside those of its batch. Both can't have the same key. */
  readonly labels?: readonly LabelPair[];
}

/**
 * A `bigint` is an integer counter and a `number` a float counter, which are two different series, so keep to one of them.
 * With `windowMs` the value is what was added in that window, and can't have a `startMs`. Without it, it is the total.
 */
export interface CounterSample extends SampleBase {
  readonly kind: "counter";
  readonly startMs?: bigint;
  readonly windowMs?: bigint;
  readonly value: bigint | number;
}

/** A `bigint` is an integer gauge and a `number` a float gauge, which are two different series. */
export interface GaugeSample extends SampleBase {
  readonly kind: "gauge";
  readonly value: bigint | number;
}

/** A histogram of one window with `windowMs`, or else of all since `startMs`. */
export interface HistogramSample extends SampleBase {
  readonly kind: "histogram";
  readonly startMs?: bigint;
  readonly windowMs?: bigint;
  /** What `MetricsClient.histogram` gives, or the same of another exponential histogram. */
  readonly value: ExponentialHistogram;
}

/** Ends each series that has these labels, of whatever kind. */
export interface EndOfSeriesSample extends SampleBase {
  readonly kind: "end";
}

/** A structured event, whose kind is the name of the destination. */
export interface EventSample extends SampleBase {
  readonly kind: "event";
  readonly seq: bigint;
  readonly fields?: readonly LabelPair[];
}

export type TelemetrySample = CounterSample | GaugeSample | HistogramSample | EndOfSeriesSample | EventSample;

/** One bucket that has values: its index at the scale of the histogram, and how many. */
export interface BucketRun {
  readonly offset: number;
  readonly count: bigint;
}

export interface ExponentialHistogram {
  readonly scale: number;
  readonly maxBuckets: number;
  readonly zeroThreshold: number;
  readonly zeroCount: bigint;
  readonly positive: readonly BucketRun[];
  readonly negative: readonly BucketRun[];
  readonly count: bigint;
  readonly sum: number;
  /** Either both of these are there or neither is. */
  readonly min?: number;
  readonly max?: number;
}

export interface MetricsClientOptions {
  readonly wasm?: WasmMetricsFacade | Promise<WasmMetricsFacade>;
  readonly limits?: Partial<QueryLimits>;
}

/** A label pair passed to the proven wire encoder. */
export interface LabelPair {
  readonly key: string;
  readonly value: string;
}

export interface TelemetryBatch {
  readonly labels?: readonly LabelPair[];
  readonly samples: readonly TelemetrySample[];
}
