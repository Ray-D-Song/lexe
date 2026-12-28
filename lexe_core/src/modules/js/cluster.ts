// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
import childProcess from "node:child_process";
import { EventEmitter } from "node:events";
import net from "node:net";
import dgram from "node:dgram";
import http from "node:http";
import path from "node:path";

export const SCHED_NONE = 1;
export const SCHED_RR = 2;

const envPolicy = process.env.NODE_CLUSTER_SCHED_POLICY;
export const schedulingPolicy =
  envPolicy === "none" || (envPolicy !== "rr" && process.platform === "win32") ? SCHED_NONE : SCHED_RR;

const workerId = Object.hasOwn(process.env, "NODE_UNIQUE_ID") ? process.env.NODE_UNIQUE_ID : undefined;
export const isWorker = !!workerId;
export const isMaster = !isWorker;
export const isPrimary = isMaster;
if (isWorker) delete process.env.NODE_UNIQUE_ID;

const cluster = new EventEmitter() as any;
const command = "NODE_CLUSTER";
const tlsSessions = Symbol.for("lexe.cluster.tls");
const ipcHandle = Symbol.for("lexe.ipc.handle");
export const workers: Record<number, ClusterWorker> = {};
export const settings: Record<string, any> = {};
let ids = 0;
let initialized = false;
let activePolicy = schedulingPolicy;
const disconnectResolvers: Array<() => void> = [];

function control(target: any, act: string, data: Record<string, unknown> = {}, handle?: any) {
  if (target.connected) target.send({ cmd: command, act, ...data }, handle);
}

class ClusterWorker extends EventEmitter {
  id: number;
  state: string;
  process: any;
  exitedAfterDisconnect: boolean | undefined;

  constructor(options: any = {}) {
    super();
    this.id = Number(options.id || 0);
    this.state = options.state || "none";
    this.process = options.process;
    this.exitedAfterDisconnect = undefined;
    if (this.process) {
      this.process.on("error", (err: any) => this.emit("error", err));
      this.process.on("message", (msg: unknown, handle: unknown) => {
        this.emit("message", msg, handle);
        if (isPrimary) cluster.emit("message", this, msg, handle);
      });
    }
  }

  send(...args: any[]) {
    return this.process.send(...args);
  }

  kill(signal = "SIGTERM") {
    return this.destroy(signal);
  }

  destroy(signal = "SIGTERM") {
    if (isWorker) {
      if (!process.connected) process.exit(0);
      this.once("disconnect", () => process.exit(0));
      return this.disconnect();
    }
    if (!this.isDead()) {
      this.process.kill(signal);
    }
    return this;
  }

  disconnect() {
    if (this.isConnected() && !this.exitedAfterDisconnect) {
      this.exitedAfterDisconnect = true;
      // A worker asks the primary to record a voluntary disconnect first.
      // Only the reply starts closing servers and the IPC pipe.
      control(this.process, isPrimary ? "disconnect" : "exitedAfterDisconnect");
      if (isPrimary) removeWorker(this);
    }
    return this;
  }

  isConnected() {
    return Boolean(this.process?.connected);
  }

  isDead() {
    return this.process?.exitCode != null || this.process?.signalCode != null;
  }
}

// Worker remains callable with or without new, including Worker.call({}).
export function Worker(options?: any): ClusterWorker {
  return new ClusterWorker(options);
}
Worker.prototype = ClusterWorker.prototype;
for (const method of ["destroy", "disconnect", "isConnected", "isDead", "kill", "send"]) {
  Object.defineProperty(Worker.prototype, method, { enumerable: true });
}
Object.defineProperty(Worker.prototype, "constructor", { value: Worker, configurable: true, writable: true });

export function setupPrimary(options?: Record<string, any>) {
  if (!isPrimary) throw new Error("cluster.setupPrimary() requires a primary process");
  const next = {
    args: process.argv.slice(2),
    exec: process.argv[1],
    execArgv: process.execArgv,
    silent: false,
    ...settings,
    ...options,
  };
  Object.assign(settings, next);
  if (!initialized) activePolicy = cluster.schedulingPolicy;
  initialized = true;
  process.nextTick(() => cluster.emit("setup", next));
}
export const setupMaster = setupPrimary;

