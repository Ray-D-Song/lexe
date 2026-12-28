// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//
// Node-compatible `worker_threads` (Worker spawn via OS-thread QuickJS isolate).

import { EventEmitter } from "node:events";

interface NativeWorkerHandle {
  threadId: number;
  eventLoopStats: () => { idle: number; active: number };
  postMessage: (data: unknown, transfer?: { transfer?: TransferList }) => void;
  getHeapStatistics: () => Promise<Record<string, number | boolean>>;
  getHeapSnapshot: (filename: string) => Promise<string>;
  terminate: () => void;
  writeStdin: (chunk: unknown) => void;
  endStdin: () => void;
  ref: () => void;
  unref: () => void;
}

declare global {
  var __lexeWorkerIsMainThread: (() => boolean) | undefined;
  var __lexeWorkerThreadId: (() => number) | undefined;
  var __lexeWorkerSpawn:
    | ((
        filename: string,
        options: Record<string, unknown>,
        onEvent: (event: string, arg?: unknown) => void
      ) => NativeWorkerHandle)
    | undefined;
  var __lexeWorkerParentPostMessage: ((data: unknown, transfer?: { transfer: TransferList }) => void) | undefined;
  var __lexeWorkerBroadcastEnv: ((key: unknown, value: unknown) => void) | undefined;
  var __lexeWorkerApplyEnvironmentSnapshot: ((snapshot: unknown) => void) | undefined;
  var __lexeWorkerApplyEnvPatch: ((key: unknown, value: unknown) => void) | undefined;
  var __lexeWorkerDispatchParentMessage: ((data: unknown) => void) | undefined;
  var __lexeCreateLoopRefController: () => {
    ref(): void;
    unref(): void;
  };
  var __lexeReceiveBroadcast: (port: unknown) => { message: unknown } | undefined;
  var __lexePortCreatePair: (() => [number, number]) | undefined;
  var __lexePortReceive: (id: number) => { message: unknown } | undefined;
  var __lexeMarkObject: (value: unknown, transfer: boolean) => void;
  var __lexeIsUntransferable: (value: unknown) => boolean;
  var __lexePortClose: ((id: number) => void) | undefined;
  var __lexePortSend:
    | ((id: number, data: unknown, transfer?: { transfer: TransferList }, source?: object) => void)
    | undefined;
  var __lexePortAttach:
    | ((
        id: number,
        onMsg: (data: unknown, closed: boolean, ports: MessagePort[], ready: number, failed?: boolean) => void,
        closeOnly?: boolean
      ) => void)
    | undefined;
  var __lexeInstallPortCodec: (
    lookup: (key: object) => unknown,
    rebuild: (id: number, global: object) => object
  ) => (port: MessagePort) => PortResource;
  var __lexePortDetachSink: ((id: number) => void) | undefined;
  var __lexeVmMovePort: ((sandbox: unknown, script: string, bridge: unknown) => unknown) | undefined;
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
export const isInternalThread = (globalThis as any).__lexeInternalThread === true;
export const threadId = readThreadId();

/** Populated in worker child before the worker script is imported. */
export let workerData: unknown =
  isMainThread || isInternalThread ? null : (globalThis as { workerData?: unknown }).workerData;

(globalThis as { __lexeSetWorkerData?: (v: unknown) => void }).__lexeSetWorkerData = (v: unknown) => {
  workerData = v;
  defaultExport.workerData = v;
};
Object.defineProperty(globalThis, "__lexeSetWorkerData", { enumerable: false });

type LoopRefController = ReturnType<typeof __lexeCreateLoopRefController>;

/** Worker-side environment mirror (synced from main via bootstrap / patches). */
const workerEnvironmentData = new Map<unknown, unknown>();

const envBootstrap = (globalThis as { __lexeWorkerEnvBootstrap?: Map<unknown, unknown> }).__lexeWorkerEnvBootstrap;
if (envBootstrap) {
  for (const [k, v] of envBootstrap.entries()) {
    workerEnvironmentData.set(k, v);
  }
  delete (globalThis as { __lexeWorkerEnvBootstrap?: Map<unknown, unknown> }).__lexeWorkerEnvBootstrap;
}

globalThis.__lexeWorkerApplyEnvironmentSnapshot = (snapshot: unknown) => {
  workerEnvironmentData.clear();
  if (snapshot && typeof snapshot === "object") {
    for (const [k, v] of Object.entries(snapshot as Record<string, unknown>)) {
      workerEnvironmentData.set(k, v);
    }
  }
};
Object.defineProperty(globalThis, "__lexeWorkerApplyEnvironmentSnapshot", { enumerable: false });

globalThis.__lexeWorkerApplyEnvPatch = (key: unknown, value: unknown) => {
  workerEnvironmentData.set(key, value);
};
Object.defineProperty(globalThis, "__lexeWorkerApplyEnvPatch", { enumerable: false });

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

function codedError<T extends Error>(error: T, code: string): T {
  Object.assign(error, { code });
  const name = error.name + " [" + code + "]";
  if (typeof error.stack === "string" && error.stack.startsWith(error.name + ":"))
    error.stack = name + error.stack.slice(error.name.length);
  return Object.defineProperty(error, "toString", {
    configurable: true, writable: true,
    value() { return this.name + " [" + this.code + "]: " + this.message; },
  });
}

function argumentError(name: string, expected: string): TypeError {
  return codedError(new TypeError('The "' + name + '" argument must be ' + expected), "ERR_INVALID_ARG_TYPE");
}

function invalidExecArgv(flag: string): Error {
  return codedError(new Error("Initiated Worker with invalid execArgv flags: " + flag),
                    "ERR_WORKER_INVALID_EXEC_ARGV");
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
      throw Object.assign(
        new TypeError("The property 'options.eval' must be false when 'filename' is not a string. Received true"),
        { code: "ERR_INVALID_ARG_VALUE" }
      );
    }
    return filename;
  }
  if (filename instanceof URL) {
    return filename.protocol === "data:" ? filename.href : require("node:url").fileURLToPath(filename);
  }
  if (typeof filename !== "string") {
    throw Object.assign(
      new TypeError(
        'The "filename" argument must be of type string or an instance of URL. Received ' + received(filename)
      ),
      { code: "ERR_INVALID_ARG_TYPE" }
    );
  }
  if (/^\.\.?[\\/]/.test(filename) || require("node:path").isAbsolute(filename)) return filename;
  const scheme = filename.startsWith("file://") ? "file://" : filename.startsWith("data:") ? "data:" : "";
  const hint = scheme ? " Wrap " + scheme + " URLs with `new URL`." : "";
  throw Object.assign(
    new TypeError(
      "The worker script or module filename must be an absolute path or a relative path starting with './' or '../'." +
        hint +
        " Received " +
        JSON.stringify(filename)
    ),
    { code: "ERR_WORKER_PATH" }
  );
}

