// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
import childProcess from "node:child_process";
import { EventEmitter } from "node:events";
import path from "node:path";

export const SCHED_NONE = 1;
export const SCHED_RR = 2;

const envPolicy = process.env.NODE_CLUSTER_SCHED_POLICY;
export let schedulingPolicy =
  envPolicy === "none"
    ? SCHED_NONE
    : envPolicy === "rr"
      ? SCHED_RR
      : process.platform === "win32"
        ? SCHED_NONE
        : SCHED_RR;

export const isWorker =
  "NODE_UNIQUE_ID" in process.env && String(process.env.NODE_UNIQUE_ID).length > 0;
export const isMaster = !isWorker;
export const isPrimary = isMaster;

export const workers: Record<number, any> = {};
export const settings: Record<string, any> = {};

let ids = 0;
let initialized = false;
let disconnectResolvers: Array<() => void> = [];

export class Worker extends EventEmitter {
  id: number;
  process: any;
  exitedAfterDisconnect: boolean | undefined;

  constructor(options?: { id?: number; process?: any }) {
    super();
    this.id = options?.id ? Number(options.id) : 0;
    this.process = options?.process ?? null;
    this.exitedAfterDisconnect = undefined;
  }

  send(message: unknown, sendHandle?: unknown, options?: unknown, callback?: unknown): boolean {
    if (typeof sendHandle === "function") {
      callback = sendHandle;
      sendHandle = undefined;
    } else if (typeof options === "function") {
      callback = options;
      options = undefined;
    }
    if (!this.process || typeof this.process.send !== "function") {
      if (typeof callback === "function") {
        queueMicrotask(() =>
          (callback as (err: Error) => void)(new Error("Worker IPC channel is not connected"))
        );
      }
      return false;
    }
    if (callback !== undefined) {
      return Boolean(this.process.send(message, sendHandle, options, callback));
    }
    if (options !== undefined) {
      return Boolean(this.process.send(message, sendHandle, options));
    }
    if (sendHandle !== undefined) {
      return Boolean(this.process.send(message, sendHandle));
    }
    return Boolean(this.process.send(message));
  }

  kill(signal = "SIGTERM"): void {
    this.destroy(signal);
  }

  destroy(signal = "SIGTERM"): void {
    this.exitedAfterDisconnect = true;
    if (!this.process) return;
    if (this.id === Number(process.env.NODE_UNIQUE_ID) && this.process === process) {
      if (typeof process.disconnect === "function" && process.connected) {
        process.disconnect();
      }
      process.exit(0);
      return;
    }
    if (typeof this.process.kill === "function") {
      this.process.kill(signal);
    }
  }

  disconnect(): this {
    this.exitedAfterDisconnect = true;
    if (!this.process) return this;
    if (this.id === Number(process.env.NODE_UNIQUE_ID) && this.process === process) {
      if (typeof process.disconnect === "function" && process.connected) {
        process.disconnect();
      }
      return this;
    }
    if (typeof this.process.disconnect === "function" && this.process.connected) {
      this.process.disconnect();
    } else if (typeof this.process.kill === "function") {
      this.process.kill("SIGTERM");
    }
    return this;
  }

  isConnected(): boolean {
    return Boolean(this.process?.connected);
  }

  isDead(): boolean {
    if (!this.process) return false;
    return this.process.exitCode !== null && this.process.exitCode !== undefined
      ? true
      : this.process.signalCode !== null && this.process.signalCode !== undefined;
  }
}

const cluster = new EventEmitter() as any;

function checkDisconnectComplete(): void {
  if (Object.keys(workers).length === 0 && disconnectResolvers.length > 0) {
    const callbacks = disconnectResolvers;
    disconnectResolvers = [];
    for (const cb of callbacks) {
      cb();
    }
  }
}

export function setupPrimary(options?: Record<string, any>): void {
  if (!isPrimary) {
    throw new Error("cluster.setupPrimary() can only be called from the primary process");
  }
  initialized = true;
  const next = options ? { ...options } : {};
  const merged = {
    args: process.argv.slice(2),
    exec: process.argv[1],
    execArgv: Array.isArray(process.execArgv) ? [...process.execArgv] : [],
    silent: false,
    ...settings,
    ...next,
  };
  if (merged.schedulingPolicy === SCHED_NONE || merged.schedulingPolicy === SCHED_RR) {
    schedulingPolicy = merged.schedulingPolicy;
  }
  if (merged.exec && typeof merged.exec === "string") {
    merged.exec = path.resolve(merged.exec);
  }
  for (const key of Object.keys(settings)) {
    delete settings[key];
  }
  Object.assign(settings, merged);
  cluster.emit("setup", settings);
}

