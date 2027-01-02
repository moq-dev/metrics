
export type U53 = number & { readonly __u53: unique symbol };
export type U64 = bigint & { readonly __u64: unique symbol };
export type I64 = bigint & { readonly __i64: unique symbol };
export type U128 = bigint & { readonly __u128: unique symbol };
export type I128 = bigint & { readonly __i128: unique symbol };
export interface Owned { [Symbol.dispose](): void }
/** Offsets and lengths count bytes. In snek js, lent usize and isize slices use four little-endian bytes per element. */
export interface Region {
  readonly at: U53;
  readonly length: U53;
  write(bytes: Uint8Array, offset?: number): void;
  readBytes(): Uint8Array;
  fill<T>(run: (bytes: Uint8Array) => T): T;
}
export type NumericArray = Int8Array | Uint8Array | Int16Array | Uint16Array | Int32Array | Uint32Array | BigInt64Array | BigUint64Array | Float32Array | Float64Array;
export type Field = Owned | null | boolean | number | bigint | NumericArray;
export interface Option_u64 extends Owned { readonly __brand: unique symbol }
export interface Result_Option_u64_metrics_sdk_api_SdkError extends Owned { readonly __brand: unique symbol }
export interface Result_Vec_u8_metrics_sdk_api_SdkError extends Owned { readonly __brand: unique symbol }
export interface Result_metrics_query_canonical_QueryTrack_metrics_sdk_api_SdkError extends Owned { readonly __brand: unique symbol }
export interface Result_metrics_sdk_api_BatchHistogram_metrics_sdk_api_SdkError extends Owned { readonly __brand: unique symbol }
export interface Result_metrics_sdk_api_DecodedFrame_metrics_sdk_api_SdkError extends Owned { readonly __brand: unique symbol }
export interface Result_metrics_sdk_api_TimedGroup_metrics_sdk_api_SdkError extends Owned { readonly __brand: unique symbol }
export interface Result_u64_metrics_sdk_api_SdkError extends Owned { readonly __brand: unique symbol }
export interface Result_unit_metrics_sdk_api_SdkError extends Owned { readonly __brand: unique symbol }
export interface String extends Owned { readonly __brand: unique symbol }
export interface Vec_metrics_sdk_api_BatchEvent extends Owned { readonly __brand: unique symbol }
export interface Vec_metrics_sdk_api_BatchLabel extends Owned { readonly __brand: unique symbol }
export interface Vec_metrics_sdk_api_BatchSample extends Owned { readonly __brand: unique symbol }
export interface Vec_metrics_sketch_exp_BucketRun extends Owned { readonly __brand: unique symbol }
export interface Vec_u8 extends Owned { readonly __brand: unique symbol }
export interface metrics_query_canonical_QueryTrack extends Owned { readonly __brand: unique symbol }
export interface metrics_sdk_api_BatchEvent extends Owned { readonly __brand: unique symbol }
export interface metrics_sdk_api_BatchHistogram extends Owned { readonly __brand: unique symbol }
export interface metrics_sdk_api_BatchLabel extends Owned { readonly __brand: unique symbol }
export interface metrics_sdk_api_BatchSample extends Owned { readonly __brand: unique symbol }
export interface metrics_sdk_api_BatchValue extends Owned { readonly __brand: unique symbol }
export interface metrics_sdk_api_DecodedFrame extends Owned { readonly __brand: unique symbol }
export interface metrics_sdk_api_SdkError extends Owned { readonly __brand: unique symbol }
export interface metrics_sdk_api_TimedGroup extends Owned { readonly __brand: unique symbol }
export interface metrics_sketch_exp_BucketRun extends Owned { readonly __brand: unique symbol }
export interface metrics_wire_model_SeriesKind extends Owned { readonly __brand: unique symbol }

