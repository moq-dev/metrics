import { loadGeneratedMetricsWasm, MetricsSdkError } from "./wasm.js";
import type {
  CounterSample,
  DataQuality,
  EndOfSeriesSample,
  EventSample,
  ExponentialHistogram,
  GaugeSample,
  HistogramSample,
  MetricDestination,
  MetricFrame,
  MetricsClientOptions,
  MetricsConnection,
  PublishTransport,
  QueryLimits,
  QueryOptions,
  QueryRange,
  QuerySubscription,
  ScopedDataQuality,
  TelemetryBatch,
  TelemetrySample,
  TransportFrame,
  WasmMetricsFacade,
} from "./types.js";

const DEFAULT_LIMITS: QueryLimits = Object.freeze({ maxFrameBytes: 16 * 1024 * 1024 });
const MAX_FRAME_BYTES = 64 * 1024 * 1024;

type QueryFactory = (cancel?: AbortSignal) => AsyncIterator<MetricFrame>;

export class MetricsConnectionError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "MetricsConnectionError";
  }
}

export class MetricsLimitError extends MetricsSdkError {
  constructor(message: string) {
    super(message, "Limit");
    this.name = "MetricsLimitError";
  }
}

function frameLimit(value: number | undefined, fallback: number): number {
  const selected = value ?? fallback;
  if (!Number.isSafeInteger(selected) || selected <= 0 || selected > MAX_FRAME_BYTES) {
    throw new MetricsLimitError("maxFrameBytes is outside the bounded client limit");
  }
  return selected;
}

function optionalFrameLimit(value: number | undefined, fallback: number | undefined): number | undefined {
  if (value === undefined) return fallback;
  if (!Number.isSafeInteger(value) || value <= 0) throw new MetricsLimitError("maxFrames is outside the bounded client limit");
  return value;
}

function timestampMs(value: TransportFrame["timestamp"]): number | bigint | undefined {
  if (value === undefined) return undefined;
  if (typeof value === "number" || typeof value === "bigint") return value;
  if (typeof value.asMillis === "function") return value.asMillis();
  if (typeof value.value === "number") return value.value;
  return undefined;
}

function scopedQuality(scope: string, quality: DataQuality, supplied?: ScopedDataQuality): ScopedDataQuality {
  if (supplied !== undefined) return new Map(supplied);
  return new Map([[scope, quality]]);
}

function defaultRanges(ranges?: readonly QueryRange[]): QueryRange[] {
  return ranges === undefined ? [{ start: { live: { min: null, max: null } }, order: "ascending" }] : [...ranges];
}

type Failure = { readonly error: unknown };

// Record cleanup failures without masking the error that ended the query.
async function cleanup(close: () => unknown): Promise<Failure | undefined> {
  try {
    await close();
    return undefined;
  } catch (error) {
    return { error };
  }
}

// Cancellation can start cleanup while next() is pending. The finalizer awaits the same result.
function closeOnce(close: (reason?: Error) => unknown): (reason?: Error) => Promise<Failure | undefined> {
  let closing: Promise<Failure | undefined> | undefined;
  return (reason) => closing ??= cleanup(() => close(reason));
}

/** An async iterable with a listener API. Each iterator is an independent bounded subscription. */
export class QueryResult implements AsyncIterable<MetricFrame> {
  constructor(private readonly factory: QueryFactory) {}

  [Symbol.asyncIterator](): AsyncIterator<MetricFrame> {
    return this.factory();
  }

  subscribe(onFrame: (frame: MetricFrame) => void, onError?: (error: unknown) => void): QuerySubscription {
    const controller = new AbortController();
    const iterator = this.factory(controller.signal);
    const close = closeOnce(() => iterator.return?.());
    let active = true;
    const run = async () => {
      let failure: Failure | undefined;
      try {
        while (active) {
          const next = await iterator.next();
          if (!active || next.done) break;
          onFrame(next.value);
        }
      } catch (error) {
        failure = { error };
      }
      const cleanupFailure = await close();
      const result = failure ?? cleanupFailure;
      if (result && active) onError?.(result.error);
      return result ?? {};
    };
    return {
      closed: run().catch((error: unknown) => ({ error })),
      unsubscribe() {
        if (!active) return;
        active = false;
        controller.abort(new MetricsConnectionError("query unsubscribed"));
        void close();
      },
    };
  }
}

export class MetricsClient {
  readonly limits: QueryLimits;
  private readonly wasm: Promise<WasmMetricsFacade>;

