// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//
// Node-compatible `worker_threads` (Worker spawn via OS-thread QuickJS isolate).

import { EventEmitter } from "node:events";

declare global {
  var __lexeWorkerIsMainThread: (() => boolean) | undefined;
  var __lexeWorkerThreadId: (() => number) | undefined;
  var __lexeWorkerSpawn:
    | ((
        filename: string,
        options: Record<string, unknown>,
        onEvent: (event: string, arg?: unknown) => void
      ) => {
        threadId: number;
        postMessage: (data: unknown, transfer?: { transfer: TransferList }) => void;
        getHeapSnapshot: (filename: string) => Promise<string>;
        terminate: () => void;
        ref: () => void;
        unref: () => void;
      })
    | undefined;
  var __lexeWorkerParentPostMessage:
    | ((data: unknown, transfer?: { transfer: TransferList }) => void)
    | undefined;
  var __lexeWorkerBroadcastEnv:
    | ((key: unknown, value: unknown) => void)
    | undefined;
  var __lexeWorkerApplyEnvironmentSnapshot: ((snapshot: unknown) => void) | undefined;
  var __lexeWorkerApplyEnvPatch: ((key: unknown, value: unknown) => void) | undefined;
  var __lexeWorkerDispatchParentMessage: ((data: unknown) => void) | undefined;
  var __lexeCreateLoopRefController: () => {
    ref(): void;
    unref(): void;
  };
  var __lexePortCreatePair: (() => [number, number]) | undefined;
  var __lexePortReceive: (id: number) => { message: unknown } | undefined;
  var __lexeMarkObject: (value: unknown, transfer: boolean) => void;
  var __lexeIsUntransferable: (value: unknown) => boolean;
  var __lexePortClose: ((id: number) => void) | undefined;
  var __lexePortSend:
    | ((id: number, data: unknown, transfer?: { transfer: TransferList }, source?: object) => void)
    | undefined;
  var __lexePortAttach:
    | ((id: number, onMsg: (data: unknown, closed: boolean) => void) => void)
    | undefined;
  var __lexeInstallPortCodec: (lookup: (key: object) => unknown, rebuild: (id: number) => object) => void;
  var __lexePortDetachSink: ((id: number) => void) | undefined;
  var __lexeVmMovePort:
    | ((sandbox: unknown, script: string, bridge: unknown) => unknown)
    | undefined;
  var __lexeWorkerPostToThread:
    | ((threadId: number, value: unknown, transfer?: { transfer: TransferList }, timeout?: number) => Promise<void>)
    | undefined;
  var __lexeWorkerResourceLimits: Record<string, number> | undefined;
}

function readIsMainThread(): boolean {
  if (typeof globalThis.__lexeWorkerIsMainThread === "function") {
    return globalThis.__lexeWorkerIsMainThread();
  }
  return true;
}

function readThreadId(): number {
  if (typeof globalThis.__lexeWorkerThreadId === "function") {
    return globalThis.__lexeWorkerThreadId();
  }
  return 0;
}

export const isMainThread = readIsMainThread();
export const isInternalThread = false;
export const threadId = readThreadId();

/** Populated in worker child before the worker script is imported. */
export let workerData: unknown = isMainThread
  ? null
  : (globalThis as { workerData?: unknown }).workerData;

(globalThis as { __lexeSetWorkerData?: (v: unknown) => void }).__lexeSetWorkerData = (
  v: unknown
) => {
  workerData = v;
  defaultExport.workerData = v;
};

type LoopRefController = ReturnType<typeof __lexeCreateLoopRefController>;

/** Worker-side environment mirror (synced from main via bootstrap / patches). */
const workerEnvironmentData = new Map<unknown, unknown>();

const envBootstrap = (globalThis as { __lexeWorkerEnvBootstrap?: Map<unknown, unknown> })
  .__lexeWorkerEnvBootstrap;
if (envBootstrap) {
  for (const [k, v] of envBootstrap.entries()) {
    workerEnvironmentData.set(k, v);
  }
  delete (globalThis as { __lexeWorkerEnvBootstrap?: Map<unknown, unknown> })
    .__lexeWorkerEnvBootstrap;
}

