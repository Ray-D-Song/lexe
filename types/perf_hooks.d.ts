declare module "perf_hooks" {
  export interface EventLoopUtilization {
    idle: number;
    active: number;
    utilization: number;
  }

  export interface PerformanceMarkOptions {
    detail?: unknown;
    startTime?: number;
  }
  export interface PerformanceMeasureOptions {
    detail?: unknown;
    start?: string | number;
    end?: string | number;
    duration?: number;
  }

  export class PerformanceEntry {
    protected constructor();
    readonly name: string;
    readonly entryType: string;
    readonly startTime: number;
    readonly duration: number;
    readonly detail?: unknown;
    toJSON(): { name: string; entryType: string; startTime: number; duration: number };
  }
  export class PerformanceMark extends PerformanceEntry {
    constructor(name: string, options?: PerformanceMarkOptions);
    readonly entryType: "mark";
    readonly detail: unknown;
  }
  export class PerformanceMeasure extends PerformanceEntry {
    readonly entryType: "measure";
    readonly detail: unknown;
  }
  export class PerformanceResourceTiming extends PerformanceEntry {
    readonly entryType: "resource";
    readonly initiatorType: string;
    readonly nextHopProtocol: string | undefined;
    readonly workerStart: number;
    readonly redirectStart: number;
    readonly redirectEnd: number;
    readonly fetchStart: number;
    readonly domainLookupStart: number;
    readonly domainLookupEnd: number;
    readonly connectStart: number;
    readonly connectEnd: number;
    readonly secureConnectionStart: number;
    readonly requestStart: number;
    readonly responseStart: number;
    readonly responseEnd: number;
    readonly transferSize: number;
    readonly encodedBodySize: number;
    readonly decodedBodySize: number;
    readonly deliveryType: string;
    readonly responseStatus: number;
  }
  export interface PerformanceNodeTiming extends PerformanceEntry {
    readonly entryType: "node";
    readonly nodeStart: number;
    readonly v8Start: number;
    readonly bootstrapComplete: number;
    readonly environment: number;
    readonly loopStart: number;
    readonly loopExit: number;
    readonly idleTime: number;
    readonly uvMetricsInfo: { loopCount: number; events: number; eventsWaiting: number };
  }

  interface EntryList {
    getEntries(): PerformanceEntry[];
    getEntriesByName(name: string, type?: string): PerformanceEntry[];
    getEntriesByType(type: string): PerformanceEntry[];
  }
  export interface PerformanceObserverEntryList extends EntryList {}
  export class PerformanceObserverEntryList {
    private constructor();
  }
  export type PerformanceObserverCallback = (list: PerformanceObserverEntryList, observer: PerformanceObserver) => void;
  export class PerformanceObserver {
    constructor(callback: PerformanceObserverCallback);
    static readonly supportedEntryTypes: readonly string[];
    observe(options: { entryTypes: string[]; type?: never } | { type: string; buffered?: boolean; entryTypes?: never }): void;
    disconnect(): void;
    takeRecords(): PerformanceEntry[];
  }

  export interface Histogram {
    readonly count: number;
    readonly countBigInt: bigint;
    readonly exceeds: number;
    readonly exceedsBigInt: bigint;
    readonly min: number;
    readonly minBigInt: bigint;
    readonly max: number;
    readonly maxBigInt: bigint;
    readonly mean: number;
    readonly stddev: number;
    readonly percentiles: Map<number, number>;
    readonly percentilesBigInt: Map<number, bigint>;
    percentile(percentile: number): number;
    percentileBigInt(percentile: number): bigint;
    reset(): void;
    toJSON(): {
      count: number; min: number; max: number; mean: number;
      exceeds: number; stddev: number; percentiles: Record<number, number>;
    };
  }
  export interface RecordableHistogram extends Histogram {
    record(value: number | bigint): void;
    recordDelta(): void;
    add(other: RecordableHistogram): void;
  }
  export interface IntervalHistogram extends Histogram {
    enable(): boolean;
    disable(): boolean;
  }
  export function createHistogram(options?: { lowest?: number; highest?: number; figures?: number }): RecordableHistogram;
  export function monitorEventLoopDelay(options?: { resolution?: number }): IntervalHistogram;
  export function eventLoopUtilization(first?: EventLoopUtilization, second?: EventLoopUtilization): EventLoopUtilization;
  export function timerify<T extends (...args: any[]) => any>(fn: T, options?: { histogram?: RecordableHistogram; name?: string }): T;

  export interface Performance extends EntryList {}
  export class Performance extends EventTarget {
    private constructor();
    readonly timeOrigin: number;
    readonly nodeTiming: PerformanceNodeTiming;
    now(): number;
    toJSON(): { timeOrigin: number; nodeTiming: PerformanceNodeTiming; eventLoopUtilization: EventLoopUtilization };
    mark<T>(name: string, options: PerformanceMarkOptions & { detail: T }): PerformanceMark & { readonly detail: T };
    mark(name: string, options?: PerformanceMarkOptions): PerformanceMark;
    measure(name: string, startMark?: string, endMark?: string): PerformanceMeasure;
    measure<T>(name: string, options: PerformanceMeasureOptions & { detail: T }): PerformanceMeasure & { readonly detail: T };
    measure(name: string, options: PerformanceMeasureOptions): PerformanceMeasure;
    clearMarks(name?: string): void;
    clearMeasures(name?: string): void;
    clearResourceTimings(name?: string): void;
    setResourceTimingBufferSize(size: number): void;
    markResourceTiming(info: { name: string } & Partial<PerformanceResourceTiming>): PerformanceResourceTiming;
    markResourceTiming(
      timingInfo: object, requestedUrl: string, initiatorType: string, global: object,
      cacheMode: "" | "local", bodyInfo: object, responseStatus: number, deliveryType?: string
    ): PerformanceResourceTiming;
    onresourcetimingbufferfull: ((event: Event) => void) | null;
    eventLoopUtilization: typeof eventLoopUtilization;
    timerify: typeof timerify;
  }
  export const performance: Performance;
  export const constants: Readonly<{
    NODE_PERFORMANCE_GC_MAJOR: number;
    NODE_PERFORMANCE_GC_MINOR: number;
    NODE_PERFORMANCE_GC_INCREMENTAL: number;
    NODE_PERFORMANCE_GC_WEAKCB: number;
    NODE_PERFORMANCE_GC_FLAGS_NO: number;
    NODE_PERFORMANCE_GC_FLAGS_CONSTRUCT_RETAINED: number;
    NODE_PERFORMANCE_GC_FLAGS_FORCED: number;
    NODE_PERFORMANCE_GC_FLAGS_SYNCHRONOUS_PHANTOM_PROCESSING: number;
    NODE_PERFORMANCE_GC_FLAGS_ALL_AVAILABLE_GARBAGE: number;
    NODE_PERFORMANCE_GC_FLAGS_ALL_EXTERNAL_MEMORY: number;
    NODE_PERFORMANCE_GC_FLAGS_SCHEDULE_IDLE: number;
  }>;
}

declare module "node:perf_hooks" {
  export * from "perf_hooks";
  import * as hooks from "perf_hooks";
  export default hooks;
}
