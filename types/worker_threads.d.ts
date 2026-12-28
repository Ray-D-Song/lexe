declare module "worker_threads" {
  import { EventEmitter } from "events";
  import { Readable, Writable } from "stream";

  type TransferList = Iterable<ArrayBuffer | MessagePort>;
  type MessageTransfer = TransferList | { transfer?: TransferList };
  const SHARE_ENV: unique symbol;
  const isMainThread: boolean;
  const isInternalThread: boolean;
  const resourceLimits: ResourceLimits;
  const threadId: number;
  const workerData: unknown;
  const parentPort: MessagePort | null;

  interface ResourceLimits {
    maxYoungGenerationSizeMb?: number;
    maxOldGenerationSizeMb?: number;
    codeRangeSizeMb?: number;
    stackSizeMb?: number;
  }

  interface WorkerOptions {
    workerData?: unknown;
    env?: Record<string, string> | typeof SHARE_ENV | null;
    argv?: unknown[];
    execArgv?: string[];
    name?: string;
    eval?: boolean;
    stdin?: boolean;
    stdout?: boolean;
    stderr?: boolean;
    transferList?: TransferList;
    resourceLimits?: ResourceLimits;
    trackUnmanagedFds?: boolean;
  }

  class Worker extends EventEmitter {
    constructor(filename: string | URL, options?: WorkerOptions);
    readonly threadId: number;
    readonly resourceLimits: ResourceLimits;
    readonly stdin: Writable | null;
    readonly stdout: Readable;
    readonly stderr: Readable;
    getHeapStatistics(): Promise<Record<string, number | boolean>>;
    getHeapSnapshot(options?: Record<string, unknown>): Promise<Readable>;
    postMessage(value: unknown, transfer?: MessageTransfer): void;
    terminate(callback?: (err: null, code: number) => void): Promise<number | undefined>;
    ref(): this;
    unref(): this;
  }

  class MessagePort extends EventTarget {
    private constructor();
    onmessage: ((event: MessageEvent) => void) | null;
    onmessageerror: ((event: MessageEvent) => void) | null;
    on(type: string, listener: (...args: any[]) => void): this;
    once(type: string, listener: (...args: any[]) => void): this;
    off(type: string, listener: (...args: any[]) => void): this;
    addListener(type: string, listener: (...args: any[]) => void): this;
    removeListener(type: string, listener: (...args: any[]) => void): this;
    removeAllListeners(type?: string): this;
    emit(type: string, data?: unknown): boolean;
    start(): void;
    close(callback?: () => void): void;
    postMessage(value: unknown, transfer?: MessageTransfer): void;
    hasRef(): boolean;
    ref(): this;
    unref(): this;
  }

  class MessageChannel {
    readonly port1: MessagePort;
    readonly port2: MessagePort;
  }

  class BroadcastChannel extends EventTarget {
    constructor(name: string);
    readonly name: string;
    onmessage: ((event: MessageEvent) => void) | null;
    onmessageerror: ((event: MessageEvent) => void) | null;
    postMessage(value: unknown): void;
    close(): void;
    ref(): this;
    unref(): this;
  }

  function getEnvironmentData(key: unknown): unknown;
  function setEnvironmentData(key: unknown, value: unknown): void;
  function markAsUntransferable(object: object): void;
  function markAsUncloneable(object: object): void;
  function isMarkedAsUntransferable(object: unknown): boolean;
  function moveMessagePortToContext(port: MessagePort, contextifiedSandbox: object): MessagePort;
  function postMessageToThread(threadId: number, value: unknown, transferList?: TransferList | number, timeout?: number): Promise<void>;
  function receiveMessageOnPort(port: MessagePort | BroadcastChannel): { message: unknown } | undefined;
  const threads: {
    isMainThread: typeof isMainThread;
    isInternalThread: typeof isInternalThread;
    parentPort: typeof parentPort;
    workerData: typeof workerData;
    threadId: typeof threadId;
    SHARE_ENV: typeof SHARE_ENV;
    resourceLimits: typeof resourceLimits;
    Worker: typeof Worker;
    MessagePort: typeof MessagePort;
    MessageChannel: typeof MessageChannel;
    BroadcastChannel: typeof BroadcastChannel;
    getEnvironmentData: typeof getEnvironmentData;
    setEnvironmentData: typeof setEnvironmentData;
    markAsUntransferable: typeof markAsUntransferable;
    markAsUncloneable: typeof markAsUncloneable;
    isMarkedAsUntransferable: typeof isMarkedAsUntransferable;
    moveMessagePortToContext: typeof moveMessagePortToContext;
    postMessageToThread: typeof postMessageToThread;
    receiveMessageOnPort: typeof receiveMessageOnPort;
  };
  export {
    Worker, MessageChannel, MessagePort, BroadcastChannel, SHARE_ENV, workerData, threadId,
    isMainThread, isInternalThread, parentPort, resourceLimits, getEnvironmentData,
    setEnvironmentData, markAsUntransferable, markAsUncloneable, isMarkedAsUntransferable,
    moveMessagePortToContext, postMessageToThread, receiveMessageOnPort,
    TransferList, ResourceLimits, WorkerOptions,
  };
  export default threads;

  global {
    type MessagePort = import("worker_threads").MessagePort;
    var MessagePort: typeof import("worker_threads").MessagePort;
    type MessageChannel = import("worker_threads").MessageChannel;
    var MessageChannel: typeof import("worker_threads").MessageChannel;
    type BroadcastChannel = import("worker_threads").BroadcastChannel;
    var BroadcastChannel: typeof import("worker_threads").BroadcastChannel;
  }
}

declare module "node:worker_threads" {
  export * from "worker_threads";
  export { default } from "worker_threads";
}