  constructor(readonly connection: MetricsConnection, options: MetricsClientOptions = {}) {
    const maxFrames = optionalFrameLimit(options.limits?.maxFrames, DEFAULT_LIMITS.maxFrames);
    this.limits = Object.freeze({
      maxFrameBytes: frameLimit(options.limits?.maxFrameBytes, DEFAULT_LIMITS.maxFrameBytes),
      ...(maxFrames === undefined ? {} : { maxFrames }),
    });
    this.wasm = Promise.resolve(options.wasm ?? loadGeneratedMetricsWasm());
    // The promise is also awaited by createMetricsClient. This handler prevents a direct constructor
    // from producing an unhandled rejection before its first query observes the same failure.
    void this.wasm.catch(() => undefined);
  }

  async ready(): Promise<void> {
    await this.wasm;
  }

  /** Resolve a v3 canonical query path before opening a transport. */
  query(query: string, options: QueryOptions = {}): QueryResult {
    const maxFrameBytes = frameLimit(options.maxFrameBytes, this.limits.maxFrameBytes);
    const maxFrames = optionalFrameLimit(options.maxFrames, this.limits.maxFrames);
    return new QueryResult((cancel) => this.frames(query, options, maxFrameBytes, maxFrames, cancel));
  }

  preset(scope: string, name: string, options: Omit<QueryOptions, "scope" | "preset"> = {}): QueryResult {
    const queryOptions: QueryOptions = { ...options, scope, preset: true };
    return this.query(name, queryOptions);
  }

  private async *frames(query: string, options: QueryOptions, maxFrameBytes: number, maxFrames: number | undefined, cancel?: AbortSignal): AsyncGenerator<MetricFrame> {
    const wasm = await this.wasm;
    const path = options.preset ? wasm.presetTrack(options.scope ?? "", query) : wasm.queryTrack(query);
    const marker = "/.metrics/";
    // The last one, since a scope can have `\/.metrics/` in it, and neither a preset name nor an encoded query has a slash.
    const markerAt = path.lastIndexOf(marker);
    if (markerAt <= 0) throw new MetricsConnectionError("canonical query track has an invalid scope");
    const canonicalScope = path.slice(0, markerAt);
    if (!options.preset && options.scope !== undefined && options.scope !== canonicalScope) {
      throw new MetricsSdkError("query scope does not match its canonical track", "Invalid");
    }
    const scope = options.preset ? options.scope! : canonicalScope;
    const consume = this.connection.consumeBroadcast;
    const origin = this.connection.origin;
    const originReader = origin === undefined
      ? undefined
      : "peek" in origin
        ? origin.peek()
        : origin;
    const request = consume === undefined
      ? this.connection.request?.(canonicalScope) ?? originReader?.request(canonicalScope)
      : undefined;
    const broadcast = consume?.call(this.connection, canonicalScope)
      ?? (request === undefined ? undefined : await request.broadcast());
    if (broadcast === undefined) throw new MetricsConnectionError(`query track is unavailable: ${path}`);
    const trackName = path.slice(markerAt + 1);
    const track = broadcast.track(trackName);
    const subscription = options.subscription ?? { ranges: defaultRanges(options.ranges) };
    const subscriber = track.subscribe(subscription);
    const ordered = subscriber.ordered();
    const checkAbort = () => {
      if (options.signal?.aborted || cancel?.aborted) {
        throw options.signal?.reason ?? cancel?.reason ?? new MetricsConnectionError("query aborted");
      }
    };
    const closeOrdered = closeOnce((reason) => ordered.close?.(reason));
    const abort = () => {
      void closeOrdered(new MetricsConnectionError("query aborted"));
    };
    options.signal?.addEventListener("abort", abort, { once: true });
    cancel?.addEventListener("abort", abort, { once: true });
    let count = 0;
    let previousSequence: bigint | undefined;
    let awaitingKeyframe = false;
    let failure: Failure | undefined;
    try {
      while (true) {
        checkAbort();
        let frame;
        try {
          frame = await ordered.readFrame();
        } finally {
          checkAbort();
        }
        if (frame === undefined) break;
        if (!(frame.payload instanceof Uint8Array)) throw new MetricsConnectionError("transport returned a non-byte frame");
        if (frame.payload.byteLength > maxFrameBytes) throw new MetricsLimitError("frame exceeds maxFrameBytes");
        if (maxFrames !== undefined && ++count > maxFrames) throw new MetricsLimitError("query exceeds maxFrames");
        const decoded = wasm.decodeFrame(frame.payload);
        let resynced = false;
        if (!decoded.isKeyframe) {
          if (previousSequence !== undefined && !awaitingKeyframe && decoded.sequence === previousSequence + 1n) {
            previousSequence = decoded.sequence;
          } else {
            // A late subscriber or a transport gap can begin with deltas. Keep reading until
            // the next full keyframe, which is the authoritative resynchronization point.
            awaitingKeyframe = true;
            previousSequence = undefined;
            continue;
          }
        } else {
          // A restart at exactly the next sequence is indistinguishable without a wire epoch.
          resynced = awaitingKeyframe || (previousSequence !== undefined && decoded.sequence !== previousSequence + 1n);
          previousSequence = decoded.sequence;
          awaitingKeyframe = false;
        }
        const suppliedQuality = frame.qualityByScope ?? (decoded.qualityByScope.size === 0 ? undefined : decoded.qualityByScope);
        const transportTimestampMs = timestampMs(frame.timestamp);
        yield {
          ...decoded,
          ...(resynced ? { resynced: true } : {}),
          qualityByScope: scopedQuality(scope, decoded.quality, suppliedQuality),
          scope,
          ...(transportTimestampMs === undefined ? {} : { transportTimestampMs }),
        };
      }
    } catch (error) {
      failure = { error };
    } finally {
      options.signal?.removeEventListener("abort", abort);
      cancel?.removeEventListener("abort", abort);
      const failures = await Promise.all([
        closeOrdered(),
        ...[subscriber, broadcast, request].map((handle) => cleanup(() => handle?.close?.())),
      ]);
      const first = failure ?? failures.find((result) => result !== undefined);
      if (first) throw first.error;
    }
  }