globalThis.__lexeWorkerApplyEnvironmentSnapshot = (snapshot: unknown) => {
  workerEnvironmentData.clear();
  if (snapshot && typeof snapshot === "object") {
    for (const [k, v] of Object.entries(snapshot as Record<string, unknown>)) {
      workerEnvironmentData.set(k, v);
    }
  }
};

globalThis.__lexeWorkerApplyEnvPatch = (key: unknown, value: unknown) => {
  workerEnvironmentData.set(key, value);
};

const environmentData = new Map<unknown, unknown>();

function environmentSnapshotForSpawn(): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [k, v] of environmentData.entries()) {
    out[String(k)] = v;
  }
  return out;
}

type TransferList = Iterable<unknown>;
type MessageTransfer = TransferList | { transfer?: TransferList };

function argumentError(name: string, expected: string): TypeError {
  return Object.assign(new TypeError('The "' + name + '" argument must be ' + expected), {
    code: "ERR_INVALID_ARG_TYPE",
  });
}

function received(value: unknown): string {
  if (value == null) return String(value);
  if (typeof value === "function") return "function " + value.name;
  if (typeof value === "object" && value.constructor?.name) {
    return "an instance of " + value.constructor.name;
  }
  return `type ${typeof value} (${require("node:util").inspect(value)})`;
}

// Reject a bad entry before cloning workerData or committing any transfers.
function workerEntry(filename: string | URL, evaluate: boolean): string {
  if (evaluate) {
    if (typeof filename !== "string") {
      throw Object.assign(new TypeError(
        "The property 'options.eval' must be false when 'filename' is not a string. Received true"
      ), { code: "ERR_INVALID_ARG_VALUE" });
    }
    return filename;
  }
  if (filename instanceof URL) {
    return filename.protocol === "data:" ? filename.href : require("node:url").fileURLToPath(filename);
  }
  if (typeof filename !== "string") {
    throw Object.assign(new TypeError(
      'The "filename" argument must be of type string or an instance of URL. Received ' + received(filename)
    ), { code: "ERR_INVALID_ARG_TYPE" });
  }
  if (/^\.\.?[\\/]/.test(filename) || require("node:path").isAbsolute(filename)) return filename;
  const scheme = filename.startsWith("file://") ? "file://" : filename.startsWith("data:") ? "data:" : "";
  const hint = scheme ? " Wrap " + scheme + " URLs with `new URL`." : "";
  throw Object.assign(new TypeError(
    "The worker script or module filename must be an absolute path or a relative path starting with './' or '../'." +
    hint + " Received " + JSON.stringify(filename)
  ), { code: "ERR_WORKER_PATH" });
}

function transferOptions(input?: MessageTransfer): { transfer: TransferList } | undefined {
  if (input == null) return undefined;
  if (typeof input !== "object") throw argumentError("transferList", "an object");
  const transfer = Symbol.iterator in input ? input : input.transfer;
  if (transfer === undefined) return undefined;
  if (transfer === null || typeof transfer !== "object" || !(Symbol.iterator in transfer)) {
    throw argumentError("transfer", "iterable");
  }
  return { transfer };
}

const workerFlags = new Set([
  "--no-warnings", "--trace-warnings", "--enable-source-maps", "--no-addons",
  "--no-experimental-sqlite", "--experimental-vm-modules",
]);

function validateExecArgv(flags: string[]): string[] {
  const result = flags.map(String);
  for (let i = 0; i < result.length; i++) {
    const flag = result[i];
    if (workerFlags.has(flag)) continue;
    if (flag === "--import" && result[i + 1]) { i++; continue; }
    if (flag.startsWith("--import=") && flag.length > 9) continue;
    throw Object.assign(new Error("Invalid Worker option " + flag), {
      code: "ERR_WORKER_INVALID_EXEC_ARGV",
    });
  }
  return result;
}

export interface ResourceLimits {
  maxYoungGenerationSizeMb?: number;
  maxOldGenerationSizeMb?: number;
  codeRangeSizeMb?: number;
  stackSizeMb?: number;
}

export interface WorkerOptions {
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
}

export const SHARE_ENV = Symbol.for("nodejs.worker_threads.SHARE_ENV");

