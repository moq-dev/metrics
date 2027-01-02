import type {
  DataQuality,
  DecodedFrame,
  ExponentialHistogram,
  LabelPair,
  TelemetrySample,
  TimedGroupHeader,
  WasmMetricsFacade,
} from "./types.js";
import { instantiate, load as loadGenerated, type Api, type Region } from "../generated/index.mjs";

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
const floatView = new DataView(new ArrayBuffer(8));

type Sdk = Api["metrics_sdk"];
/** A handle that a function of the generated API takes or gives. */
type Made<T extends { make: (...args: never[]) => unknown }> = ReturnType<T["make"]>;
type Labels = Made<Api["types"]["Vec_metrics_sdk_api_BatchLabel"]>;
type Failure = { readonly tag: "Err"; readonly fields: { readonly _0: Made<Sdk["SdkError"]> } };

export class MetricsSdkError extends Error {
  readonly code: string;
  constructor(operation: string, code: string, options?: ErrorOptions) {
    super(`${operation} failed: ${code}`, options);
    this.name = "MetricsSdkError";
    this.code = code;
  }
}

function unwrap<T>(api: Api, result: { readonly tag: "Ok"; readonly fields: { readonly _0: T } } | Failure, operation: string): T {
  if (result.tag === "Err") throw new MetricsSdkError(operation, api.metrics_sdk.SdkError.split(result.fields._0).tag);
  return result.fields._0;
}

function textRegion(api: Api, text: string): Region {
  return api.copy(encoder.encode(wellFormed(text)));
}

/** UTF-8 has no lone surrogate. An encoder would replace it, and so name something else than what was asked for. */
function wellFormed(text: string): string {
  if (typeof text !== "string") throw new MetricsSdkError("text input", "TypeMismatch");
  if (/\p{Surrogate}/u.test(text)) throw new MetricsSdkError("text input", "InvalidUtf8");
  return text;
}

function frameKind(value: number): "groups" | "events" {
  if (value === 0) return "groups";
  if (value === 1) return "events";
  throw new MetricsSdkError("decode_frame", "Invalid");
}

/** Adapter over the exact generated snek-js ABI. It owns every handle in an arena. */
export class GeneratedMetricsWasm implements WasmMetricsFacade {
  constructor(private readonly api: Api) {}

  /** snek checks ABI arguments before Rattle can return an SdkError. */
  private arena<T>(run: () => T): T {
    try {
      return this.api.arena(run);
    } catch (cause) {
      if (cause instanceof RangeError || cause instanceof TypeError) {
        throw new MetricsSdkError("WASM input", "Invalid", { cause });
      }
      throw cause;
    }
  }

  decodeFrame(bytes: Uint8Array): DecodedFrame {
    return this.arena(() => {
      const frame = this.api.metrics_sdk.DecodedFrame.split(
        unwrap(this.api, this.api.types.Result_metrics_sdk_api_DecodedFrame_metrics_sdk_api_SdkError.split(this.api.metrics_sdk.decode_frame(this.api.copy(bytes))), "decode_frame"),
      ).fields;
      const owned = this.api.copyBytes(frame.bytes);
      const layout = {
        numbersAt: Number(frame.numbers_at),
        idsAt: Number(frame.ids_at),
        removedAt: Number(frame.removed_at),
        endsAt: Number(frame.ends_at),
        masksAt: Number(frame.masks_at),
        textAt: Number(frame.text_at),
        stringCount: Number(frame.string_count),
        textLength: Number(frame.text_length),
        rowMaskWords: Number(frame.row_mask_words),
        keyMaskWords: Number(frame.key_mask_words),
      };
      const kind = frameKind(frame.kind);
      const rows = frame.rows;
      const columns = frame.columns;
      const named = frame.named;
      const base = owned.byteOffset;
      const removedIds = new Uint32Array(owned.buffer, base + layout.removedAt, frame.removed);
      const rowMask = new BigUint64Array(owned.buffer, base + layout.masksAt, layout.rowMaskWords);
      const foldedMask = new BigUint64Array(owned.buffer, base + layout.masksAt + layout.rowMaskWords * 8, layout.keyMaskWords);
      const stringEnds = new Uint32Array(owned.buffer, base + layout.endsAt, layout.stringCount);
      const text = decoder.decode(owned.subarray(layout.textAt, layout.textAt + layout.textLength));
      const strings = stringsFromEnds(text, stringEnds);
      const foldedKeys: { row: number; column: number }[] = [];
      for (let row = 0; row < named; row++) {
        for (let column = 0; column < columns; column++) {
          const index = row * columns + column;
          if (((foldedMask[index >>> 6] ?? 0n) & (1n << BigInt(index & 63))) !== 0n) foldedKeys.push({ row, column });
        }
      }
      const common = {
        bytes: owned,
        removedIds, rowMask, foldedMask, stringEnds, strings, text, layout, foldedKeys,
        kind,
        isKeyframe: frame.is_keyframe,
        quality: (frame.quality as number) as DataQuality,
        qualityByScope: new Map(),
        sequence: frame.sequence,
        timestampMs: frame.timestamp_ms,
        rows,
        named,
        columns,
        removed: frame.removed,
        mismatched: frame.mismatched,
        folded: frame.folded,
        excluded: frame.excluded,
      };
      if (kind === "groups") {
        return {
          ...common,
          kind: "groups" as const,
          numbers: new Float64Array(owned.buffer, base + layout.numbersAt, rows),
          rowIds: new Uint32Array(owned.buffer, base + layout.idsAt, rows),
        };
      }
      return {
        ...common,
        kind: "events" as const,
        numbers: new BigUint64Array(owned.buffer, base + layout.numbersAt, rows * 6),
        eventIds: new Uint32Array(owned.buffer, base + layout.idsAt, rows * 3),
      };
    });
  }