  async queryPlan(query: string): Promise<Uint8Array> {
    return (await this.wasm).queryPlan(query);
  }

  async authorizedTrack(query: string, grant: string): Promise<string> {
    return (await this.wasm).authorizedTrack(query, grant);
  }

  /** Construct a destination once, before any publisher or transport is touched. */
  async destination(scope: string, name: string): Promise<MetricDestination> {
    const wasm = await this.wasm;
    wasm.validateScope(scope);
    wasm.validateMetricName(name);
    return Object.freeze({ scope, name }) as MetricDestination;
  }

  async encodeBatch(input: TelemetryBatch & { readonly destination: MetricDestination }): Promise<Uint8Array> {
    return (await this.wasm).encodeBatch({ ...input, scope: input.destination.scope, name: input.destination.name });
  }

  /** Sketches values into the histogram that a sample of kind `histogram` takes. */
  async histogram(values: readonly number[], options: { readonly scale?: number; readonly maxBuckets?: number } = {}): Promise<ExponentialHistogram> {
    return (await this.wasm).histogram(values, options.scale ?? 8, options.maxBuckets ?? 160);
  }

  async histogramQuantile(values: readonly number[], options: { readonly scale?: number; readonly maxBuckets?: number; readonly quantile?: number } = {}): Promise<number | undefined> {
    return (await this.wasm).histogramQuantile(values, options.scale ?? 8, options.maxBuckets ?? 160, options.quantile ?? 0.5);
  }

  async delta(previous: number, current: number): Promise<number> {
    return (await this.wasm).delta(previous, current);
  }

  emitter<D extends MetricDestination>(destination: D): Emitter<D> {
    return new Emitter(this, destination);
  }
}

type BatchIds = Pick<TelemetryBatch, "runId" | "batchId">;
type SampleInput<T extends TelemetrySample> = BatchIds & Omit<T, "kind">;
type EmitterInput = TelemetryBatch | (BatchIds & TelemetrySample);

export class Emitter<D extends MetricDestination> {
  constructor(private readonly client: MetricsClient, readonly destination: D) {}

  counter(sample: SampleInput<CounterSample>): Promise<Uint8Array> {
    return this.encode({ ...sample, kind: "counter" });
  }

  gauge(sample: SampleInput<GaugeSample>): Promise<Uint8Array> {
    return this.encode({ ...sample, kind: "gauge" });
  }

  histogram(sample: SampleInput<HistogramSample>): Promise<Uint8Array> {
    return this.encode({ ...sample, kind: "histogram" });
  }

  event(sample: SampleInput<EventSample>): Promise<Uint8Array> {
    return this.encode({ ...sample, kind: "event" });
  }

  end(sample: SampleInput<EndOfSeriesSample>): Promise<Uint8Array> {
    return this.encode({ ...sample, kind: "end" });
  }

  /** A single sample is shorthand for a one-sample batch with the same IDs. */
  async encode(input: EmitterInput): Promise<Uint8Array> {
    if ("samples" in input) return this.client.encodeBatch({ ...input, destination: this.destination });
    const { runId, batchId, ...sample } = input;
    return this.client.encodeBatch({ destination: this.destination, runId, batchId, samples: [sample] });
  }

  async publish(transport: PublishTransport, input: EmitterInput): Promise<void> {
    await transport.publish(this.destination, await this.encode(input));
  }
}

export async function createMetricsClient(connection: MetricsConnection, options: MetricsClientOptions = {}): Promise<MetricsClient> {
  const client = new MetricsClient(connection, options);
  await client.ready();
  return client;
}