export interface Api {
  region(offset: number, length: number): Region;
  reserve(length: number): Region;
  copy(bytes: Uint8Array): Region;
  end(): void;
  split(value: Owned): { readonly tag: string; readonly fields: Field[] };
  duplicate<T extends Owned>(value: T): T;
  copyOut(value: Owned): Field[] | NumericArray;
  copyBytes(value: Owned): Uint8Array;
  copyInto(value: Owned, bytes: Uint8Array): void;
  readonly metrics_query: {
    readonly QueryTrack: {
      "make"(fields: { readonly "broadcast": String; readonly "track": String; }): metrics_query_canonical_QueryTrack;
      "split"(value: metrics_query_canonical_QueryTrack): { readonly tag: ""; readonly fields: { readonly "broadcast": String; readonly "track": String; } };
    };
  };
  readonly metrics_sdk: {
    readonly BatchEvent: {
      "make"(fields: { readonly "seq": bigint; readonly "timestamp_ms": bigint; readonly "labels": Vec_metrics_sdk_api_BatchLabel; readonly "fields": Vec_metrics_sdk_api_BatchLabel; }): metrics_sdk_api_BatchEvent;
      "split"(value: metrics_sdk_api_BatchEvent): { readonly tag: ""; readonly fields: { readonly "seq": U64; readonly "timestamp_ms": U64; readonly "labels": Vec_metrics_sdk_api_BatchLabel; readonly "fields": Vec_metrics_sdk_api_BatchLabel; } };
    };
    readonly BatchHistogram: {
      "make"(fields: { readonly "scale": number; readonly "max_buckets": number; readonly "zero_threshold_bits": bigint; readonly "zero_count": bigint; readonly "positive": Vec_metrics_sketch_exp_BucketRun; readonly "negative": Vec_metrics_sketch_exp_BucketRun; readonly "count": bigint; readonly "sum_bits": bigint; readonly "min_bits": Option_u64; readonly "max_bits": Option_u64; }): metrics_sdk_api_BatchHistogram;
      "split"(value: metrics_sdk_api_BatchHistogram): { readonly tag: ""; readonly fields: { readonly "scale": number; readonly "max_buckets": U53; readonly "zero_threshold_bits": U64; readonly "zero_count": U64; readonly "positive": Vec_metrics_sketch_exp_BucketRun; readonly "negative": Vec_metrics_sketch_exp_BucketRun; readonly "count": U64; readonly "sum_bits": U64; readonly "min_bits": Option_u64; readonly "max_bits": Option_u64; } };
    };
    readonly BatchLabel: {
      "make"(fields: { readonly "key": String; readonly "value": String; }): metrics_sdk_api_BatchLabel;
      "split"(value: metrics_sdk_api_BatchLabel): { readonly tag: ""; readonly fields: { readonly "key": String; readonly "value": String; } };
    };
    readonly BatchSample: {
      "make"(fields: { readonly "timestamp_ms": bigint; readonly "start_ms": Option_u64; readonly "labels": Vec_metrics_sdk_api_BatchLabel; readonly "kind": metrics_wire_model_SeriesKind; readonly "value": metrics_sdk_api_BatchValue; }): metrics_sdk_api_BatchSample;
      "split"(value: metrics_sdk_api_BatchSample): { readonly tag: ""; readonly fields: { readonly "timestamp_ms": U64; readonly "start_ms": Option_u64; readonly "labels": Vec_metrics_sdk_api_BatchLabel; readonly "kind": metrics_wire_model_SeriesKind; readonly "value": metrics_sdk_api_BatchValue; } };
    };
    readonly BatchValue: {
      "make"(tag: "CounterInt", fields: { readonly "_0": bigint; }): metrics_sdk_api_BatchValue;
      "make"(tag: "CounterFloat", fields: { readonly "_0": bigint; }): metrics_sdk_api_BatchValue;
      "make"(tag: "GaugeInt", fields: { readonly "_0": bigint; }): metrics_sdk_api_BatchValue;
      "make"(tag: "GaugeFloat", fields: { readonly "_0": bigint; }): metrics_sdk_api_BatchValue;
      "make"(tag: "Histogram", fields: { readonly "_0": metrics_sdk_api_BatchHistogram; }): metrics_sdk_api_BatchValue;
      "make"(tag: "EndOfSeries", fields: { }): metrics_sdk_api_BatchValue;
      "split"(value: metrics_sdk_api_BatchValue): { readonly tag: "CounterInt"; readonly fields: { readonly "_0": U64; } } | { readonly tag: "CounterFloat"; readonly fields: { readonly "_0": U64; } } | { readonly tag: "GaugeInt"; readonly fields: { readonly "_0": I64; } } | { readonly tag: "GaugeFloat"; readonly fields: { readonly "_0": U64; } } | { readonly tag: "Histogram"; readonly fields: { readonly "_0": metrics_sdk_api_BatchHistogram; } } | { readonly tag: "EndOfSeries"; readonly fields: { } };
    };
    readonly DecodedFrame: {
      "make"(fields: { readonly "bytes": Vec_u8; readonly "kind": number; readonly "is_keyframe": boolean; readonly "quality": number; readonly "sequence": bigint; readonly "timestamp_ms": bigint; readonly "rows": number; readonly "named": number; readonly "columns": number; readonly "removed": number; readonly "mismatched": number; readonly "folded": number; readonly "excluded": number; readonly "numbers_at": bigint; readonly "ids_at": bigint; readonly "removed_at": bigint; readonly "ends_at": bigint; readonly "masks_at": bigint; readonly "text_at": bigint; readonly "string_count": bigint; readonly "text_length": bigint; readonly "row_mask_words": bigint; readonly "key_mask_words": bigint; }): metrics_sdk_api_DecodedFrame;
      "split"(value: metrics_sdk_api_DecodedFrame): { readonly tag: ""; readonly fields: { readonly "bytes": Vec_u8; readonly "kind": U53; readonly "is_keyframe": boolean; readonly "quality": U53; readonly "sequence": U64; readonly "timestamp_ms": U64; readonly "rows": U53; readonly "named": U53; readonly "columns": U53; readonly "removed": U53; readonly "mismatched": U53; readonly "folded": U53; readonly "excluded": U53; readonly "numbers_at": U64; readonly "ids_at": U64; readonly "removed_at": U64; readonly "ends_at": U64; readonly "masks_at": U64; readonly "text_at": U64; readonly "string_count": U64; readonly "text_length": U64; readonly "row_mask_words": U64; readonly "key_mask_words": U64; } };
    };
    readonly SdkError: {
      "make"(tag: "Invalid", fields: { }): metrics_sdk_api_SdkError;
      "make"(tag: "InvalidUtf8", fields: { }): metrics_sdk_api_SdkError;
      "make"(tag: "Limit", fields: { }): metrics_sdk_api_SdkError;
      "make"(tag: "Allocation", fields: { }): metrics_sdk_api_SdkError;
      "make"(tag: "Unauthorized", fields: { }): metrics_sdk_api_SdkError;
      "make"(tag: "NonCanonical", fields: { }): metrics_sdk_api_SdkError;
      "make"(tag: "Truncated", fields: { }): metrics_sdk_api_SdkError;
      "make"(tag: "Unsupported", fields: { }): metrics_sdk_api_SdkError;
      "make"(tag: "Overflow", fields: { }): metrics_sdk_api_SdkError;
      "make"(tag: "TypeMismatch", fields: { }): metrics_sdk_api_SdkError;
      "split"(value: metrics_sdk_api_SdkError): { readonly tag: "Invalid"; readonly fields: { } } | { readonly tag: "InvalidUtf8"; readonly fields: { } } | { readonly tag: "Limit"; readonly fields: { } } | { readonly tag: "Allocation"; readonly fields: { } } | { readonly tag: "Unauthorized"; readonly fields: { } } | { readonly tag: "NonCanonical"; readonly fields: { } } | { readonly tag: "Truncated"; readonly fields: { } } | { readonly tag: "Unsupported"; readonly fields: { } } | { readonly tag: "Overflow"; readonly fields: { } } | { readonly tag: "TypeMismatch"; readonly fields: { } };
    };
    readonly TimedGroup: {
      "make"(fields: { readonly "group_start_ms": bigint; readonly "sequence": bigint; readonly "quality": number; readonly "is_keyframe": boolean; readonly "kind": number; }): metrics_sdk_api_TimedGroup;
      "split"(value: metrics_sdk_api_TimedGroup): { readonly tag: ""; readonly fields: { readonly "group_start_ms": U64; readonly "sequence": U64; readonly "quality": U53; readonly "is_keyframe": boolean; readonly "kind": U53; } };
    };
    "authorized_track"(arg0: Region, arg1: Region): Result_metrics_query_canonical_QueryTrack_metrics_sdk_api_SdkError;
    "decode_frame"(arg0: Region): Result_metrics_sdk_api_DecodedFrame_metrics_sdk_api_SdkError;
    "delta_bits"(arg0: bigint, arg1: bigint): Result_u64_metrics_sdk_api_SdkError;
    "encode_batch"(arg0: bigint, arg1: bigint, arg2: Region, arg3: Region, arg4: Vec_metrics_sdk_api_BatchLabel, arg5: Vec_metrics_sdk_api_BatchSample, arg6: Vec_metrics_sdk_api_BatchEvent): Result_Vec_u8_metrics_sdk_api_SdkError;
    "histogram_quantile_bits"(arg0: Region, arg1: number, arg2: number, arg3: bigint): Result_Option_u64_metrics_sdk_api_SdkError;
    "preset_track"(arg0: Region, arg1: Region): Result_metrics_query_canonical_QueryTrack_metrics_sdk_api_SdkError;
    "query_plan"(arg0: Region): Result_Vec_u8_metrics_sdk_api_SdkError;
    "query_track"(arg0: Region): Result_metrics_query_canonical_QueryTrack_metrics_sdk_api_SdkError;
    "sketch_histogram"(arg0: Region, arg1: number, arg2: number): Result_metrics_sdk_api_BatchHistogram_metrics_sdk_api_SdkError;
    "timed_group_header"(arg0: Region): Result_metrics_sdk_api_TimedGroup_metrics_sdk_api_SdkError;
    "validate_metric_name"(arg0: Region): Result_unit_metrics_sdk_api_SdkError;
    "validate_scope"(arg0: Region): Result_unit_metrics_sdk_api_SdkError;
    "wire_round_trip"(arg0: Region): Result_Vec_u8_metrics_sdk_api_SdkError;
  };
  readonly metrics_sketch: {
    readonly BucketRun: {
      "make"(fields: { readonly "offset": number; readonly "count": bigint; }): metrics_sketch_exp_BucketRun;
      "split"(value: metrics_sketch_exp_BucketRun): { readonly tag: ""; readonly fields: { readonly "offset": number; readonly "count": U64; } };
    };
  };
  readonly metrics_wire: {
    readonly SeriesKind: {
      "make"(tag: "DeltaCounterInt", fields: { readonly "window_ms": bigint; }): metrics_wire_model_SeriesKind;
      "make"(tag: "DeltaCounterFloat", fields: { readonly "window_ms": bigint; }): metrics_wire_model_SeriesKind;
      "make"(tag: "DeltaHistogram", fields: { readonly "window_ms": bigint; }): metrics_wire_model_SeriesKind;
      "make"(tag: "CumulativeCounterInt", fields: { }): metrics_wire_model_SeriesKind;
      "make"(tag: "CumulativeCounterFloat", fields: { }): metrics_wire_model_SeriesKind;
      "make"(tag: "CumulativeHistogram", fields: { }): metrics_wire_model_SeriesKind;
      "make"(tag: "GaugeInt", fields: { }): metrics_wire_model_SeriesKind;
      "make"(tag: "GaugeFloat", fields: { }): metrics_wire_model_SeriesKind;
      "make"(tag: "UntypedEndOfSeries", fields: { }): metrics_wire_model_SeriesKind;
      "split"(value: metrics_wire_model_SeriesKind): { readonly tag: "DeltaCounterInt"; readonly fields: { readonly "window_ms": U64; } } | { readonly tag: "DeltaCounterFloat"; readonly fields: { readonly "window_ms": U64; } } | { readonly tag: "DeltaHistogram"; readonly fields: { readonly "window_ms": U64; } } | { readonly tag: "CumulativeCounterInt"; readonly fields: { } } | { readonly tag: "CumulativeCounterFloat"; readonly fields: { } } | { readonly tag: "CumulativeHistogram"; readonly fields: { } } | { readonly tag: "GaugeInt"; readonly fields: { } } | { readonly tag: "GaugeFloat"; readonly fields: { } } | { readonly tag: "UntypedEndOfSeries"; readonly fields: { } };
    };
  };
  readonly types: {
    readonly Option_u64: {
      "make"(tag: "None", fields: { }): Option_u64;
      "make"(tag: "Some", fields: { readonly "_0": bigint; }): Option_u64;
      "split"(value: Option_u64): { readonly tag: "None"; readonly fields: { } } | { readonly tag: "Some"; readonly fields: { readonly "_0": U64; } };
    };
    readonly Result_Option_u64_metrics_sdk_api_SdkError: {
      "make"(tag: "Ok", fields: { readonly "_0": Option_u64; }): Result_Option_u64_metrics_sdk_api_SdkError;
      "make"(tag: "Err", fields: { readonly "_0": metrics_sdk_api_SdkError; }): Result_Option_u64_metrics_sdk_api_SdkError;
      "split"(value: Result_Option_u64_metrics_sdk_api_SdkError): { readonly tag: "Ok"; readonly fields: { readonly "_0": Option_u64; } } | { readonly tag: "Err"; readonly fields: { readonly "_0": metrics_sdk_api_SdkError; } };
    };
    readonly Result_Vec_u8_metrics_sdk_api_SdkError: {
      "make"(tag: "Ok", fields: { readonly "_0": Vec_u8; }): Result_Vec_u8_metrics_sdk_api_SdkError;
      "make"(tag: "Err", fields: { readonly "_0": metrics_sdk_api_SdkError; }): Result_Vec_u8_metrics_sdk_api_SdkError;
      "split"(value: Result_Vec_u8_metrics_sdk_api_SdkError): { readonly tag: "Ok"; readonly fields: { readonly "_0": Vec_u8; } } | { readonly tag: "Err"; readonly fields: { readonly "_0": metrics_sdk_api_SdkError; } };
    };
    readonly Result_metrics_query_canonical_QueryTrack_metrics_sdk_api_SdkError: {
      "make"(tag: "Ok", fields: { readonly "_0": metrics_query_canonical_QueryTrack; }): Result_metrics_query_canonical_QueryTrack_metrics_sdk_api_SdkError;
      "make"(tag: "Err", fields: { readonly "_0": metrics_sdk_api_SdkError; }): Result_metrics_query_canonical_QueryTrack_metrics_sdk_api_SdkError;
      "split"(value: Result_metrics_query_canonical_QueryTrack_metrics_sdk_api_SdkError): { readonly tag: "Ok"; readonly fields: { readonly "_0": metrics_query_canonical_QueryTrack; } } | { readonly tag: "Err"; readonly fields: { readonly "_0": metrics_sdk_api_SdkError; } };
    };
    readonly Result_metrics_sdk_api_BatchHistogram_metrics_sdk_api_SdkError: {
      "make"(tag: "Ok", fields: { readonly "_0": metrics_sdk_api_BatchHistogram; }): Result_metrics_sdk_api_BatchHistogram_metrics_sdk_api_SdkError;
      "make"(tag: "Err", fields: { readonly "_0": metrics_sdk_api_SdkError; }): Result_metrics_sdk_api_BatchHistogram_metrics_sdk_api_SdkError;
      "split"(value: Result_metrics_sdk_api_BatchHistogram_metrics_sdk_api_SdkError): { readonly tag: "Ok"; readonly fields: { readonly "_0": metrics_sdk_api_BatchHistogram; } } | { readonly tag: "Err"; readonly fields: { readonly "_0": metrics_sdk_api_SdkError; } };
    };
    readonly Result_metrics_sdk_api_DecodedFrame_metrics_sdk_api_SdkError: {
      "make"(tag: "Ok", fields: { readonly "_0": metrics_sdk_api_DecodedFrame; }): Result_metrics_sdk_api_DecodedFrame_metrics_sdk_api_SdkError;
      "make"(tag: "Err", fields: { readonly "_0": metrics_sdk_api_SdkError; }): Result_metrics_sdk_api_DecodedFrame_metrics_sdk_api_SdkError;
      "split"(value: Result_metrics_sdk_api_DecodedFrame_metrics_sdk_api_SdkError): { readonly tag: "Ok"; readonly fields: { readonly "_0": metrics_sdk_api_DecodedFrame; } } | { readonly tag: "Err"; readonly fields: { readonly "_0": metrics_sdk_api_SdkError; } };
    };
    readonly Result_metrics_sdk_api_TimedGroup_metrics_sdk_api_SdkError: {
      "make"(tag: "Ok", fields: { readonly "_0": metrics_sdk_api_TimedGroup; }): Result_metrics_sdk_api_TimedGroup_metrics_sdk_api_SdkError;
      "make"(tag: "Err", fields: { readonly "_0": metrics_sdk_api_SdkError; }): Result_metrics_sdk_api_TimedGroup_metrics_sdk_api_SdkError;
      "split"(value: Result_metrics_sdk_api_TimedGroup_metrics_sdk_api_SdkError): { readonly tag: "Ok"; readonly fields: { readonly "_0": metrics_sdk_api_TimedGroup; } } | { readonly tag: "Err"; readonly fields: { readonly "_0": metrics_sdk_api_SdkError; } };
    };
    readonly Result_u64_metrics_sdk_api_SdkError: {
      "make"(tag: "Ok", fields: { readonly "_0": bigint; }): Result_u64_metrics_sdk_api_SdkError;
      "make"(tag: "Err", fields: { readonly "_0": metrics_sdk_api_SdkError; }): Result_u64_metrics_sdk_api_SdkError;
      "split"(value: Result_u64_metrics_sdk_api_SdkError): { readonly tag: "Ok"; readonly fields: { readonly "_0": U64; } } | { readonly tag: "Err"; readonly fields: { readonly "_0": metrics_sdk_api_SdkError; } };
    };
    readonly Result_unit_metrics_sdk_api_SdkError: {
      "make"(tag: "Ok", fields: { readonly "_0": null; }): Result_unit_metrics_sdk_api_SdkError;
      "make"(tag: "Err", fields: { readonly "_0": metrics_sdk_api_SdkError; }): Result_unit_metrics_sdk_api_SdkError;
      "split"(value: Result_unit_metrics_sdk_api_SdkError): { readonly tag: "Ok"; readonly fields: { readonly "_0": null; } } | { readonly tag: "Err"; readonly fields: { readonly "_0": metrics_sdk_api_SdkError; } };
    };
    readonly String: {
      "bytes"(value: String): Uint8Array;
      "make"(values: string): String;
      "split"(value: String): string;
    };
    readonly Vec_metrics_sdk_api_BatchEvent: {
      "make"(values: Iterable<metrics_sdk_api_BatchEvent>): Vec_metrics_sdk_api_BatchEvent;
      "split"(value: Vec_metrics_sdk_api_BatchEvent): metrics_sdk_api_BatchEvent[];
    };
    readonly Vec_metrics_sdk_api_BatchLabel: {
      "make"(values: Iterable<metrics_sdk_api_BatchLabel>): Vec_metrics_sdk_api_BatchLabel;
      "split"(value: Vec_metrics_sdk_api_BatchLabel): metrics_sdk_api_BatchLabel[];
    };
    readonly Vec_metrics_sdk_api_BatchSample: {
      "make"(values: Iterable<metrics_sdk_api_BatchSample>): Vec_metrics_sdk_api_BatchSample;
      "split"(value: Vec_metrics_sdk_api_BatchSample): metrics_sdk_api_BatchSample[];
    };
    readonly Vec_metrics_sketch_exp_BucketRun: {
      "make"(values: Iterable<metrics_sketch_exp_BucketRun>): Vec_metrics_sketch_exp_BucketRun;
      "split"(value: Vec_metrics_sketch_exp_BucketRun): metrics_sketch_exp_BucketRun[];
    };
    readonly Vec_u8: {
      "bytes"(value: Vec_u8): Uint8Array;
      "make"(values: Iterable<number>): Vec_u8;
      "split"(value: Vec_u8): Uint8Array;
    };
  };
}

/** Loads the code beside this file. */
export declare function load(): Promise<Api>;
export interface Api {
  /**
   * Runs this at once with the memory of a `Vec<T>` or `&mut [T]`, which it can read and write. An element is an integer of a fixed
   * width or a `MaybeNan`. It refuses what a write could break, for which there is `copyOut`: a `&[T]`, a list of `f32` or `f64`, and
   * a list that something still borrows. The view must not escape the callback.
   */
  withView<T>(value: Owned, run: (view: NumericArray) => T): T;
  copyText(value: Owned): string;
  /** Frees a region of `reserve`. */
  release(region: Region): void;
  /**
   * Runs this, and then frees all that was made in it at once. Whatever it gives has to be JavaScript's own: each handle and region
   * from in there has expired. It takes regions from before, and no handles.
   */
  arena<T>(run: () => T): T;
}
export declare function instantiate(wasm: BufferSource): Promise<Api>;
/** Fixed-size reservations with revocable leases. */
export declare class RegionPool {
  constructor(api: Api, length: number, count?: number);
  acquire(): Region;
  release(slot: Region): void;
  [Symbol.dispose](): void;
}
