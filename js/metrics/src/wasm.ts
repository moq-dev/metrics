import type {
  DataQuality,
  DecodedFrame,
  LabelPair,
  TelemetrySample,
  TimedGroupHeader,
  WasmMetricsFacade,
} from "./types.js";
import * as generatedModule from "../generated/index.mjs";

type Owned = object;
type Region = Owned & {
  fill<T>(run: (bytes: Uint8Array) => T): T;
};
type ResultHandle = Owned;
type TypeBinding = { split(value: Owned): any; make?(value: any, fields?: Record<string, bigint>): Owned };
type RawApi = {
  arena<T>(run: () => T): T;
  copy(bytes: Uint8Array): Region;
  copyBytes(value: Owned): Uint8Array;
  reserve(length: number): Region;
  metrics_sdk: {
    readonly BatchLabel: { make(fields: { key: Owned; value: Owned }): Owned };
    readonly BatchSample: { make(fields: { timestamp_ms: bigint; start_ms: Owned; value_bits: bigint; kind: number }): Owned };
    readonly DecodedFrame: { split(value: Owned): { fields: Record<string, unknown> } };
    readonly SdkError: { split(value: Owned): { tag: string } };
    readonly TimedGroup: { split(value: Owned): { fields: Record<string, unknown> } };
    decode_frame(bytes: Region): ResultHandle;
    timed_group_header(bytes: Region): ResultHandle;
    query_track(query: Region): ResultHandle;
    query_plan(query: Region): ResultHandle;
    authorized_track(query: Region, grant: Region): ResultHandle;
    wire_round_trip(bytes: Region): ResultHandle;
    encode_counter(runId: bigint, batchId: bigint, timestampMs: bigint, scope: Region, name: Region, startMs: Owned, value: bigint): ResultHandle;
    encode_gauge(runId: bigint, batchId: bigint, timestampMs: bigint, scope: Region, name: Region, value: number): ResultHandle;
    encode_batch(runId: bigint, batchId: bigint, scope: Region, name: Region, labels: Owned, samples: Owned): ResultHandle;
    histogram_quantile_bits(values: Region, scale: number, maxBuckets: number, quantileBits: bigint): ResultHandle;
    delta_bits(previousBits: bigint, currentBits: bigint): ResultHandle;
  };
  types: {
    readonly String: { make(value: string): Owned; split(value: Owned): string };
    readonly Vec_u8: { split(value: Owned): Uint8Array };
    readonly Vec_metrics_sdk_api_BatchLabel: TypeBinding & { make(values: Iterable<Owned>): Owned };
    readonly Vec_metrics_sdk_api_BatchSample: TypeBinding & { make(values: Iterable<Owned>): Owned };
    readonly Option_u64: { make(tag: "None" | "Some", fields: Record<string, bigint>): Owned; split(value: Owned): { tag: string; fields: Record<string, bigint> } };
    readonly [name: string]: TypeBinding;
  };
};

type GeneratedModule = { instantiate(wasm: ArrayBuffer | Uint8Array, json: string): Promise<RawApi> };

export class MetricsSdkError extends Error {
  readonly code: string;
  constructor(operation: string, code: string) {
    super(`${operation} failed: ${code}`);
    this.name = "MetricsSdkError";
    this.code = code;
  }
}

function resultName(name: string): string {
  return `Result_${name}_metrics_sdk_api_SdkError`;
}

function unwrap(api: RawApi, name: string, value: ResultHandle, operation: string): any {
  const binding = api.types[resultName(name)];
  if (binding === undefined) throw new MetricsSdkError(operation, "Unsupported");
  const split = binding.split(value);
  if (split.tag === "Err") {
    throw new MetricsSdkError(operation, api.metrics_sdk.SdkError.split(split.fields._0).tag);
  }
  return split.fields._0!;
}

function textRegion(api: RawApi, text: string): Region {
  return api.copy(new TextEncoder().encode(text));
}

function frameKind(value: unknown): "groups" | "events" {
  if (value === 0) return "groups";
  if (value === 1) return "events";
  throw new MetricsSdkError("decode_frame", "Invalid");
}

function bigint(value: unknown): bigint {
  return BigInt(value as bigint | number);
}

/** Adapter over the exact generated snek-js ABI. It owns every handle in an arena. */
export class GeneratedMetricsWasm implements WasmMetricsFacade {
  constructor(private readonly api: RawApi) {}

