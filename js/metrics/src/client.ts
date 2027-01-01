import { loadGeneratedMetricsWasm } from "./wasm.js";
import type {
  CounterSample,
  DataQuality,
  GaugeSample,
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

export class MetricsLimitError extends Error {
  constructor(message: string) {
    super(message);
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

/** An async iterable with a listener API. Each iterator is an independent bounded subscription. */
export class QueryResult implements AsyncIterable<MetricFrame> {
  constructor(private readonly factory: QueryFactory) {}

  [Symbol.asyncIterator](): AsyncIterator<MetricFrame> {
    return this.factory();
  }

  subscribe(onFrame: (frame: MetricFrame) => void, onError?: (error: unknown) => void): QuerySubscription {
    const controller = new AbortController();
    const iterator = this.factory(controller.signal);
    let active = true;
    let finish!: (value: { readonly error?: unknown }) => void;
    const closed = new Promise<{ readonly error?: unknown }>((resolve) => { finish = resolve; });
    void (async () => {
      try {
        while (active) {
          const next = await iterator.next();
          if (!active) break;
          if (next.done) break;
          onFrame(next.value);
        }
        finish({});
      } catch (error) {
        if (active) onError?.(error);
        finish({ error });
      } finally {
        await iterator.return?.();
      }
    })();
    return {
      closed,
      unsubscribe() {
        if (!active) return;
        active = false;
        controller.abort(new MetricsConnectionError("query unsubscribed"));
        void iterator.return?.();
      },
    };
  }
}

export class MetricsClient {
  readonly limits: QueryLimits;
  private readonly wasm: Promise<WasmMetricsFacade>;

  constructor(readonly connection: MetricsConnection, options: MetricsClientOptions = {}) {
    this.limits = Object.freeze({ maxFrameBytes: frameLimit(options.limits?.maxFrameBytes, DEFAULT_LIMITS.maxFrameBytes) });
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
    const path = options.preset ? this.presetPath(options.scope ?? "", query) : wasm.queryTrack(query);
    const marker = "/.metrics/";
    const markerAt = path.indexOf(marker);
    if (markerAt <= 0) throw new MetricsConnectionError("canonical query track has an invalid scope");
    const canonicalScope = path.slice(0, markerAt);
    if (!options.preset && options.scope !== undefined && options.scope !== canonicalScope) {
      throw new MetricsConnectionError("query scope does not match its canonical track");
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
    const abort = () => ordered.close?.(new MetricsConnectionError("query aborted"));
    options.signal?.addEventListener("abort", abort, { once: true });
    cancel?.addEventListener("abort", abort, { once: true });
    let count = 0;
    let previousSequence: bigint | undefined;
    let awaitingKeyframe = false;
    try {
      while (true) {
        if (options.signal?.aborted) throw options.signal.reason ?? new MetricsConnectionError("query aborted");
        if (cancel?.aborted) throw cancel.reason ?? new MetricsConnectionError("query aborted");
        const frame = await ordered.readFrame();
        if (options.signal?.aborted || cancel?.aborted) throw new MetricsConnectionError("query aborted");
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
          resynced = awaitingKeyframe || (previousSequence !== undefined && decoded.sequence > previousSequence + 1n);
          // A keyframe starts a new history/live epoch after a server restart or a gap.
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
    } finally {
      options.signal?.removeEventListener("abort", abort);
      cancel?.removeEventListener("abort", abort);
      ordered.close?.();
      subscriber.close?.();
      broadcast.close?.();
      request?.close?.();
    }
  }

  private presetPath(scope: string, name: string): string {
    validateScope(scope);
    validateMetricName(name);
    return `${scope}/.metrics/view/${name}`;
  }

  async queryPlan(query: string): Promise<Uint8Array> {
    return (await this.wasm).queryPlan(query);
  }

  async authorizedTrack(query: string, grant: string): Promise<string> {
    return (await this.wasm).authorizedTrack(query, grant);
  }

  async encodeCounter(input: Omit<Parameters<WasmMetricsFacade["encodeCounter"]>[0], "scope" | "name"> & { destination: MetricDestination }): Promise<Uint8Array> {
    return (await this.wasm).encodeCounter({ ...input, scope: input.destination.scope, name: input.destination.name });
  }

  async encodeGauge(input: Omit<Parameters<WasmMetricsFacade["encodeGauge"]>[0], "scope" | "name"> & { destination: MetricDestination }): Promise<Uint8Array> {
    return (await this.wasm).encodeGauge({ ...input, scope: input.destination.scope, name: input.destination.name });
  }

  async encodeBatch(input: Omit<Parameters<WasmMetricsFacade["encodeBatch"]>[0], "scope" | "name"> & { destination: MetricDestination }): Promise<Uint8Array> {
    return (await this.wasm).encodeBatch({ ...input, scope: input.destination.scope, name: input.destination.name });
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

export class Emitter<D extends MetricDestination> {
  constructor(private readonly client: MetricsClient, readonly destination: D) {}

  counter(sample: Omit<CounterSample, "kind">): Promise<Uint8Array> {
    return this.client.encodeCounter({ ...sample, destination: this.destination });
  }

  gauge(sample: Omit<GaugeSample, "kind">): Promise<Uint8Array> {
    return this.client.encodeGauge({ ...sample, destination: this.destination });
  }

  async publish(transport: PublishTransport, sample: TelemetrySample | TelemetryBatch): Promise<void> {
    let payload: Uint8Array;
    if ("samples" in sample) {
      const first = sample.samples[0];
      if (first === undefined) throw new MetricsConnectionError("telemetry batch must contain a sample");
      if (sample.samples.some((item) => item.runId !== first.runId || item.batchId !== first.batchId)) {
        throw new MetricsConnectionError("telemetry batch samples must share runId and batchId");
      }
      payload = await this.client.encodeBatch({
        destination: this.destination,
        runId: first.runId,
        batchId: first.batchId,
        ...(sample.labels === undefined ? {} : { labels: sample.labels }),
        samples: sample.samples,
      });
    } else {
      payload = sample.kind === "counter" ? await this.counter(sample) : await this.gauge(sample);
    }
    await transport.publish(this.destination, payload);
  }
}

function validateScope(scope: string): void {
  if (scope.length === 0 || scope.length > 4096 || /[\u0000-\u001f\u007f]/.test(scope)) throw new RangeError("invalid metric scope");
  const parts = scope.split("/");
  if (parts.some((part) => part.length === 0 || part === "." || part === ".." || part === ".metrics")) throw new RangeError("invalid metric scope");
}

function validateMetricName(name: string): void {
  if (name.length === 0 || name.length > 256 || /[\u0000-\u001f\u007f]/.test(name)) throw new RangeError("invalid metric name");
}

/** Construct a destination once, before any publisher or transport is touched. */
export function destination(scope: string, name: string): MetricDestination {
  validateScope(scope);
  validateMetricName(name);
  return Object.freeze({ scope, name }) as MetricDestination;
}

export async function createMetricsClient(connection: MetricsConnection, options: MetricsClientOptions = {}): Promise<MetricsClient> {
  const client = new MetricsClient(connection, options);
  await client.ready();
  return client;
}