function transferOptions(input?: MessageTransfer): { transfer: TransferList } | undefined {
  if (input == null) return undefined;
  const invalid = (key: string) =>
    Object.assign(new TypeError("Optional " + key + " argument must be an iterable"), { code: "ERR_INVALID_ARG_TYPE" });
  if (typeof input !== "object") throw invalid("transferList");
  const direct = Symbol.iterator in input;
  const transfer = direct ? input : input.transfer;
  if (transfer === undefined) return undefined;
  const key = direct ? "transferList" : "options.transfer";
  if (transfer === null || typeof transfer !== "object") throw invalid(key);
  const iterator = transfer[Symbol.iterator];
  if (typeof iterator !== "function") throw invalid(key);
  const items = Reflect.apply(iterator, transfer, []);
  if (items == null || typeof items.next !== "function") throw invalid(key);
  // Resolve the iterable once. A generator may have side effects or be single-use.
  return { transfer: Array.from({ [Symbol.iterator]: () => items }) };
}

const workerFlags = new Set([
  "--no-warnings",
  "--trace-warnings",
  "--enable-source-maps",
  "--no-addons",
  "--no-experimental-sqlite",
  "--experimental-vm-modules",
  "--experimental-detect-module",
  "--no-experimental-detect-module",
  "--trace-exit",
  "--frozen-intrinsics",
  "--async-context-frame",
  "--no-async-context-frame",
  "--experimental-eventsource",
  "--no-experimental-eventsource",
  "--experimental-websocket",
  "--no-experimental-websocket",
  "--network-family-autoselection",
  "--enable-network-family-autoselection",
  "--no-network-family-autoselection",
  "--experimental-require-module",
  "--no-experimental-require-module",
  "--preserve-symlinks",
  "--preserve-symlinks-main",
  "--throw-deprecation",
  "--trace-deprecation",
  "--no-deprecation",
  "--pending-deprecation",
  "--no-experimental-strip-types",
  "--experimental-strip-types",
  "--experimental-transform-types",
]);

