/** Explicit, in-process QuickJS diagnostics. Snapshots pause the runtime. */
declare module "lexe:diagnostics" {
  import { Readable } from "node:stream";
  export interface HeapSamplingOptions {
    samplingInterval?: number;
    stackDepth?: number;
  }
  export interface SamplingProfileNode {
    id: number;
    callFrame: { functionName: string; scriptId: string; url: string; lineNumber: number; columnNumber: number };
    selfSize: number;
    children: SamplingProfileNode[];
  }
  export interface SamplingProfile {
    head: SamplingProfileNode;
    samples: { size: number; nodeId: number; ordinal: number }[];
    lexe: { schemaVersion: 1; engine: "quickjs"; samplingInterval: number; estimated: true; coverage: string };
  }
  export function capabilities(): {
    schemaVersion: 1;
    engine: "quickjs";
    heapSnapshot: boolean;
    heapSampling: boolean;
    remoteInspector: boolean;
    nativeAllocationSampling: boolean;
    resourceOwnership: boolean;
    completeWeakGraph: boolean;
  };
  export function collectGarbage(): void;
  export function getMemoryStats(): { schemaVersion: 1; rss?: number; quickjs: import("node:v8").HeapStatistics; objectsByClass: Record<string, number>; diagnostics: { trackedObjectIds: number; sampledAllocations: number }; linuxResources?: { fileDescriptors: number; socketDescriptors: number } };
  export function writeHeapSnapshot(filename?: string): string;
  export function getHeapSnapshot(): Readable;
  export function startHeapSampling(options?: HeapSamplingOptions): void;
  export function getHeapSamplingProfile(): SamplingProfile;
  export function stopHeapSampling(): SamplingProfile;
}