  decodeFrame(bytes: Uint8Array): DecodedFrame {
    return this.api.arena(() => {
      const frame = this.api.metrics_sdk.DecodedFrame.split(
        unwrap(this.api, "metrics_sdk_api_DecodedFrame", this.api.metrics_sdk.decode_frame(this.api.copy(bytes)), "decode_frame"),
      ).fields;
      const owned = this.api.copyBytes(frame.bytes as Owned);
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
      const rows = Number(frame.rows);
      const columns = Number(frame.columns);
      const named = Number(frame.named);
      const base = owned.byteOffset;
      const removedIds = new Uint32Array(owned.buffer, base + layout.removedAt, Number(frame.removed));
      const rowMask = new BigUint64Array(owned.buffer, base + layout.masksAt, layout.rowMaskWords);
      const foldedMask = new BigUint64Array(owned.buffer, base + layout.masksAt + layout.rowMaskWords * 8, layout.keyMaskWords);
      const stringEnds = new Uint32Array(owned.buffer, base + layout.endsAt, layout.stringCount);
      const text = new TextDecoder("utf-8", { fatal: true }).decode(owned.subarray(layout.textAt, layout.textAt + layout.textLength));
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
        isKeyframe: Boolean(frame.is_keyframe),
        quality: Number(frame.quality) as DataQuality,
        qualityByScope: new Map(),
        sequence: bigint(frame.sequence),
        timestampMs: bigint(frame.timestamp_ms),
        rows,
        named,
        columns,
        removed: Number(frame.removed),
        mismatched: Number(frame.mismatched),
        folded: Number(frame.folded),
        excluded: Number(frame.excluded),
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
    return this.api.arena(() => {
      const header = this.api.metrics_sdk.TimedGroup.split(
        unwrap(this.api, "metrics_sdk_api_TimedGroup", this.api.metrics_sdk.timed_group_header(this.api.copy(bytes)), "timed_group_header"),
      ).fields;
      return {
        groupStartMs: bigint(header.group_start_ms),
        sequence: bigint(header.sequence),
        quality: Number(header.quality) as DataQuality,
        isKeyframe: Boolean(header.is_keyframe),
        kind: frameKind(header.kind),
      };
    });
  }

  queryTrack(query: string): string {
    return this.api.arena(() => {
      const value = unwrap(this.api, "String", this.api.metrics_sdk.query_track(textRegion(this.api, query)), "query_track");
      return this.api.types.String.split(value);
    });
  }

  queryPlan(query: string): Uint8Array {
    return this.api.arena(() => this.api.copyBytes(unwrap(this.api, "Vec_u8", this.api.metrics_sdk.query_plan(textRegion(this.api, query)), "query_plan")));
  }

  authorizedTrack(query: string, grant: string): string {
    return this.api.arena(() => {
      const value = unwrap(this.api, "String", this.api.metrics_sdk.authorized_track(textRegion(this.api, query), textRegion(this.api, grant)), "authorized_track");
      return this.api.types.String.split(value);
    });
  }

  wireRoundTrip(bytes: Uint8Array): Uint8Array {
    return this.api.arena(() => this.api.copyBytes(unwrap(this.api, "Vec_u8", this.api.metrics_sdk.wire_round_trip(this.api.copy(bytes)), "wire_round_trip")));
  }

  encodeCounter(input: Parameters<WasmMetricsFacade["encodeCounter"]>[0]): Uint8Array {
    return this.api.arena(() => {
      const start = input.startMs === undefined
        ? this.api.types.Option_u64.make("None", {})
        : this.api.types.Option_u64.make("Some", { _0: input.startMs });
      const value = unwrap(this.api, "Vec_u8", this.api.metrics_sdk.encode_counter(
        input.runId, input.batchId, input.timestampMs, textRegion(this.api, input.scope), textRegion(this.api, input.name), start, input.value,
      ), "encode_counter");
      return this.api.copyBytes(value);
    });
  }

  encodeGauge(input: Parameters<WasmMetricsFacade["encodeGauge"]>[0]): Uint8Array {
    return this.api.arena(() => {
      const value = unwrap(this.api, "Vec_u8", this.api.metrics_sdk.encode_gauge(
        input.runId, input.batchId, input.timestampMs, textRegion(this.api, input.scope), textRegion(this.api, input.name), input.value,
      ), "encode_gauge");
      return this.api.copyBytes(value);
    });
  }

  encodeBatch(input: Parameters<WasmMetricsFacade["encodeBatch"]>[0]): Uint8Array {
    return this.api.arena(() => {
      const labels = this.api.types.Vec_metrics_sdk_api_BatchLabel.make((input.labels ?? []).map((label: LabelPair) =>
        this.api.metrics_sdk.BatchLabel.make({
          key: this.api.types.String.make(label.key),
          value: this.api.types.String.make(label.value),
        }),
      ));
      const samples = this.api.types.Vec_metrics_sdk_api_BatchSample.make(input.samples.map((sample: TelemetrySample) => {
        const isCounter = sample.kind === "counter";
        return this.api.metrics_sdk.BatchSample.make({
          timestamp_ms: sample.timestampMs,
          start_ms: this.api.types.Option_u64.make(isCounter && sample.startMs !== undefined ? "Some" : "None", isCounter && sample.startMs !== undefined ? { _0: sample.startMs } : {}),
          value_bits: isCounter ? sample.value : floatBits(sample.value),
          kind: isCounter ? 0 : 1,
        });
      }));
      const value = unwrap(this.api, "Vec_u8", this.api.metrics_sdk.encode_batch(
        input.runId, input.batchId, textRegion(this.api, input.scope), textRegion(this.api, input.name), labels, samples,
      ), "encode_batch");
      return this.api.copyBytes(value);
    });
  }

  histogramQuantile(values: readonly number[], scale: number, maxBuckets: number, quantile: number): number | undefined {
    return this.api.arena(() => {
      const bits = new BigUint64Array(values.length);
      const view = new DataView(bits.buffer);
      values.forEach((value, index) => view.setBigUint64(index * 8, BigInt.asUintN(64, floatBits(value)), true));
      const region = this.api.reserve(bits.byteLength);
      region.fill((target) => target.set(new Uint8Array(bits.buffer)));
      const option = this.api.types.Option_u64.split(unwrap(this.api, "Option_u64", this.api.metrics_sdk.histogram_quantile_bits(region, scale, maxBuckets, floatBits(quantile)), "histogram_quantile_bits"));
      return option.tag === "Some" ? bitsFloat(option.fields._0!) : undefined;
    });
  }

  delta(previous: number, current: number): number {
    return this.api.arena(() => bitsFloat(unwrap(this.api, "u64", this.api.metrics_sdk.delta_bits(floatBits(previous), floatBits(current)), "delta_bits") as unknown as bigint));
  }
}

function floatBits(value: number): bigint {
  if (!Number.isFinite(value)) throw new MetricsSdkError("numeric input", "Invalid");
  const bytes = new ArrayBuffer(8);
  new DataView(bytes).setFloat64(0, value, true);
  return new DataView(bytes).getBigUint64(0, true);
}

function bitsFloat(bits: bigint): number {
  const bytes = new ArrayBuffer(8);
  new DataView(bytes).setBigUint64(0, bits, true);
  return new DataView(bytes).getFloat64(0, true);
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

/** Loads the generated module emitted by `snek js --size`. */
export async function loadGeneratedMetricsWasm(): Promise<WasmMetricsFacade> {
  const module = generatedModule as unknown as GeneratedModule;
  const wasmUrl = new URL("../generated/index.wasm", import.meta.url);
  const jsonUrl = new URL("../generated/index.json", import.meta.url);
  if (wasmUrl.protocol === "file:") {
    // Keep the specifier out of browser bundler static resolution while preserving the
    // generated loader's literal URLs for asset handling.
    const fs = "node:fs/promises";
    const { readFile } = await import(/* webpackIgnore: true */ /* @vite-ignore */ fs);
    return new GeneratedMetricsWasm(await module.instantiate(await readFile(wasmUrl), await readFile(jsonUrl, "utf8")));
  }
  const [wasmResponse, jsonResponse] = await Promise.all([fetch(wasmUrl), fetch(jsonUrl)]);
  if (!wasmResponse.ok) throw new Error(`index.wasm: ${wasmResponse.status}`);
  if (!jsonResponse.ok) throw new Error(`index.json: ${jsonResponse.status}`);
  return new GeneratedMetricsWasm(await module.instantiate(await wasmResponse.arrayBuffer(), await jsonResponse.text()));
}