export const setupMaster = setupPrimary;

export function fork(env?: Record<string, string>): Worker {
  if (!isPrimary) {
    throw new Error("cluster.fork() can only be called from the primary process");
  }
  if (!initialized) {
    setupPrimary();
  }
  const exec = settings.exec;
  if (!exec || typeof exec !== "string") {
    const err = new Error(
      "cluster.fork() requires a worker entrypoint script (set settings.exec via cluster.setupPrimary())"
    ) as Error & { code?: string };
    err.code = "ERR_MISSING_ARGS";
    throw err;
  }
  if (typeof (childProcess as any).fork !== "function") {
    const err = new Error(
      "cluster.fork() is not supported on this platform because child_process.fork is unavailable"
    ) as Error & { code?: string };
    err.code = "ERR_NOT_IMPLEMENTED";
    throw err;
  }

  const id = ++ids;
  const workerEnv: Record<string, string | undefined> = {
    ...process.env,
    ...(settings.env ?? {}),
    ...(env ?? {}),
    NODE_UNIQUE_ID: String(id),
  };

  const forkOpts: Record<string, any> = {
    env: workerEnv,
    silent: Boolean(settings.silent),
    execArgv: settings.execArgv,
  };
  if (settings.cwd !== undefined) forkOpts.cwd = settings.cwd;
  if (settings.stdio !== undefined) forkOpts.stdio = settings.stdio;
  if (settings.serialization !== undefined) forkOpts.serialization = settings.serialization;
  if (settings.uid !== undefined) forkOpts.uid = settings.uid;
  if (settings.gid !== undefined) forkOpts.gid = settings.gid;

  const workerProcess = (childProcess as any).fork(exec, settings.args ?? [], forkOpts);
  const worker = new Worker({ id, process: workerProcess });
  workers[id] = worker;

  workerProcess.once("spawn", () => {
    worker.emit("online");
    cluster.emit("online", worker);
  });

  workerProcess.on("message", (message: unknown, handle: unknown) => {
    worker.emit("message", message, handle);
    cluster.emit("message", worker, message, handle);
  });

  workerProcess.on("disconnect", () => {
    worker.emit("disconnect");
    cluster.emit("disconnect", worker);
  });

  workerProcess.once("error", (err: Error) => {
    worker.emit("error", err);
  });

  workerProcess.once("exit", (code: number | null, signal: string | null) => {
    delete workers[id];
    worker.emit("exit", code, signal);
    cluster.emit("exit", worker, code, signal);
    checkDisconnectComplete();
  });

  cluster.emit("fork", worker);
  return worker;
}

export function disconnect(callback?: () => void): void {
  if (!isPrimary) {
    throw new Error("cluster.disconnect() can only be called from the primary process");
  }
  const activeWorkers = Object.values(workers);
  if (activeWorkers.length === 0) {
    if (typeof callback === "function") {
      queueMicrotask(callback);
    }
    return;
  }
  if (typeof callback === "function") {
    disconnectResolvers.push(callback);
  }
  for (const w of activeWorkers) {
    w.disconnect();
  }
  checkDisconnectComplete();
}

export let worker: Worker | undefined = undefined;
if (isWorker) {
  const selfWorker = new Worker({
    id: Number(process.env.NODE_UNIQUE_ID),
    process,
  });
  worker = selfWorker;
  process.on("message", (message: unknown, handle: unknown) => {
    selfWorker.emit("message", message, handle);
  });
  process.on("disconnect", () => {
    selfWorker.emit("disconnect");
  });
}

cluster.isWorker = isWorker;
cluster.isMaster = isMaster;
cluster.isPrimary = isPrimary;
cluster.Worker = Worker;
cluster.workers = workers;
cluster.settings = settings;
cluster.SCHED_NONE = SCHED_NONE;
cluster.SCHED_RR = SCHED_RR;
Object.defineProperty(cluster, "schedulingPolicy", {
  enumerable: true,
  configurable: true,
  get() {
    return schedulingPolicy;
  },
  set(val: number) {
    schedulingPolicy = val;
  },
});
cluster.setupPrimary = setupPrimary;
cluster.setupMaster = setupMaster;
cluster.fork = fork;
cluster.disconnect = disconnect;
if (worker !== undefined) {
  cluster.worker = worker;
}

export default cluster;