// Each worker can listen on port zero more than once. Corresponding
// requests in other workers must select the same kernel socket.
type Binding = {
  server: any;
  clients: Map<number, number>;
  sessions?: () => { fd: number; close(): void };
  ready: boolean;
  rotation?: {
    available: Set<number>;
    assigned: Map<number, any>;
    pending: any[];
  };
};
const bindings = new Map<string, Binding>();

function releaseBinding(w: ClusterWorker, key: string) {
  const entry = bindings.get(key);
  if (!entry?.clients.delete(w.id)) return;
  const rotation = entry.rotation;
  if (rotation) {
    rotation.available.delete(w.id);
    const pending = rotation.assigned.get(w.id);
    rotation.assigned.delete(w.id);
    if (pending) pending[Symbol.for("lexe.ipc.release")]();
  }
  if (entry.clients.size) return;
  if (rotation) for (const socket of rotation.pending.splice(0)) socket.destroy();
  bindings.delete(key);
  entry.server.close();
}

// An accepted socket remains paused in the primary until a worker has
// adopted it. A busy worker gets no further connections until its ack.
function dispatch(key: string, entry: Binding) {
  const rotation = entry.rotation;
  if (!rotation) return;
  while (rotation.available.size && rotation.pending.length) {
    const id = rotation.available.values().next().value!;
    rotation.available.delete(id);
    if (!workers[id]?.isConnected()) continue;
    const socket = rotation.pending.shift();
    const fd = socket[ipcHandle]()[1];
    if (fd == null || fd < 0) continue;
    rotation.assigned.set(id, socket);
    control(workers[id].process, "newconn", { key, seq: entry.clients.get(id) }, { [ipcHandle]: () => ["lease", fd] });
  }
}

function acceptReply(w: ClusterWorker, msg: any) {
  const entry = bindings.get(msg.key);
  const rotation = entry?.rotation;
  if (!entry || !rotation || entry.clients.get(w.id) !== msg.seq) return;
  const socket = rotation.assigned.get(w.id);
  if (socket) {
    rotation.assigned.delete(w.id);
    if (msg.accepted) socket[Symbol.for("lexe.ipc.release")]();
    else rotation.pending.unshift(socket);
  }
  if (msg.accepted || !socket) rotation.available.add(w.id);
  dispatch(msg.key, entry);
}

function sendLease(w: ClusterWorker, entry: Binding, seq: number) {
  if (entry.sessions) {
    const channel = entry.sessions();
    try {
      control(w.process, "sessionStore", { seq }, { [ipcHandle]: () => ["lease", channel.fd] });
    } finally {
      channel.close();
    }
  }
  const fd = entry.server[ipcHandle]()[1];
  control(w.process, "server", { seq, roundRobin: !!entry.rotation }, { [ipcHandle]: () => ["lease", fd] });
}

function queryServer(w: ClusterWorker, msg: any) {
  const { key, seq, options } = msg;
  let entry = bindings.get(key);
  if (entry) {
    entry.clients.set(w.id, seq);
    if (entry.ready) sendLease(w, entry, seq);
    return;
  }
  const udp = options.type === "udp4" || options.type === "udp6";
  const roundRobin = !udp && activePolicy === SCHED_RR;
  const server: any = udp ? dgram.createSocket(options) : net.createServer({ pauseOnConnect: roundRobin });
  const binding: Binding = { server, clients: new Map([[w.id, seq]]), ready: false };
  if (msg.tlsSessions) binding.sessions = require("node:tls").Server[tlsSessions]?.();
  if (roundRobin) {
    binding.rotation = { available: new Set(), assigned: new Map(), pending: [] };
    server.on("connection", (socket: any) => {
      if (bindings.get(key) !== binding) return socket.destroy();
      binding.rotation!.pending.push(socket);
      dispatch(key, binding);
    });
  }
  bindings.set(key, binding);
  const error = (err: any) => {
    if (bindings.get(key) !== binding) return;
    bindings.delete(key);
    for (const [id, seq] of binding.clients) {
      if (workers[id])
        control(workers[id].process, "server", {
          seq,
          error: {
            code: err.code,
            errno: err.errno,
            message: err.message,
            syscall: err.syscall,
            address: err.address,
            port: err.port,
          },
        });
    }
  };
  server.once("error", error);
  server.once("listening", () => {
    if (bindings.get(key) !== binding) return;
    binding.ready = true;
    for (const [id, seq] of binding.clients) {
      if (workers[id]) sendLease(workers[id], binding, seq);
    }
  });
  try {
    // Only the selected side may poll a given listener.
    if (udp) {
      server._clusterPassive = true;
      server.bind({ ...options, exclusive: true });
    } else {
      if (options.path && options.path[0] !== "\0") {
        const relative = path.relative(process.cwd(), options.path);
        if (relative && relative.length < options.path.length) options.path = relative;
      }
      server.listen({ ...options, exclusive: true, _clusterPassive: !roundRobin });
    }
  } catch (err) {
    error(err);
  }
}