  timedGroupHeader(bytes: Uint8Array): TimedGroupHeader {
    return this.arena(() => {
      const header = this.api.metrics_sdk.TimedGroup.split(
        unwrap(this.api, this.api.types.Result_metrics_sdk_api_TimedGroup_metrics_sdk_api_SdkError.split(this.api.metrics_sdk.timed_group_header(this.api.copy(bytes))), "timed_group_header"),
      ).fields;
      return {
        groupStartMs: header.group_start_ms,
        sequence: header.sequence,
        quality: (header.quality as number) as DataQuality,
        isKeyframe: header.is_keyframe,
        kind: frameKind(header.kind),
      };
    });
  }

  // Remove when client.ts consumes the two MoQ fields directly (sdk-moq-client-alignment).
  private combinedPath(result: ReturnType<Sdk["query_track"]>, operation: string): string {
    const { types, metrics_query } = this.api;
    const pair = unwrap(this.api, types.Result_metrics_query_canonical_QueryTrack_metrics_sdk_api_SdkError.split(result), operation);
    const { broadcast, track } = metrics_query.QueryTrack.split(pair).fields;
    const scope = types.String.split(broadcast).slice(".metrics/".length);
    return scope + "/.metrics/" + types.String.split(track);
  }

  queryTrack(query: string): string {
    return this.arena(() => this.combinedPath(this.api.metrics_sdk.query_track(textRegion(this.api, query)), "query_track"));
  }

  queryPlan(query: string): Uint8Array {
    return this.arena(() => this.api.copyBytes(unwrap(this.api, this.api.types.Result_Vec_u8_metrics_sdk_api_SdkError.split(this.api.metrics_sdk.query_plan(textRegion(this.api, query))), "query_plan")));
  }

  authorizedTrack(query: string, grant: string): string {
    return this.arena(() => this.combinedPath(this.api.metrics_sdk.authorized_track(textRegion(this.api, query), textRegion(this.api, grant)), "authorized_track"));
  }

  wireRoundTrip(bytes: Uint8Array): Uint8Array {
    return this.arena(() => this.api.copyBytes(unwrap(this.api, this.api.types.Result_Vec_u8_metrics_sdk_api_SdkError.split(this.api.metrics_sdk.wire_round_trip(this.api.copy(bytes))), "wire_round_trip")));
  }

  validateScope(scope: string): void {
    this.arena(() => {
      const { Result_unit_metrics_sdk_api_SdkError: result } = this.api.types;
      unwrap(this.api, result.split(this.api.metrics_sdk.validate_scope(textRegion(this.api, scope))), "validate_scope");
    });
  }

  validateMetricName(name: string): void {
    this.arena(() => {
      const { Result_unit_metrics_sdk_api_SdkError: result } = this.api.types;
      unwrap(this.api, result.split(this.api.metrics_sdk.validate_metric_name(textRegion(this.api, name))), "validate_metric_name");
    });
  }

  presetTrack(scope: string, name: string): string {
    return this.arena(() => this.combinedPath(this.api.metrics_sdk.preset_track(textRegion(this.api, scope), textRegion(this.api, name)), "preset_track"));
  }