function normalizeResourceLimits(limits?: ResourceLimits): Required<ResourceLimits> {
  const rec = limits && typeof limits === "object" ? limits : {};
  const pick = (v: unknown, def: number) =>
    typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : def;
  return {
    maxYoungGenerationSizeMb: pick(rec.maxYoungGenerationSizeMb, 16),
    maxOldGenerationSizeMb: pick(rec.maxOldGenerationSizeMb, 2048),
    codeRangeSizeMb: pick(rec.codeRangeSizeMb, 0),
    // Node defaults zero to 4 MiB and reserves at least 192 KiB for startup.
    stackSizeMb: Math.max(192 / 1024, pick(rec.stackSizeMb, 4) || 4),
  };
}

export const resourceLimits: ResourceLimits = isMainThread
  ? {}
  : globalThis.__lexeWorkerResourceLimits ?? {};

function toDataCloneError(err: unknown): DOMException {
  if (
    err &&
    typeof err === "object" &&
    "name" in err &&
    (err as { name?: string }).name === "DataCloneError"
  ) {
    return err as DOMException;
  }
  const message =
    err && typeof err === "object" && "message" in err
      ? String((err as { message?: unknown }).message ?? err)
      : String(err ?? "The object could not be cloned.");
  return new DOMException(message, "DataCloneError");
}

type MessageListener = (data: unknown) => void;

// A port is identified by its wrapper, never by properties inherited or
// copied from a real port. Looking up a transfer must not invoke getters.
const portToken = Symbol();
const portStates = new WeakMap<object, { id: number; detach(checkOnly?: boolean): boolean }>();
const registerPort = portStates.set.bind(portStates);
const lookupPort = portStates.get.bind(portStates);
const receivePortMessage = Symbol("receiveMessageOnPort");

function reportListenerError(error: unknown): void {
  // EventTarget continues dispatch, then surfaces the exception to the host.
  process.nextTick(() => { throw error; });
}

export class MessagePort {
  #onmessage: ((ev: { data: unknown }) => void) | null = null;
  onmessageerror: ((ev: unknown) => void) | null = null;
  #parentQueue: unknown[] = [];
  #eventWrappers = new WeakMap<MessageListener, MessageListener>();
  #referenced = false;
  #portId = 0;
  #listeners = new Map<string, Set<MessageListener>>();
  #onceWrappers = new WeakMap<MessageListener, MessageListener>();
  #closed = false;
  #detached = false;
  #started = false;
  #attachedToHub = false;
  #explicitUnref = false;
  readonly #loopRef: LoopRefController;