function primaryMessage(w: ClusterWorker, msg: any) {
  if (msg.cmd !== command) return;
  switch (msg.act) {
    case "online":
      w.state = "online";
      w.emit("online");
      cluster.emit("online", w);
      break;
    case "listening": {
      if (msg.key != null) acceptReply(w, msg);
      w.state = "listening";
      const address = { ...msg.address, fd: msg.address.fd };
      w.emit("listening", address);
      cluster.emit("listening", w, address);
      break;
    }
    case "queryServer":
      if (workers[w.id]) queryServer(w, msg);
      break;
    case "accepted":
      acceptReply(w, msg);
      break;
    case "close":
      releaseBinding(w, msg.key);
      break;
    case "exitedAfterDisconnect":
      w.exitedAfterDisconnect = true;
      control(w.process, "disconnect");
      break;
  }
}

function disconnected(w: ClusterWorker) {
  if (w.state === "disconnected" || w.state === "dead") return;
  w.state = "disconnected";
  w.exitedAfterDisconnect ??= false;
  removeWorker(w);
  w.emit("disconnect");
  cluster.emit("disconnect", w);
}

function removeWorker(w: ClusterWorker) {
  if (!workers[w.id]) return;
  for (const key of bindings.keys()) releaseBinding(w, key);
  delete workers[w.id];
  if (!Object.keys(workers).length) {
    for (const cb of disconnectResolvers.splice(0)) process.nextTick(cb);
  }
}

let debugPortOffset = 0;
function workerInspectPort(): number | undefined {
  const args: string[] = settings.execArgv;
  const enabled = args.some(arg => /^--(?:inspect(?:-port|-brk)?|debug-port)(?:=|$)/.test(arg));
  if (settings.inspectPort !== null && !enabled) return undefined;
  let port = settings.inspectPort;
  if (typeof port === "function") port = port();
  else if (port === undefined) {
    port = process.debugPort + ++debugPortOffset;
    if (port > 65535) port = 1024 + (port - 65536) % (65536 - 1024);
  }
  if ((typeof port !== "number" && typeof port !== "string") ||
      String(port).trim() === "" || !Number.isInteger(+port) || +port < 0 || +port > 65535) {
    throw Object.assign(new RangeError(`Port should be >= 0 and < 65536. Received ${String(port)}.`),
      { code: "ERR_SOCKET_BAD_PORT" });
  }
  return Number(port);
}

export function fork(env?: Record<string, string>): ClusterWorker {
  if (!isPrimary) throw new Error("cluster.fork() requires a primary process");
  if (!initialized) setupPrimary();
  const id = ++ids;
  const opts: any = {
    env: { ...process.env, ...settings.env, ...env, NODE_UNIQUE_ID: String(id) },
    silent: Boolean(settings.silent),
    execArgv: settings.execArgv,
    [Symbol.for("lexe.cluster.inspectPort")]: workerInspectPort(),
  };
  for (const key of ["cwd", "stdio", "serialization", "uid", "gid", "windowsHide"]) {
    if (settings[key] !== undefined) opts[key] = settings[key];
  }
  const child = childProcess.fork(settings.exec, settings.args ?? [], opts);
  const w = new ClusterWorker({ id, process: child });
  workers[id] = w;
  child.on("internalMessage" as any, (msg: any) => primaryMessage(w, msg));
  child.once("disconnect", () => disconnected(w));
  child.once("exit", (code, signal) => {
    disconnected(w);
    w.state = "dead";
    w.emit("exit", code, signal);
    cluster.emit("exit", w, code, signal);
  });
  process.nextTick(() => cluster.emit("fork", w));
  return w;
}