  encodeBatch(input: Parameters<WasmMetricsFacade["encodeBatch"]>[0]): Uint8Array {
    return this.arena(() => {
      const { metrics_sdk: sdk, types } = this.api;
      const samples: Made<Sdk["BatchSample"]>[] = [];
      const events: Made<Sdk["BatchEvent"]>[] = [];
      if (input.samples.length === 0) throw new MetricsSdkError("encode_batch", "Invalid");
      for (const sample of input.samples) {
        if ("runId" in sample || "batchId" in sample) throw new MetricsSdkError("sample with batch IDs", "Invalid");
        const labels = this.labels(sample.labels);
        if (sample.kind === "event") {
          events.push(sdk.BatchEvent.make({ seq: sample.seq, timestamp_ms: sample.timestampMs, labels, fields: this.labels(sample.fields) }));
        } else {
          const start = "startMs" in sample ? sample.startMs : undefined;
          samples.push(sdk.BatchSample.make({ timestamp_ms: sample.timestampMs, start_ms: this.option(start), labels, ...this.valueOf(sample) }));
        }
      }
      const bytes = sdk.encode_batch(
        input.runId, input.batchId, textRegion(this.api, input.scope), textRegion(this.api, input.name), this.labels(input.labels),
        types.Vec_metrics_sdk_api_BatchSample.make(samples), types.Vec_metrics_sdk_api_BatchEvent.make(events),
      );
      return this.api.copyBytes(unwrap(this.api, types.Result_Vec_u8_metrics_sdk_api_SdkError.split(bytes), "encode_batch"));
    });
  }

  histogram(values: readonly number[], scale: number, maxBuckets: number): ExponentialHistogram {
    return this.arena(() => {
      const { metrics_sdk: sdk, metrics_sketch: sketch, types } = this.api;
      const result = types.Result_metrics_sdk_api_BatchHistogram_metrics_sdk_api_SdkError.split(sdk.sketch_histogram(this.floats(values), scale, maxBuckets));
      const made = sdk.BatchHistogram.split(unwrap(this.api, result, "sketch_histogram")).fields;
      const runs = (value: typeof made.positive) => types.Vec_metrics_sketch_exp_BucketRun.split(value).map((run) => {
        const { offset, count } = sketch.BucketRun.split(run).fields;
        return { offset, count };
      });
      const min = types.Option_u64.split(made.min_bits);
      const max = types.Option_u64.split(made.max_bits);
      return {
        scale: made.scale,
        maxBuckets: made.max_buckets,
        zeroThreshold: bitsFloat(made.zero_threshold_bits),
        zeroCount: made.zero_count,
        positive: runs(made.positive),
        negative: runs(made.negative),
        count: made.count,
        sum: bitsFloat(made.sum_bits),
        ...(min.tag === "Some" ? { min: bitsFloat(min.fields._0) } : {}),
        ...(max.tag === "Some" ? { max: bitsFloat(max.fields._0) } : {}),
      };
    });
  }

  histogramQuantile(values: readonly number[], scale: number, maxBuckets: number, quantile: number): number | undefined {
    return this.arena(() => {
      const { metrics_sdk: sdk, types } = this.api;
      const result = types.Result_Option_u64_metrics_sdk_api_SdkError.split(
        sdk.histogram_quantile_bits(this.floats(values), scale, maxBuckets, floatBits(quantile)),
      );
      const option = types.Option_u64.split(unwrap(this.api, result, "histogram_quantile_bits"));
      return option.tag === "Some" ? bitsFloat(option.fields._0) : undefined;
    });
  }

  delta(previous: number, current: number): number {
    return this.arena(() => bitsFloat(unwrap(this.api, this.api.types.Result_u64_metrics_sdk_api_SdkError.split(this.api.metrics_sdk.delta_bits(floatBits(previous), floatBits(current))), "delta_bits")));
  }

  private option(value: bigint | undefined): Made<Api["types"]["Option_u64"]> {
    const { Option_u64: option } = this.api.types;
    return value === undefined ? option.make("None", {}) : option.make("Some", { _0: value });
  }

  private labels(pairs: readonly LabelPair[] = []): Labels {
    const { metrics_sdk: sdk, types } = this.api;
    return types.Vec_metrics_sdk_api_BatchLabel.make(pairs.map(({ key, value }) =>
      sdk.BatchLabel.make({ key: this.text(key), value: this.text(value) })));
  }

  private text(value: string): Made<Api["types"]["String"]> {
    return this.api.types.String.make(wellFormed(value));
  }

  /** Lends floats as their bits. */
  private floats(values: readonly number[]): Region {
    const region = this.api.reserve(values.length * 8);
    region.fill((target) => {
      const view = new DataView(target.buffer, target.byteOffset, target.byteLength);
      for (let i = 0; i < values.length; i++) view.setFloat64(i * 8, numeric(values[i]), true);
    });
    return region;
  }

  private runs(runs: ExponentialHistogram["positive"]): Made<Api["types"]["Vec_metrics_sketch_exp_BucketRun"]> {
    const { metrics_sketch: sketch, types } = this.api;
    return types.Vec_metrics_sketch_exp_BucketRun.make(runs.map(({ offset, count }) => sketch.BucketRun.make({ offset, count })));
  }