  constructor(portId = 0, token?: symbol) {
    this.#loopRef =
      typeof globalThis.__lexeCreateLoopRefController === "function"
        ? globalThis.__lexeCreateLoopRefController()
        : { ref() {}, unref() {} };
    if (token === portToken && portId > 0) {
      this.#portId = portId;
      registerPort(this, {
        id: portId,
        detach(this: MessagePort, checkOnly = false) {
          if (this.#closed || this.#detached) return true;
          if (checkOnly) return false;
          this.#detached = true;
          this.#closed = true;
          this.#referenced = false;
          this.#loopRef.unref();
          return false;
        },
      });
    }
  }

  get onmessage(): ((ev: { data: unknown }) => void) | null {
    return this.#onmessage;
  }

  set onmessage(handler: ((ev: { data: unknown }) => void) | null) {
    this.#onmessage = typeof handler === "function" ? handler : null;
    this.#syncListeners();
  }

  #syncListeners(): void {
    const listening = !!(this.#onmessage || this.#listeners.get("message")?.size);
    if (!this.#closed && listening && !this.#explicitUnref) {
      this.#referenced = true;
      this.#loopRef.ref();
    } else {
      this.#referenced = false;
      this.#loopRef.unref();
    }
    if (listening) this.start();
    else if (this.#started) {
      this.#started = false;
      if (this.#attachedToHub) globalThis.__lexePortDetachSink?.(this.#portId);
      this.#attachedToHub = false;
    }
  }

  start(): void {
    if (this.#closed || this.#started) return;
    this.#started = true;
    if (this.#portId === 0) {
      queueMicrotask(() => this.#drainParentMessages());
    } else if (globalThis.__lexePortAttach) {
      this.#attachedToHub = true;
      globalThis.__lexePortAttach(this.#portId, (data, closed) => {
        if (closed) this.close();
        else if (!this.#closed) this.dispatchMessage(data);
      });
    }
  }

  [receivePortMessage](): { message: unknown } | undefined {
    if (this.#closed) return;
    if (this.#portId) return globalThis.__lexePortReceive(this.#portId);
    if (this.#parentQueue.length) return { message: this.#parentQueue.shift() };
  }

  _enqueueParentMessage(data: unknown) {
    if (this.#closed) return;
    this.#parentQueue.push(data);
    this.#drainParentMessages();
  }

  #drainParentMessages() {
    while (this.#started && !this.#closed && this.#parentQueue.length) {
      this.dispatchMessage(this.#parentQueue.shift());
    }
  }

  close(callback?: () => void): void {
    if (typeof callback === "function") queueMicrotask(() => callback.call(this));
    if (this.#closed) return;
    this.#closed = true;
    if (this.#portId > 0) {
      if (typeof globalThis.__lexePortClose === "function") {
        globalThis.__lexePortClose(this.#portId);
      }
    }
    this.#referenced = false;
    this.#parentQueue = [];
    this.#loopRef.unref();
    this.#dispatch("close", undefined);
  }

  postMessage(message: unknown, transfer?: MessageTransfer): void {
    // Closed ports still validate the message and the transfer list. Never
    // send through a stale id after ownership has moved to another isolate.
    const id = this.#closed || this.#detached ? 0 : this.#portId;
    globalThis.__lexePortSend?.(id, message, transferOptions(transfer), this);
  }

  #messageEvent(data: unknown) {
    return typeof MessageEvent === "function"
      ? new MessageEvent("message", { data })
      : { type: "message", data, target: this, currentTarget: this };
  }

  dispatchMessage(data: unknown): void {
    this.#dispatch("message", data);
    if (typeof this.onmessage === "function") {
      try {
        this.onmessage(this.#messageEvent(data));
      } catch (error) {
        reportListenerError(error);
      }
    }
  }

  [Symbol.for("nodejs.util.inspect.custom")](): string {
    return "MessagePort { active: " + !this.#closed + ", refed: " + this.#referenced + " }";
  }

  hasRef(): boolean {
    return this.#referenced;
  }

  ref(): this {
    if (this.#closed) return this;
    this.#referenced = true;
    this.#explicitUnref = false;
    this.#loopRef.ref();
    return this;
  }

  unref(): this {
    this.#referenced = false;
    this.#explicitUnref = true;
    this.#loopRef.unref();
    return this;
  }

  addEventListener(type: string, listener: MessageListener, options?: { once?: boolean }): void {
    let wrapped = this.#eventWrappers.get(listener);
    if (!wrapped) {
      wrapped = (data) => {
        if (options?.once) this.removeEventListener(type, listener);
        const ev = type === "message" ? this.#messageEvent(data) : { type, target: this };
        if (typeof listener === "function") listener.call(this, ev);
        else (listener as EventListenerObject).handleEvent(ev as Event);
      };
      this.#eventWrappers.set(listener, wrapped);
    }
    this.on(type, wrapped);
  }

  removeEventListener(type: string, listener: MessageListener): void {
    const wrapped = this.#eventWrappers.get(listener);
    if (wrapped) this.off(type, wrapped);
  }

  on(type: string, listener: MessageListener): this {
    let set = this.#listeners.get(type);
    if (!set) this.#listeners.set(type, set = new Set());
    set.add(listener);
    if (type === "message") this.#syncListeners();
    return this;
  }

  once(type: string, listener: MessageListener): this {
    const wrapped: MessageListener = (data: unknown) => {
      this.off(type, wrapped);
      listener.call(this, data);
    };
    this.#onceWrappers.set(listener, wrapped);
    return this.on(type, wrapped);
  }

  addListener(type: string, listener: MessageListener): this {
    return this.on(type, listener);
  }

  off(type: string, listener: MessageListener): this {
    const set = this.#listeners.get(type);
    set?.delete(listener);
    const wrapped = this.#onceWrappers.get(listener);
    if (wrapped) set?.delete(wrapped);
    if (type === "message") this.#syncListeners();
    return this;
  }

  removeListener(type: string, listener: MessageListener): this {
    return this.off(type, listener);
  }

  removeAllListeners(type?: string): this {
    if (type === undefined) {
      this.#listeners.clear();
    } else {
      this.#listeners.delete(type);
    }
    if (type === undefined || type === "message") this.#syncListeners();
    return this;
  }

  #dispatch(type: string, data: unknown) {
    const set = this.#listeners.get(type);
    if (!set) return;
    for (const fn of [...set]) {
      try {
        fn.call(this, data);
      } catch (error) {
        reportListenerError(error);
      }
    }
  }
}

/** Worker-side port talking to the parent over process IPC. */
class WorkerParentPort extends MessagePort {
  postMessage(message: unknown, transfer?: MessageTransfer): void {
    if (typeof globalThis.__lexeWorkerParentPostMessage !== "function") {
      throw new Error("worker parent IPC is unavailable");
    }
    globalThis.__lexeWorkerParentPostMessage(message, transferOptions(transfer));
  }
}

let workerParentPort: WorkerParentPort | null = null;

globalThis.__lexeWorkerDispatchParentMessage = (data: unknown) => {
  workerParentPort?._enqueueParentMessage(data);
};

export const parentPort: WorkerParentPort | null = isMainThread
  ? null
  : (workerParentPort = new WorkerParentPort());

export class Worker extends EventEmitter {
  get threadId(): number {
    return this.#exited ? -1 : this.#handle.threadId;
  }
  readonly stdin: unknown;
  readonly stdout: unknown;
  readonly stderr: unknown;
  #exited = false;
  #resourceLimits: Required<ResourceLimits>;
  #handle: {
    threadId: number;
    postMessage: (data: unknown, transfer?: { transfer?: TransferList }) => void;
    getHeapSnapshot: (filename: string) => Promise<string>;
    terminate: () => void;
    writeStdin: (chunk: unknown) => void;
    endStdin: () => void;
    ref: () => void;
    unref: () => void;
  };

  get resourceLimits(): ResourceLimits {
    return this.#exited ? {} : { ...this.#resourceLimits };
  }

  constructor(filename: string | URL, options: WorkerOptions = {}) {
    super();
    if (typeof globalThis.__lexeWorkerSpawn !== "function") {
      throw new Error("worker_threads.Worker is unavailable in this build");
    }
    const evaluate = Boolean(options.eval);
    const path = workerEntry(filename, evaluate);
    const resolvedLimits = normalizeResourceLimits(options.resourceLimits);
    this.#resourceLimits = resolvedLimits;

    if (options.argv !== undefined && !Array.isArray(options.argv)) {
      throw argumentError("options.argv", "an Array");
    }
    if (options.execArgv !== undefined && !Array.isArray(options.execArgv)) {
      throw argumentError("options.execArgv", "an Array");
    }
    const spawnOptions: Record<string, unknown> = {
      argv: options.argv?.map(String),
      execArgv: options.execArgv === undefined ? process.execArgv : validateExecArgv(options.execArgv),
      workerData: options.workerData ?? null,
      lexeEnvironmentSnapshot: environmentSnapshotForSpawn(),
      lexeResourceLimits: resolvedLimits,
      trackUnmanagedFds: Boolean(options.trackUnmanagedFds ?? true),
    };
    const env: unknown = options.env;
    if (env === SHARE_ENV) {
      spawnOptions.lexeEnvShare = true;
    } else if (env != null) {
      if (typeof env !== "object") {
        throw Object.assign(new TypeError(
          'The "options.env" property must be of type object or one of undefined, null, ' +
          'or worker_threads.SHARE_ENV. Received ' + received(env)
        ), { code: "ERR_INVALID_ARG_TYPE" });
      }
      const envCopy: Record<string, string> = Object.create(null);
      for (const [k, v] of Object.entries(env)) {
        envCopy[k] = String(v);
      }
      if (envCopy.NODE_OPTIONS) {
        spawnOptions.envFlags = validateExecArgv(envCopy.NODE_OPTIONS.trim().split(/\s+/).filter(Boolean));
      }
      spawnOptions.lexeEnvMap = envCopy;
    }
    const name = options.name;
    if (name) {
      if (typeof name !== "string") {
        throw Object.assign(new TypeError(
          'The "options.name" property must be of type string. Received ' + received(name)
        ), { code: "ERR_INVALID_ARG_TYPE" });
      }
      spawnOptions.name = name.trim();
    }
    if (evaluate) spawnOptions.eval = true;
    if (options.stdin) spawnOptions.stdin = true;
    // The Worker constructor reads indexed entries. MessagePort.postMessage
    // separately accepts iterables and the { transfer } overload.
    const list = options.transferList;
    if (list) spawnOptions.lexeWorkerDataTransfer = { transfer: Array.prototype.values.call(list) };

    const { PassThrough, Writable } = require("node:stream");
    const stdoutStream = new PassThrough();
    const stderrStream = new PassThrough();
    if (!options.stdout) stdoutStream.on("data", (chunk: Uint8Array) => process.stdout.write(chunk));
    if (!options.stderr) stderrStream.on("data", (chunk: Uint8Array) => process.stderr.write(chunk));
    const stdinStream = options.stdin ? new Writable({
      write(chunk: unknown, _enc: unknown, cb: () => void) {
        handle.writeStdin(chunk);
        cb();
      },
      final(cb: () => void) {
        handle.endStdin();
        cb();
      },
    }) : null;
    this.stdin = stdinStream;
    this.stdout = stdoutStream;
    this.stderr = stderrStream;

    const handle = globalThis.__lexeWorkerSpawn(path, spawnOptions, (event, arg) => {
      if (event === "stdout") {
        stdoutStream.push(arg);
        return;
      }
      if (event === "stderr") {
        stderrStream.push(arg);
        return;
      }
      if (event === "exit") {
        if (this.#exited) return;
        this.#exited = true;
        stdoutStream.push(null);
        stderrStream.push(null);
        this.emit("exit", arg);
        this.removeAllListeners();
        return;
      }
      this.emit(event, arg);
    });
    this.#handle = handle;
    const dc = (globalThis as any).__diagnosticsChannelState;
    if (dc?.hasSubscribers("worker_threads")) dc.publish("worker_threads", { worker: this });
  }

  postMessage(value: unknown, transfer?: MessageTransfer): void {
    this.#handle.postMessage(value, transferOptions(transfer));
  }

  async getHeapSnapshot(): Promise<unknown> {
    if (this.#exited) throw new Error("worker is not running");
    const fs = require("node:fs");
    const path = require("node:path");
    const os = require("node:os");
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-worker-heap-"));
    try {
      const filename = await this.#handle.getHeapSnapshot(path.join(dir, "heap.heapsnapshot"));
      const stream = fs.createReadStream(filename);
      stream.once("close", () => fs.rmSync(dir, { recursive: true, force: true }));
      return stream;
    } catch (error) {
      fs.rmSync(dir, { recursive: true, force: true });
      throw error;
    }
  }

  terminate(): Promise<number | undefined> {
    if (this.#exited) return Promise.resolve(undefined);
    const exited = new Promise<number>((resolve) => this.once("exit", resolve));
    this.ref();
    this.#handle.terminate();
    return exited;
  }

  ref(): this {
    if (!this.#exited) this.#handle.ref();
    return this;
  }

  unref(): this {
    this.#handle.unref();
    return this;
  }
}

globalThis.__lexeInstallPortCodec(lookupPort, id => new MessagePort(id, portToken));

export class MessageChannel {
  port1: MessagePort;
  port2: MessagePort;
  constructor() {
    const [id1, id2] = globalThis.__lexePortCreatePair!();
    this.port1 = new MessagePort(id1, portToken);
    this.port2 = new MessagePort(id2, portToken);
  }
}

export const BroadcastChannel = (globalThis as { BroadcastChannel?: unknown })
  .BroadcastChannel;

export function getEnvironmentData(key: unknown): unknown {
  const store = readIsMainThread() ? environmentData : workerEnvironmentData;
  if (!store.has(key)) {
    return undefined;
  }
  return structuredClone(store.get(key));
}

export function setEnvironmentData(key: unknown, value: unknown): void {
  if (!isMainThread) {
    throw new Error("setEnvironmentData is not supported in workers");
  }
  const cloned = structuredClone(value);
  environmentData.set(key, cloned);
  if (typeof globalThis.__lexeWorkerBroadcastEnv === "function") {
    globalThis.__lexeWorkerBroadcastEnv(key, cloned);
  }
}

export function markAsUntransferable(object: unknown): void {
  globalThis.__lexeMarkObject(object, true);
}

export function markAsUncloneable(object: unknown): void {
  globalThis.__lexeMarkObject(object, false);
}

export function isMarkedAsUntransferable(object: unknown): boolean {
  return globalThis.__lexeIsUntransferable(object);
}

const vmPortFactoryScript = `(function(bridge) {
  const { portId, registerPort, postMessage, attach, close, loopRef, toCloneErr } = bridge;
  class MessagePort {
    constructor() {
      this._onmessage = null;
      this.onmessageerror = null;
      this._listeners = new Map();
      this._onceWrappers = new WeakMap();
      this._closed = false;
      this._detached = false;
      this._started = false;
      this._attached = false;
      this._explicitUnref = false;
      this._loopRef = loopRef();
      registerPort(this, {
        id: portId,
        detach(checkOnly = false) {
          if (this._closed || this._detached) return true;
          if (checkOnly) return false;
          this._detached = true;
          this._closed = true;
          this._loopRef.unref();
          return false;
        },
      });
    }
    get onmessage() { return this._onmessage; }
    set onmessage(h) {
      this._onmessage = typeof h === "function" ? h : null;
      if (this._onmessage) { this._started = true; this._attach(); }
    }
    _attach() {
      if (this._attached || this._closed || this._detached) return;
      this._attached = true;
      if (!this._explicitUnref) this._loopRef.ref();
      attach(portId, (data, closed) => {
        if (closed) return this.close();
        if (this._closed || this._detached) return;
        this._dispatch(data);
      });
    }
    _dispatch(data) {
      if (this._closed || this._detached) return;
      if (typeof this._onmessage === "function") {
        try { this._onmessage({ data }); } catch {}
      }
      const set = this._listeners.get("message");
      if (set) {
        for (const fn of [...set]) {
          try { fn(data); } catch {}
        }
      }
      const evSet = this._listeners.get("__event__message");
      if (evSet) {
        for (const fn of [...evSet]) {
          try { fn({ type: "message", data, target: this, currentTarget: this }); } catch {}
        }
      }
    }
    postMessage(value, transfer) {
      try {
        postMessage(this._closed || this._detached ? 0 : portId, value, transfer, this);
      } catch (err) {
        throw toCloneErr(err);
      }
    }
    start() { this._started = true; this._attach(); }
    close() {
      if (this._closed) return;
      this._closed = true;
      this._loopRef.unref();
      close(portId);
      const set = this._listeners.get("close");
      if (set) {
        for (const fn of [...set]) {
          try { fn(); } catch {}
        }
      }
    }
    on(ev, fn) {
      let set = this._listeners.get(ev);
      if (!set) { set = new Set(); this._listeners.set(ev, set); }
      set.add(fn);
      if (ev === "message") { this._started = true; this._attach(); }
      return this;
    }
    addListener(ev, fn) { return this.on(ev, fn); }
    once(ev, fn) {
      const w = (...args) => { this.off(ev, w); fn(...args); };
      this._onceWrappers.set(fn, w);
      return this.on(ev, w);
    }
    off(ev, fn) {
      const set = this._listeners.get(ev);
      if (set) {
        set.delete(fn);
        const w = this._onceWrappers.get(fn);
        if (w) { set.delete(w); this._onceWrappers.delete(fn); }
      }
      return this;
    }
    removeListener(ev, fn) { return this.off(ev, fn); }
    addEventListener(ev, fn) { return this.on("__event__" + ev, fn); }
    removeEventListener(ev, fn) { return this.off("__event__" + ev, fn); }
    ref() { this._explicitUnref = false; if (!this._closed && !this._detached) this._loopRef.ref(); return this; }
    unref() { this._explicitUnref = true; this._loopRef.unref(); return this; }
  }
  return new MessagePort();
})`;

export function moveMessagePortToContext(
  port: unknown,
  contextifiedSandbox: unknown
): unknown {
  const state = port && typeof port === "object" ? lookupPort(port) : undefined;
  if (!state) {
    const err = new TypeError('The "port" argument must be an instance of MessagePort.');
    (err as { code?: string }).code = "ERR_INVALID_ARG_TYPE";
    throw err;
  }
  if (typeof globalThis.__lexeVmMovePort !== "function") {
    require("node:vm");
  }
  if (typeof globalThis.__lexeVmMovePort !== "function") {
    throw new Error("node:vm is unavailable for moveMessagePortToContext");
  }
  const { id: portId, detach } = state;
  if (detach.call(port, true)) {
    throw new DOMException("MessagePort has already been detached", "DataCloneError");
  }
  // A rejected context must leave ownership and pending messages intact.
  const moved = globalThis.__lexeVmMovePort(contextifiedSandbox, vmPortFactoryScript, {
    portId,
    registerPort,
    postMessage: (id: number, value: unknown, transfer?: unknown[], source?: object) =>
      globalThis.__lexePortSend?.(id, value, transferOptions(transfer), source),
    attach: (id: number, cb: (data: unknown) => void) => globalThis.__lexePortAttach?.(id, cb),
    close: (id: number) => globalThis.__lexePortClose?.(id),
    loopRef: () =>
      typeof globalThis.__lexeCreateLoopRefController === "function"
        ? globalThis.__lexeCreateLoopRefController()
        : { ref() {}, unref() {} },
    toCloneErr: toDataCloneError,
  });
  detach.call(port);
  globalThis.__lexePortDetachSink?.(portId);
  return moved;
}

export async function postMessageToThread(
  targetThreadId: number,
  value: unknown,
  transferList?: unknown[] | number,
  timeout?: number
): Promise<void> {
  if (typeof transferList === "number") {
    timeout = transferList;
    transferList = undefined;
  }
  if (typeof targetThreadId !== "number" || !Number.isInteger(targetThreadId) || targetThreadId < 0) {
    const err = new TypeError('The "threadId" argument must be a non-negative integer.');
    (err as { code?: string }).code = "ERR_INVALID_ARG_TYPE";
    throw err;
  }
  if (timeout !== undefined) {
    if (typeof timeout !== "number") {
      const err = new TypeError('The "timeout" argument must be of type number.');
      (err as { code?: string }).code = "ERR_INVALID_ARG_TYPE";
      throw err;
    }
    if (Number.isNaN(timeout) || timeout < 0) {
      const err = new RangeError('The "timeout" argument must be >= 0.');
      (err as { code?: string }).code = "ERR_OUT_OF_RANGE";
      throw err;
    }
  }
  if (typeof globalThis.__lexeWorkerPostToThread !== "function") {
    const err = new Error("Worker messaging is unavailable");
    (err as { code?: string }).code = "ERR_WORKER_MESSAGING_FAILED";
    throw err;
  }
  try {
    await globalThis.__lexeWorkerPostToThread(
      targetThreadId,
      value,
      transferOptions(transferList), timeout
    );
  } catch (err) {
    if (
      err &&
      typeof err === "object" &&
      "code" in err &&
      String(err.code).startsWith("ERR_WORKER_MESSAGING_")
    ) {
      throw err;
    }
    throw toDataCloneError(err);
  }
}

export function receiveMessageOnPort(port: unknown): { message: unknown } | undefined {
  if (!(port instanceof MessagePort)) {
    throw Object.assign(new TypeError('The "port" argument must be a MessagePort instance'), {
      code: "ERR_INVALID_ARG_TYPE",
    });
  }
  return port[receivePortMessage]();
}

const defaultExport = {
  isMainThread,
  isInternalThread,
  parentPort,
  workerData,
  threadId,
  SHARE_ENV,
  resourceLimits,
  Worker,
  MessagePort,
  MessageChannel,
  BroadcastChannel,
  getEnvironmentData,
  setEnvironmentData,
  markAsUntransferable,
  markAsUncloneable,
  isMarkedAsUntransferable,
  moveMessagePortToContext,
  postMessageToThread,
  receiveMessageOnPort,
};

export default defaultExport;