function validateExecArgv(flags: string[], fromEnv = false): string[] {
  const result = flags.map(String);
  for (let i = 0; i < result.length; i++) {
    const flag = result[i].replace(/^[^=]*/, (key) => key.replaceAll("_", "-"));
    if (flag === "--" && !fromEnv) return result.slice(0, i);
    if (workerFlags.has(flag)) continue;
    if (!fromEnv && (flag === "--expose-internals" || flag === "--no-expose-internals")) continue;
    const name = flag.split("=", 1)[0];
    // A worker shares the process inspector. Do not bind the parent's
    // port again, or allow non-loopback endpoints through execArgv.
    if (!fromEnv && name === "--inspect") {
      if (flag === name) continue;
      const match = /^--inspect=(?:(?:localhost|127\.0\.0\.1):)?(\d+)$/.exec(flag);
      const port = match ? Number(match[1]) : -1;
      if (port === 0 || (port >= 1024 && port <= 65535)) continue;
      throw invalidExecArgv(flag);
    }
    if (name === "--disable-proto" || name === "--dns-result-order" ||
        name === "--network-family-autoselection-attempt-timeout") {
      const mode = flag.includes("=") ? flag.slice(flag.indexOf("=") + 1) : result[++i];
      if (name === "--disable-proto" && (mode === "delete" || mode === "throw")) continue;
      if (name === "--dns-result-order" && ["ipv4first", "ipv6first", "verbatim"].includes(mode)) continue;
      if (name === "--network-family-autoselection-attempt-timeout" &&
          /^\d+$/.test(mode) && Number(mode) <= 0xffffffff) continue;
      throw invalidExecArgv(flag);
    }
    if (flag === "--heapsnapshot-near-heap-limit" || flag.startsWith("--heapsnapshot-near-heap-limit=")) {
      const value = flag.includes("=") ? flag.slice(flag.indexOf("=") + 1) : result[++i];
      if (/^\d+$/.test(value) && Number(value) <= 0xffffffff) continue;
      throw invalidExecArgv(flag);
    }
    if (fromEnv && process.allowedNodeEnvironmentFlags.has(flag)) {
      if (["--title", "-r", "--import", "--require", "--input-type", "--disable-warning"].includes(flag)) {
        if (result[i + 1]) {
          i++;
          continue;
        }
      } else continue;
    }
    const acceptsValue =
      flag === "--input-type" ||
      flag === "--disable-warning" ||
      flag === "--import" ||
      flag === "--require" ||
      flag === "-r" ||
      (fromEnv && flag === "--title");
    if (acceptsValue && result[i + 1]) {
      i++;
      continue;
    }
    if (
      /^(?:--input-type|--disable-warning|--import|--require|-r)=.+/.test(flag) ||
      (fromEnv && /^--title=.+/.test(flag))
    )
      continue;
    throw invalidExecArgv(flag);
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
  trackUnmanagedFds?: boolean;
}

export const SHARE_ENV = Symbol.for("nodejs.worker_threads.SHARE_ENV");

function normalizeResourceLimits(limits?: ResourceLimits): Required<ResourceLimits> {
  const rec = limits && typeof limits === "object" ? limits : {};
  const pick = (v: unknown, def: number) => (typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : def);
  return {
    maxYoungGenerationSizeMb: pick(rec.maxYoungGenerationSizeMb, 16),
    maxOldGenerationSizeMb: pick(rec.maxOldGenerationSizeMb, 2048),
    codeRangeSizeMb: pick(rec.codeRangeSizeMb, 0),
    // Node defaults zero to 4 MiB and reserves at least 192 KiB for startup.
    stackSizeMb: Math.max(192 / 1024, pick(rec.stackSizeMb, 4) || 4),
  };
}

export const resourceLimits: ResourceLimits = isMainThread ? {} : (globalThis.__lexeWorkerResourceLimits ?? {});

function toDataCloneError(err: unknown): DOMException {
  if (err && typeof err === "object" && "name" in err && (err as { name?: string }).name === "DataCloneError") {
    return err as DOMException;
  }
  const message =
    err && typeof err === "object" && "message" in err
      ? String((err as { message?: unknown }).message ?? err)
      : String(err ?? "The object could not be cloned.");
  return new DOMException(message, "DataCloneError");
}

type PortResource = (port: MessagePort, callback?: () => void) => void;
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
  process.nextTick(() => {
    throw error;
  });
}