  /** The series kind and value of a sample. What they can't be together is for Rattle to say. */
  private valueOf(sample: Exclude<TelemetrySample, { kind: "event" }>): { kind: Made<Api["metrics_wire"]["SeriesKind"]>; value: Made<Sdk["BatchValue"]> } {
    const { metrics_sdk: { BatchValue: value, BatchHistogram: histogram }, metrics_wire: { SeriesKind: kind } } = this.api;
    switch (sample.kind) {
      case "counter":
        if (typeof sample.value === "bigint") {
          return {
            kind: sample.windowMs === undefined ? kind.make("CumulativeCounterInt", {}) : kind.make("DeltaCounterInt", { window_ms: sample.windowMs }),
            value: value.make("CounterInt", { _0: sample.value }),
          };
        }
        return {
          kind: sample.windowMs === undefined ? kind.make("CumulativeCounterFloat", {}) : kind.make("DeltaCounterFloat", { window_ms: sample.windowMs }),
          value: value.make("CounterFloat", { _0: floatBits(sample.value) }),
        };
      case "gauge":
        return typeof sample.value === "bigint"
          ? { kind: kind.make("GaugeInt", {}), value: value.make("GaugeInt", { _0: sample.value }) }
          : { kind: kind.make("GaugeFloat", {}), value: value.make("GaugeFloat", { _0: floatBits(sample.value) }) };
      case "histogram": {
        const of = sample.value;
        return {
          kind: sample.windowMs === undefined ? kind.make("CumulativeHistogram", {}) : kind.make("DeltaHistogram", { window_ms: sample.windowMs }),
          value: value.make("Histogram", {
            _0: histogram.make({
              scale: of.scale,
              max_buckets: of.maxBuckets,
              zero_threshold_bits: floatBits(of.zeroThreshold),
              zero_count: of.zeroCount,
              positive: this.runs(of.positive),
              negative: this.runs(of.negative),
              count: of.count,
              sum_bits: floatBits(of.sum),
              min_bits: this.option(of.min === undefined ? undefined : floatBits(of.min)),
              max_bits: this.option(of.max === undefined ? undefined : floatBits(of.max)),
            }),
          }),
        };
      }
      case "end":
        return { kind: kind.make("UntypedEndOfSeries", {}), value: value.make("EndOfSeries", {}) };
      default:
        // A caller without types could ask for a kind that there is none of.
        throw new MetricsSdkError("encode_batch", "Unsupported");
    }
  }
}

// DataView would coerce a non-number. Rattle checks the actual IEEE-754 value.
function numeric(value: unknown): number {
  if (typeof value !== "number") throw new MetricsSdkError("numeric input", "TypeMismatch");
  return value;
}

function floatBits(value: number): bigint {
  floatView.setFloat64(0, numeric(value), true);
  return floatView.getBigUint64(0, true);
}

function bitsFloat(bits: bigint): number {
  floatView.setBigUint64(0, bits, true);
  return floatView.getFloat64(0, true);
}

function stringsFromEnds(text: string, ends: Uint32Array): readonly string[] {
  const strings: string[] = [];
  let byteAt = 0;
  let utf16At = 0;
  let start = 0;
  let next = 0;
  // Empty dictionary entries have the same byte end as the preceding entry. Consume
  // entries at the start before iterating characters, since there is no character whose
  // boundary can trigger the in-loop check below.
  while (next < ends.length && ends[next] === 0) {
    strings.push("");
    next += 1;
  }
  for (const character of text) {
    const codePoint = character.codePointAt(0)!;
    byteAt += codePoint <= 0x7f ? 1 : codePoint <= 0x7ff ? 2 : codePoint <= 0xffff ? 3 : 4;
    utf16At += character.length;
    while (next < ends.length && ends[next] === byteAt) {
      strings.push(text.slice(start, utf16At));
      start = utf16At;
      next += 1;
    }
  }
  if (next !== ends.length) throw new MetricsSdkError("decode_frame", "Invalid");
  return strings;
}

/** Load the packaged module, a fetchable WASM URL, or the bytes of a matching build. */
export async function loadGeneratedMetricsWasm(source?: string | URL | BufferSource): Promise<WasmMetricsFacade> {
  if (source === undefined) return new GeneratedMetricsWasm(await loadGenerated());
  if (typeof source === "string" || source instanceof URL) {
    const response = await fetch(source);
    if (!response.ok) throw new Error(`metrics WASM: ${response.status}`);
    source = await response.arrayBuffer();
  }
  return new GeneratedMetricsWasm(await instantiate(source));
}