export function disconnect(callback?: () => void) {
  const active = Object.values(workers);
  if (typeof callback === "function") {
    if (!active.length) process.nextTick(callback);
    else disconnectResolvers.push(callback);
  }
  for (const w of active) w.disconnect();
}

type Pending = { key: string; server: any; reply: (error: any, handle?: any) => void };
const pending = new Map<number, Pending>();
const servers = new Set<any>();
const receivers = new Map<string, { server: any; seq: number }>();
const registrations = new WeakMap<any, { key: string; seq: number }>();
const draining = new WeakSet<any>();
const indices = new Map<string, Set<number>>();
let sequence = 0;
let closing = false;

function getServer(server: any, options: any, reply: Pending["reply"]) {
  const base = JSON.stringify([options.type, options.host || options.address, options.port, options.fd, options.path]);
  let used = indices.get(base);
  if (!used) indices.set(base, (used = new Set()));
  let index = 0;
  while (used.has(index)) index++;
  used.add(index);
  const key = base + ":" + index;
  const seq = sequence++;
  registrations.set(server, { key, seq });
  const release = () => {
    if (!used.delete(index)) return;
    if (used.size === 0) indices.delete(base);
    registrations.delete(server);
    receivers.delete(key);
    control(process, "close", { key });
  };
  server.once("close", release);
  pending.set(seq, {
    key,
    server,
    reply(error, lease) {
      if (error || !servers.has(server)) {
        server.removeListener("close", release);
        release();
      }
      if (!error && servers.has(server) && lease.roundRobin) receivers.set(key, { server, seq });
      reply(error, lease);
    },
  });
  control(process, "queryServer", { key, seq, options, tlsSessions: !!server[tlsSessions] });
}

function shutdown() {
  if (closing) return;
  closing = true;
  worker!.exitedAfterDisconnect = true;
  const active = [...servers.keys()];
  function finish() {
    if (process.connected) process.disconnect!();
  }
  let left = active.length;
  if (!left) return finish();
  for (const server of active) {
    server.once("close", () => {
      if (--left === 0) finish();
    });
    if (!draining.has(server)) server.close();
  }
}