const listenersChanged = Symbol.for("lexe.event.listenersChanged");
const nodeListener = Symbol.for("lexe.event.nodeListener");
const enqueueParent = Symbol("enqueueParent");
const deliver = Symbol("deliver");

// The Node-style and DOM-style APIs share a single EventTarget. The former
// unwraps event data and the latter retains the event and its target.
class NodeEventTarget extends EventTarget {
  static get defaultMaxListeners() { return EventEmitter.defaultMaxListeners; }

  setMaxListeners(n: number): this {
    checkNodeEventTarget(this);
    if (typeof n !== "number") throw argumentError("n", "of type number");
    if (!(n >= 0)) {
      throw Object.assign(new RangeError('The value of "n" is out of range'), { code: "ERR_OUT_OF_RANGE" });
    }
    (this as any)[(EventEmitter as any).kMaxEventTargetListeners] = n;
    return this;
  }

  getMaxListeners(): number {
    checkNodeEventTarget(this);
    return (this as any)[(EventEmitter as any).kMaxEventTargetListeners] ?? EventEmitter.defaultMaxListeners;
  }

  eventNames(): string[] {
    checkNodeEventTarget(this);
    return (this as any)[Symbol.for("lexe.event.names")]();
  }

  listenerCount(type: string): number {
    checkNodeEventTarget(this);
    return (this as any)[Symbol.for("lexe.event.listeners")](type).length;
  }

  on(type: string, listener: MessageListener): this {
    checkNodeEventTarget(this);
    this.addEventListener(type, listener as EventListener, { [nodeListener]: true } as AddEventListenerOptions);
    return this;
  }

  once(type: string, listener: MessageListener): this {
    checkNodeEventTarget(this);
    this.addEventListener(type, listener as EventListener, { once: true, [nodeListener]: true } as AddEventListenerOptions);
    return this;
  }

  addListener(type: string, listener: MessageListener): this {
    checkNodeEventTarget(this);
    return this.on(type, listener);
  }

  off(type: string, listener: MessageListener): this {
    checkNodeEventTarget(this);
    this.removeEventListener(type, listener as EventListener);
    return this;
  }

  removeListener(type: string, listener: MessageListener): this {
    checkNodeEventTarget(this);
    return this.off(type, listener);
  }

  removeAllListeners(type?: string): this {
    checkNodeEventTarget(this);
    for (const name of type === undefined ? this.eventNames() : [type])
      (this as any)[Symbol.for("lexe.event.clear")](name);
    return this;
  }

  emit(type: string, data?: unknown): boolean {
    checkNodeEventTarget(this);
    if (typeof type !== "string") throw argumentError("type", "of type string");
    const handled = this.listenerCount(type) > 0;
    this[deliver](type, data);
    return handled;
  }

  [deliver](type: string, data?: unknown, ports: MessagePort[] = []) {
    const event =
      type === "message" || type === "messageerror"
        ? new MessageEvent(type, { data, ports: ports as unknown as MessageEventInit["ports"] })
        : new CustomEvent(type, { detail: data });
    // The public MessageEvent constructor defaults undefined to null.
    // Received messages retain the actual serialized value.
    if ((type === "message" || type === "messageerror") && data === undefined) {
      Object.defineProperty(event, "data", { value: undefined, configurable: true });
    }
    (this as any)[Symbol.for("lexe.event.deliver")](event, data);
  }
}

function checkNodeEventTarget(value: unknown) {
  if (!(value instanceof NodeEventTarget))
    throw Object.assign(new TypeError('Value of "this" must be of type NodeEventTarget'), { code: "ERR_INVALID_THIS" });
}

function invalidPortConstructor(): never {
  throw Object.assign(new TypeError("Constructor cannot be called"), { code: "ERR_CONSTRUCT_CALL_INVALID" });
}

class MessagePortImpl extends NodeEventTarget {
  #onmessage: ((ev: any) => void) | null = null;
  #onmessageerror: ((ev: any) => void) | null = null;
  #parentQueue: unknown[] = [];
  #referenced = false;
  #portId = 0;
  #closed = false;
  #closing = false;
  #inBatch = 0;
  #started = false;
  #closeOnly = false;
  #explicitUnref = false;
  readonly #loopRef: LoopRefController;
  readonly #resource: PortResource;

