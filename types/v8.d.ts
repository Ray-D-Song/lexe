/**
 * Node-compatible `v8` surface backed by QuickJS heap statistics.
 *
 * Node-compatible field names expose QuickJS counters. Heap snapshots
 * describe the QuickJS graph with the documented ownership coverage limits.
 */
declare module "v8" {
  export interface HeapStatistics {
    total_heap_size: number;
    total_heap_size_executable: number;
    total_physical_size: number;
    total_available_size: number;
    used_heap_size: number;
    heap_size_limit: number;
    malloced_memory: number;
    peak_malloced_memory: number;
    does_zap_garbage: number;
    number_of_native_contexts: number;
    number_of_detached_contexts: number;
    total_global_handles_size: number;
    used_global_handles_size: number;
    external_memory: number;
    total_allocated_bytes: number;
  }

  export interface HeapSpaceStatistics {
    space_name: string;
    space_size: number;
    space_used_size: number;
    space_available_size: number;
    physical_space_size: number;
  }

  export interface HeapCodeStatistics {
    code_and_metadata_size: number;
    bytecode_and_metadata_size: number;
    external_script_source_size: number;
    cpu_profiler_metadata_size: number;
  }

  export interface HeapSnapshotOptions {
    exposeInternals?: boolean;
    exposeNumericValues?: boolean;
  }
  /** Capturing a heap graph pauses this runtime. */
  export function writeHeapSnapshot(filename?: string | Uint8Array | import("node:url").URL, options?: HeapSnapshotOptions): string;
  export function getHeapSnapshot(options?: HeapSnapshotOptions): import("node:stream").Readable;
  export function setHeapSnapshotNearHeapLimit(limit: number): void;

  export function getCppHeapStatistics(type?: "brief" | "detailed"): {
    committed_size_bytes: number;
    resident_size_bytes: number;
    used_size_bytes: number;
    detail_level: "brief" | "detailed";
    space_statistics: unknown[];
    type_names: string[];
  };
  export function queryObjects(ctor: Function, options?: { format?: "count" }): number;
  export function queryObjects(ctor: Function, options: { format: "summary" }): string[];

  export interface GCHeapSample {
    heapStatistics: {
      totalHeapSize: number;
      usedHeapSize: number;
      totalPhysicalSize: number;
      mallocedMemory: number;
      heapSizeLimit: number;
      totalAvailableSize: number;
    };
    heapSpaceStatistics: Array<{
      spaceName: string;
      spaceSize: number;
      spaceUsedSize: number;
      spaceAvailableSize: number;
      physicalSpaceSize: number;
    }>;
  }
  export interface GCProfile {
    version: number;
    startTime: number;
    endTime: number;
    statistics: Array<{ gcType: string; beforeGC: GCHeapSample; afterGC: GCHeapSample; cost: number }>;
  }
  export class GCProfiler {
    start(): void;
    stop(): GCProfile | undefined;
  }

  /** Registration requires an active startup snapshot builder. */
  export namespace startupSnapshot {
    function isBuildingSnapshot(): boolean;
    function addSerializeCallback(callback: () => void): void;
    function addSerializeCallback<T>(callback: (data: T) => void, data: T): void;
    function addDeserializeCallback(callback: () => void): void;
    function addDeserializeCallback<T>(callback: (data: T) => void, data: T): void;
    function setDeserializeMainFunction(callback: () => void): void;
    function setDeserializeMainFunction<T>(callback: (data: T) => void, data: T): void;
  }
  export function cachedDataVersionTag(): number;
  export function isStringOneByteRepresentation(value: string): boolean;
  export function serialize(value: unknown): Buffer;
  export function deserialize(buffer: ArrayBufferView): any;
  export class Serializer {
    writeHeader(): void;
    writeValue(value: unknown): void;
    writeUint32(value: number): void;
    writeUint64(high: number, low: number): void;
    writeDouble(value: number): void;
    writeRawBytes(buffer: ArrayBufferView): void;
    transferArrayBuffer(id: number, buffer: ArrayBuffer): void;
    releaseBuffer(): Buffer;
  }
  export class DefaultSerializer extends Serializer {}
  export class Deserializer {
    constructor(buffer: ArrayBufferView);
    readHeader(): boolean;
    readValue(): any;
    readUint32(): number;
    readUint64(): [number, number];
    readDouble(): number;
    readRawBytes(length: number): Buffer;
    transferArrayBuffer(id: number, buffer: ArrayBuffer): void;
    getWireFormatVersion(): number;
  }
  export class DefaultDeserializer extends Deserializer {}

  /** Save QuickJS function counts when NODE_V8_COVERAGE is set and reset them. */
  export function takeCoverage(): void;
  /** Discard pending counts and disable collection for this runtime. */
  export function stopCoverage(): void;
  export function getHeapStatistics(): HeapStatistics;
  export function getHeapSpaceStatistics(): HeapSpaceStatistics[];
  export function getHeapCodeStatistics(): HeapCodeStatistics;
  /** Supports the allow-natives-syntax switch. Other V8 tuning flags have no effect. */
  export function setFlagsFromString(flags: string): void;
}

declare module "node:v8" {
  export * from "v8";
  import * as v8 from "v8";
  export default v8;
}