// Resolve accepts/binds through the primary but let the native server own
// the duplicated descriptor, stream lifetime and close notifications.
function installBinding(proto: any, udp = false) {
  const method = udp ? "bind" : "listen";
  const open = proto[method];
  const close = proto.close;
  const opening = new WeakSet();
  proto[method] = function (...args: any[]) {
    if (opening.has(this)) {
      const err = udp
        ? ["ERR_SOCKET_ALREADY_BOUND", "Socket is already bound"]
        : ["ERR_SERVER_ALREADY_LISTEN", "Listen method has been called more than once without closing."];
      throw Object.assign(new Error(err[1]), { code: err[0] });
    }
    if (servers.has(this) || !process.connected) return open.apply(this, args);
    const cb = typeof args.at(-1) === "function" ? args.pop() : undefined;
    const first = args[0];
    const opts: any =
      first && typeof first === "object"
        ? { ...first }
        : !udp && typeof first === "string" && !(Number(first) >= 0)
          ? { path: first }
          : { port: Number(first ?? 0) };
    if (typeof args[1] === "string") opts[udp ? "address" : "host"] = args[1];
    if (!udp) {
      const backlog = typeof args[1] === "number" ? args[1] : args[2];
      if (backlog !== undefined) opts.backlog = backlog;
    } else {
      Object.assign(opts, this[Symbol.for("lexe.cluster.options")]());
      opts.type = this.type;
      opts.address ??= opts.type === "udp6" ? "::" : "0.0.0.0";
    }
    const server = this;
    const remove = () => {
      servers.delete(server);
      server.removeListener("listening", listening);
      server.removeListener("close", remove);
    };
    function listening() {
      const info = server.address();
      if (!info) return;
      const address = {
        address: info.address ?? info,
        addressType: udp ? opts.type : info.family === "IPv6" ? 6 : info.family === "IPv4" ? 4 : -1,
        port: info.port ?? -1,
        fd: opts.fd,
      };
      control(process, "listening", { address, ...registrations.get(server) });
    }
    server.once("listening", listening);
    server.once("close", remove);
    servers.add(server);
    draining.delete(server);
    const start = (options: any) => {
      opening.delete(server);
      try {
        if (cb) return open.call(server, options, cb);
        return open.call(server, options);
      } catch (err) {
        remove();
        throw err;
      }
    };
    if (opts.exclusive || opts.reusePort || (opts.path && proto !== net.Server.prototype)) return start(opts);
    opening.add(server);
    const query: any = {};
    if (opts.path) query.path = opts.path[0] === "\0" ? opts.path : path.resolve(opts.path);
    for (const key of ["host", "address", "fd", "type", "port", "backlog", "ipv6Only", "reuseAddr"]) {
      if (opts[key] != null) query[key] = opts[key];
    }
    cluster._getServer(server, query, (error: any, handle: any) => {
      if (!opening.has(server)) return handle?.close();
      if (error) {
        opening.delete(server);
        remove();
        const err =
          typeof error === "object"
            ? Object.assign(new Error(error.message), error)
            : Object.assign(new Error("bind UNKNOWN " + opts.address), {
                code: "UNKNOWN",
                errno: error,
                syscall: "bind",
              });
        server.emit("error", err);
        return;
      }
      try {
        start({
          fd: handle.fd,
          exclusive: true,
          _clusterPassive: !!handle.roundRobin,
          ...(opts.path ? { path: opts.path } : {}),
        });
      } finally {
        handle.close();
      }
    });
    return this;
  };
  proto.close = function (...args: any[]) {
    draining.add(this);
    if (opening.delete(this)) servers.delete(this);
    return close.apply(this, args);
  };
}

let worker: ClusterWorker | undefined;
if (isWorker) {
  worker = new ClusterWorker({ id: workerId, process, state: "online" });
  cluster._getServer = getServer;
  installBinding(net.Server.prototype);
  installBinding(http.Server.prototype);
  installBinding(dgram.Socket.prototype, true);
  process.on("internalMessage" as any, (msg: any, handle: any) => {
    if (msg.cmd !== command) return;
    if (msg.act === "disconnect") shutdown();
    if (msg.act === "newconn") {
      const { key, seq } = msg;
      const entry = receivers.get(key);
      let accepted = false;
      try {
        if (entry && entry.seq === seq && !draining.has(entry.server)) {
          accepted = entry.server._acceptCluster(handle.fd);
        }
      } finally {
        handle.close();
        control(process, "accepted", { key, seq, accepted });
      }
    }
    if (msg.act === "sessionStore") {
      const request = pending.get(msg.seq);
      try {
        if (request && handle && servers.has(request.server)) request.server[tlsSessions]?.(handle.fd);
      } finally {
        handle?.close();
      }
    }
    if (msg.act === "server") {
      const request = pending.get(msg.seq);
      if (!request) return handle?.close();
      pending.delete(msg.seq);
      if (handle) handle.roundRobin = msg.roundRobin;
      request.reply(msg.error || 0, handle);
    }
  });
  process.once("disconnect", () => {
    worker!.state = "disconnected";
    worker!.emit("disconnect");
    if (!worker!.exitedAfterDisconnect) process.exit(0);
  });
  control(process, "online");
}

Object.assign(cluster, { isWorker, isMaster, isPrimary, Worker });
if (worker) cluster.worker = worker;
else Object.assign(cluster, {
  workers,
  settings,
  SCHED_NONE,
  SCHED_RR,
  schedulingPolicy,
  setupPrimary,
  setupMaster,
  fork,
  disconnect,
});
export default cluster;