  constructor(portId = 0, token?: symbol) {
    if (token !== portToken) invalidPortConstructor();
    super();
    this.#loopRef = globalThis.__lexeCreateLoopRefController?.() ?? { ref() {}, unref() {} };
    if (portId > 0) {
      this.#portId = portId;
      registerPort(this, {
        id: portId,
        detach(this: MessagePortImpl, checkOnly = false) {
          if (this.#closed || this.#closing) return true;
          if (checkOnly) return false;
          this.#closed = true;
          this.#referenced = false;
          this.#loopRef.unref();
          this.#resource?.(this);
          return false;
        },
      });
    }
    this.#resource = initPortResource(this);
  }

  get onmessage() {
    return this.#onmessage;
  }
  set onmessage(handler) {
    this.removeEventListener("message", this.#onmessage);
    this.#onmessage = typeof handler === "function" ? handler : null;
    this.addEventListener("message", this.#onmessage);
  }

  get onmessageerror() {
    return this.#onmessageerror;
  }
  set onmessageerror(handler) {
    this.removeEventListener("messageerror", this.#onmessageerror);
    this.#onmessageerror = typeof handler === "function" ? handler : null;
    this.addEventListener("messageerror", this.#onmessageerror);
  }

  [listenersChanged](type: string, adding: boolean) {
    if (this.#closed || this.#closing) return;
    if (type === "message" || type === "messageerror") {
      const count = this.listenerCount("message") + this.listenerCount("messageerror");
      if (adding && count === 1) this.ref();
      if (count > 0) return this.start();
      this.unref();
      this.#started = false;
      if (this.#portId) globalThis.__lexePortDetachSink?.(this.#portId);
    } else if (type !== "close" || this.#started) {
      return;
    }
    if (this.#portId && this.listenerCount("close") && !this.#closeOnly) {
      this.#closeOnly = true;
      globalThis.__lexePortAttach?.(this.#portId, () => this.#finishClose(), true);
    }
  }

  start(): void {
    if (this.#closed || this.#closing || this.#started) return;
    this.#started = true;
    if (this.#portId === 0) {
      queueMicrotask(() => this.#drainParentMessages());
    } else {
      if (this.#closeOnly) globalThis.__lexePortDetachSink?.(this.#portId);
      this.#closeOnly = false;
      this.#attach();
    }
  }

  #attach() {
    globalThis.__lexePortAttach?.(this.#portId, (data, closed, ports, ready, failed) => {
      if (closed) return this.#finishClose();
      if (this.#closed || (this.#closing && !this.#inBatch)) return;
      this.#inBatch = ready;
      this.#resource(this, () => this[deliver](failed ? "messageerror" : "message", data, ports));
      if (!this.#closing) this.#inBatch = 0;
    });
  }

  [receivePortMessage](): { message: unknown } | undefined {
    if (this.#closed || this.#closing) return;
    if (this.#portId) return globalThis.__lexePortReceive(this.#portId);
    if (this.#parentQueue.length) return { message: this.#parentQueue.shift() };
  }

  [enqueueParent](data: unknown) {
    if (this.#closed || this.#closing) return;
    this.#parentQueue.push(data);
    this.#drainParentMessages();
  }

  #drainParentMessages() {
    while (this.#started && !this.#closed && !this.#closing && this.#parentQueue.length) {
      this.#resource(this, () => this[deliver]("message", this.#parentQueue.shift()));
    }
  }

  close(callback?: () => void): void {
    if (this.#closed) return;
    if (typeof callback === "function") this.once("close", callback);
    if (this.#closing) return;
    // Closing during a delivery preserves the batch already taken from
    // the channel. Later posts are ignored and close listeners run once.
    this.#closing = true;
    setImmediate(() => this.#finishClose());
  }

  #finishClose() {
    if (this.#closed) return;
    this.#closed = true;
    if (this.#portId) globalThis.__lexePortClose?.(this.#portId);
    this.#referenced = false;
    this.#parentQueue = [];
    this.#loopRef.unref();
    this.#resource?.(this, () => this[deliver]("close"));
    this.#resource?.(this);
  }

  postMessage(message: unknown, transfer?: MessageTransfer): void {
    const id = this.#closed || this.#closing ? 0 : this.#portId;
    globalThis.__lexePortSend?.(id, message, transferOptions(transfer), this);
  }

  [Symbol.for("nodejs.util.inspect.custom")](): string {
    return "MessagePort [EventTarget] { active: " + !this.#closed + ", refed: " + this.#referenced + " }";
  }

  hasRef(): boolean {
    return this.#referenced;
  }

  ref(): this {
    if (this.#closed) return this;
    this.#referenced = true;
    this.#loopRef.ref();
    if (this.#explicitUnref && this.#started && this.#portId) this.#attach();
    this.#explicitUnref = false;
    return this;
  }

  unref(): this {
    this.#referenced = false;
    this.#explicitUnref = true;
    this.#loopRef.unref();
    return this;
  }
}

export type MessagePort = MessagePortImpl;
export const MessagePort = new Proxy(MessagePortImpl, { apply: invalidPortConstructor });
Object.defineProperty(MessagePort, "name", { value: "MessagePort", configurable: true });
Object.defineProperty(MessagePort.prototype, "constructor", { value: MessagePort });
for (const key of ["close", "hasRef", "postMessage", "ref", "start", "unref", "onmessage", "onmessageerror"]) {
  Object.defineProperty(MessagePort.prototype, key, { enumerable: true });
}
const realmPorts = new WeakMap<object, (id: number) => object>();
const initPortResource = globalThis.__lexeInstallPortCodec(
  lookupPort,
  (id, realm) => realmPorts.get(realm)?.(id) ?? new MessagePort(id, portToken)
);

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
  workerParentPort?.[enqueueParent](data);
};
Object.defineProperty(globalThis, "__lexeWorkerDispatchParentMessage", { enumerable: false });

export const parentPort: WorkerParentPort | null =
  isMainThread || isInternalThread ? null : (workerParentPort = new WorkerParentPort(0, portToken));

export class Worker extends EventEmitter {
  get threadId(): number {
    return this.#exited ? -1 : this.#handle.threadId;
  }
  readonly #stdin: unknown;
  readonly #stdout: unknown;
  readonly #stderr: unknown;
  get stdin() { return this.#stdin; }
  get stdout() { return this.#stdout; }
  get stderr() { return this.#stderr; }
  #exited = false;
  readonly #messages: MessagePort;
  #resourceLimits: Required<ResourceLimits>;
  readonly performance = {
    eventLoopUtilization: (first?: { idle: number; active: number }, second?: { idle: number; active: number }) => {
      if (this.#exited) return { idle: 0, active: 0, utilization: 0 };
      const current = second && first ? first : this.#handle.eventLoopStats();
      const previous = second ?? first;
      const active = current.active - (previous?.active ?? 0);
      const idle = current.idle - (previous?.idle ?? 0);
      return { idle, active, utilization: active + idle ? active / (active + idle) : 0 };
    },
  };
  #handle: NativeWorkerHandle;

  get resourceLimits(): ResourceLimits {
    return this.#exited ? {} : { ...this.#resourceLimits };
  }

  constructor(filename: string | URL, options: WorkerOptions = {}) {
    super();
    if ((process as any)[Symbol.for("lexe.startupSnapshot")])
      throw Object.assign(new Error("Creating workers is not supported in startup snapshot"), {
        code: "ERR_NOT_SUPPORTED_IN_SNAPSHOT",
      });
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
        throw Object.assign(
          new TypeError(
            'The "options.env" property must be of type object or one of undefined, null, ' +
              "or worker_threads.SHARE_ENV. Received " +
              received(env)
          ),
          { code: "ERR_INVALID_ARG_TYPE" }
        );
      }
      const envCopy: Record<string, string> = Object.create(null);
      for (const [k, v] of Object.entries(env)) {
        envCopy[k] = String(v);
      }
      spawnOptions.lexeEnvMap = envCopy;
    }
    // With no overrides workers inherit the parent's parsed launch policy.
    // Explicit env/execArgv requires parsing the supplied environment anew.
    if (spawnOptions.lexeEnvMap || options.execArgv !== undefined) {
      const vars = (spawnOptions.lexeEnvMap ?? process.env) as Record<string, string>;
      const flags = (globalThis as any).__lexeParseWorkerOptions(vars.NODE_OPTIONS ?? "");
      if (!flags) {
        throw Object.assign(new Error("Invalid quotes in NODE_OPTIONS"), {
          code: "ERR_WORKER_INVALID_EXEC_ARGV",
        });
      }
      spawnOptions.envFlags = validateExecArgv(flags, true);
    }
    const name = options.name;
    if (name) {
      if (typeof name !== "string") {
        throw Object.assign(
          new TypeError('The "options.name" property must be of type string. Received ' + received(name)),
          { code: "ERR_INVALID_ARG_TYPE" }
        );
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
    const stdinStream = options.stdin
      ? new Writable({
          write(chunk: unknown, _enc: unknown, cb: () => void) {
            handle.writeStdin(chunk);
            cb();
          },
          final(cb: () => void) {
            handle.endStdin();
            cb();
          },
        })
      : null;
    this.#stdin = stdinStream;
    this.#stdout = stdoutStream;
    this.#stderr = stderrStream;

    const handle = globalThis.__lexeWorkerSpawn(path, spawnOptions, (event, arg) => {
      if (event === "message") {
        this.#messages[enqueueParent](arg);
        return;
      }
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
        this.#messages.unref().close();
        stdoutStream.push(null);
        stderrStream.push(null);
        this.emit("exit", arg);
        this.removeAllListeners();
        return;
      }
      this.emit(event, arg);
    });
    this.#handle = handle;
    // The worker handle owns liveness until the caller explicitly refs the
    // receiving port. Messages have their own async_hooks execution scope.
    this.#messages = new MessagePort(0, portToken);
    this.#messages.on("message", (data) => this.emit("message", data)).unref();
    process.emit("worker", this);
    const dc = (globalThis as any).__diagnosticsChannelState;
    if (dc?.hasSubscribers("worker_threads")) dc.publish("worker_threads", { worker: this });
  }

  postMessage(value: unknown, transfer?: MessageTransfer): void {
    this.#handle.postMessage(value, transferOptions(transfer));
  }

  async getHeapStatistics(): Promise<Record<string, number | boolean>> {
    if (this.#exited) {
      throw Object.assign(new Error("Worker instance not running"), { code: "ERR_WORKER_NOT_RUNNING" });
    }
    return this.#handle.getHeapStatistics();
  }

  getHeapSnapshot(options: Record<string, unknown> = {}): Promise<unknown> {
    if (options == null || typeof options !== "object" || Array.isArray(options)) {
      throw argumentError("options", "of type object. Received " + received(options));
    }
    for (const key of ["exposeInternals", "exposeNumericValues"]) {
      const value = options[key];
      if (value !== undefined && typeof value !== "boolean") {
        throw argumentError("options." + key, "of type boolean. Received " + received(value));
      }
    }
    return this.#snapshot();
  }

  async #snapshot(): Promise<unknown> {
    const stopped = () => Object.assign(new Error("Worker instance not running"), { code: "ERR_WORKER_NOT_RUNNING" });
    if (this.#exited) throw stopped();
    const fs = require("node:fs");
    const path = require("node:path");
    const os = require("node:os");
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-worker-heap-"));
    try {
      const filename = await this.#handle.getHeapSnapshot(path.join(dir, "heap.heapsnapshot"));
      // The resolved stream must support an immediate read. Drop the temporary
      // file even if the consumer never reads or closes the stream.
      const data = await fs.promises.readFile(filename);
      const stream = new (require("node:stream").Readable)({ read() {} });
      stream.push(data);
      stream.push(null);
      return stream;
    } catch (error) {
      if (this.#exited || /^worker (is not running|exited during heap snapshot)$/.test((error as Error)?.message)) {
        throw stopped();
      }
      throw error;
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  }

  async [Symbol.asyncDispose]() {
    await this.terminate();
  }

  terminate(callback?: (err: null, code: number) => void): Promise<number | undefined> {
    if (typeof callback === "function") {
      process.emitWarning(
        "Passing a callback to worker.terminate() is deprecated. It returns a Promise instead.",
        "DeprecationWarning",
        "DEP0132"
      );
      if (!this.#exited) this.once("exit", (code: number) => callback(null, code));
    }
    if (this.#exited) return Promise.resolve(undefined);
    const exited = new Promise<number>((resolve) => this.once("exit", resolve));
    this.ref();
    this.#handle.terminate();
    return exited;
  }

  ref(): this {
    if (!this.#exited) {
      this.#handle.ref();
      this.#messages.ref();
    }
    return this;
  }

  unref(): this {
    this.#handle.unref();
    this.#messages.unref();
    return this;
  }
}

export const MessageChannel = new Proxy(
  class MessageChannel {
    port1: MessagePort;
    port2: MessagePort;
    constructor() {
      const [id1, id2] = globalThis.__lexePortCreatePair!();
      this.port1 = new MessagePort(id1, portToken);
      this.port2 = new MessagePort(id2, portToken);
    }
  },
  {
    apply() {
      throw Object.assign(new TypeError("Constructor MessageChannel requires 'new'"), {
        code: "ERR_CONSTRUCT_CALL_REQUIRED",
      });
    },
  }
);
Object.defineProperty(MessageChannel.prototype, "constructor", { value: MessageChannel });
export type MessageChannel = InstanceType<typeof MessageChannel>;

export const BroadcastChannel = globalThis.BroadcastChannel;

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

const vmPortFactoryScript = `(function(bridge, cloneError) {
  const { portId, registerPort, postMessage, attach, close, loopRef, registerRealm, reportListenerError } = bridge;
  class MessagePort {
    #id;
    #loopRef;
    constructor(id) {
      this.#id = id;
      this._onmessage = undefined;
      this.onmessageerror = null;
      this._listeners = new Map();
      this._onceWrappers = new WeakMap();
      this._closed = false;
      this._detached = false;
      this._started = false;
      this._attached = false;
      this._explicitUnref = false;
      this.#loopRef = loopRef();
      registerPort(this, {
        id,
        detach(checkOnly = false) {
          if (this._closed || this._detached) return true;
          if (checkOnly) return false;
          this._detached = true;
          this._closed = true;
          this.#loopRef.unref();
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
      if (!this._explicitUnref) this.#loopRef.ref();
      attach(this.#id, (data, closed, ports, remaining, failed) => {
        if (closed) return this.close();
        if (this._closed || this._detached) return;
        this._dispatch(data, ports, failed ? "messageerror" : "message");
      });
    }
    _dispatch(data, ports, type) {
      if (this._closed || this._detached) return;
      const handler = type === "message" ? this._onmessage : this.onmessageerror;
      if (typeof handler === "function") {
        try { handler.call(this, { type, data, ports }); } catch (error) { reportListenerError(error); }
      }
      const set = this._listeners.get(type);
      if (set) {
        for (const fn of [...set]) {
          try { fn(data); } catch (error) { reportListenerError(error); }
        }
      }
      const evSet = this._listeners.get("__event__" + type);
      if (evSet) {
        for (const fn of [...evSet]) {
          try { fn({ type, data, ports, target: this, currentTarget: this }); } catch (error) { reportListenerError(error); }
        }
      }
    }
    postMessage(value, transfer) {
      try {
        postMessage(this._closed || this._detached ? 0 : this.#id, value, transfer, this);
      } catch (err) {
        throw cloneError(err.message);
      }
    }
    start() { this._started = true; this._attach(); }
    close() {
      if (this._closed) return;
      this._closed = true;
      this.#loopRef.unref();
      close(this.#id);
      const set = this._listeners.get("close");
      if (set) {
        for (const fn of [...set]) {
          try { fn(); } catch (error) { reportListenerError(error); }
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
    ref() { this._explicitUnref = false; if (!this._closed && !this._detached) this.#loopRef.ref(); return this; }
    unref() { this._explicitUnref = true; this.#loopRef.unref(); return this; }
  }
  registerRealm(globalThis, id => new MessagePort(id));
  return new MessagePort(portId);
})`;

export function moveMessagePortToContext(port: unknown, contextifiedSandbox: unknown): unknown {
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
    throw Object.assign(new Error("Cannot send data on closed MessagePort"), {
      code: "ERR_CLOSED_MESSAGE_PORT",
    });
  }
  // A rejected context must leave ownership and pending messages intact.
  const moved = globalThis.__lexeVmMovePort(contextifiedSandbox, vmPortFactoryScript, {
    portId,
    registerPort,
    postMessage: (id: number, value: unknown, transfer?: unknown[], source?: object) =>
      globalThis.__lexePortSend?.(id, value, transferOptions(transfer), source),
    // Invoke the native callback directly in the sandbox. Going through a
    // host JS closure here deserializes objects into the wrong realm.
    attach: globalThis.__lexePortAttach,
    registerRealm: realmPorts.set.bind(realmPorts),
    close: (id: number) => globalThis.__lexePortClose?.(id),
    loopRef: () =>
      typeof globalThis.__lexeCreateLoopRefController === "function"
        ? globalThis.__lexeCreateLoopRefController()
        : { ref() {}, unref() {} },
    reportListenerError,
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
    await globalThis.__lexeWorkerPostToThread(targetThreadId, value, transferOptions(transferList), timeout);
  } catch (err) {
    if (err && typeof err === "object" && "code" in err && String(err.code).startsWith("ERR_WORKER_MESSAGING_")) {
      throw err;
    }
    throw toDataCloneError(err);
  }
}

export function receiveMessageOnPort(port: unknown): { message: unknown } | undefined {
  if (port instanceof BroadcastChannel) return globalThis.__lexeReceiveBroadcast(port);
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
