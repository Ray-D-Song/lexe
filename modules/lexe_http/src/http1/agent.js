// SPDX-License-Identifier: Apache-2.0
const pool = Symbol("pool");
const opening = Symbol("creating");
const queuedOptions = new WeakMap();
const assigned = Symbol("assigned");
function Agent(opts) {
  if (!(this instanceof Agent)) return new Agent(opts);
  EventEmitter.call(this);
  this.options = { ...opts, path: null };
  this.options.noDelay ??= true;
  this.protocol = "http:";
  this.defaultPort = 80;
  this.keepAlive = !!opts?.keepAlive;
  this.keepAliveMsecs = opts?.keepAliveMsecs ?? 1000;
  this.maxSockets = opts?.maxSockets || Agent.defaultMaxSockets;
  this.maxFreeSockets = opts?.maxFreeSockets ?? 256;
  this.maxTotalSockets = opts?.maxTotalSockets ?? Infinity;
  this.scheduling = opts?.scheduling ?? "lifo";
  validateNumber(this.maxTotalSockets, "maxTotalSockets", 1, Infinity);
  if (this.scheduling !== "fifo" && this.scheduling !== "lifo")
    throw coded(
      TypeError,
      "ERR_INVALID_ARG_VALUE",
      "The argument 'scheduling' must be one of: 'fifo', 'lifo'. Received '" + this.scheduling + "'"
    );
  this.totalSocketCount = 0;
  this.sockets = Object.create(null);
  this.freeSockets = Object.create(null);
  this.requests = Object.create(null);
  this[opening] = new Map();
  this.on("free", releaseSocket);
}
inherit(Agent, EventEmitter);
Agent.defaultMaxSockets = Infinity;
Agent.prototype.getName = function (options = {}) {
  let name = (options.host || "localhost") + ":" + (options.port || "") + ":" + (options.localAddress || "");
  if (options.family === 4 || options.family === 6) name += ":" + options.family;
  if (options.socketPath) name += ":" + options.socketPath;
  return name;
};
Agent.prototype.createConnection = function (options, cb) {
  return net.createConnection(options, cb);
};

function removeEntry(table, key, value) {
  const list = table[key];
  const index = list?.indexOf(value) ?? -1;
  if (index < 0) return false;
  list.splice(index, 1);
  if (!list.length) delete table[key];
  return true;
}
function wakeQueued(agent) {
  for (const key of Object.keys(agent.requests)) {
    const first = agent.requests[key]?.[0];
    if (first && startSocket(agent, first, key)) return;
  }
}
function discardIdle() {
  if (!this._httpMessage) this.destroy();
}
function forgetSocket() {
  const owner = this[pool];
  if (!owner) return;
  const { agent, key } = owner;
  delete this[pool];
  this.removeListener("close", forgetSocket);
  this.removeListener("agentRemove", forgetSocket);
  this.removeListener("timeout", discardIdle);
  this.removeListener("error", discardIdle);
  this.removeListener("free", makeFree);
  removeEntry(agent.sockets, key, this);
  removeEntry(agent.freeSockets, key, this);
  agent.totalSocketCount--;
  wakeQueued(agent);
}
function makeFree() {
  const owner = this[pool];
  if (owner) owner.agent.emit("free", this, owner.options);
}
function releaseSocket(socket) {
  const owner = socket[pool];
  if (!owner || owner.agent !== this) return;
  if (owner.waiter) {
    const req = owner.waiter;
    delete owner.waiter;
    req.onSocket(socket);
    return;
  }
  const key = owner.key;
  const waiting = this.requests[key]?.[0];
  if (
    owner.private ||
    !socket.writable ||
    socket.destroyed ||
    (!waiting &&
      (!this.keepAlive ||
        (this.freeSockets[key]?.length || 0) >= this.maxFreeSockets ||
        this.totalSocketCount > this.maxTotalSockets ||
        !this.keepSocketAlive(socket)))
  ) {
    socket.destroy();
    return;
  }
  removeEntry(this.sockets, key, socket);
  (this.freeSockets[key] ??= []).push(socket);
  socket.once("error", discardIdle);
  if (waiting) startSocket(this, waiting, key);
  else wakeQueued(this);
}
Agent.prototype.keepSocketAlive = function (socket) {
  socket.setKeepAlive?.(true, this.keepAliveMsecs);
  socket.unref?.();
  socket.setTimeout?.(this.options.timeout || 0);
  return true;
};
Agent.prototype.reuseSocket = function (socket, req) {
  socket.removeListener("error", discardIdle);
  socket.ref?.();
  req.reusedSocket = true;
};
Agent.prototype.removeSocket = function (socket) {
  forgetSocket.call(socket);
};
Agent.prototype.destroy = function () {
  for (const table of [this.freeSockets, this.sockets]) {
    for (const list of Object.values(table)) for (const socket of list.slice()) socket.destroy();
  }
};
function connectWith(create, receiver, options, callback) {
  let done = false;
  function created(error, socket) {
    if (done) return;
    done = true;
    callback(error, socket);
  }
  const socket = create.call(receiver, options, created);
  if (socket) created(null, socket);
}
Agent.prototype.createSocket = function (req, options, callback) {
  if (this.keepAlive) {
    options.keepAlive = true;
    options.keepAliveInitialDelay = this.keepAliveMsecs;
  }
  connectWith(this.createConnection, this, options, callback);
};
function startSocket(agent, req, key, options = queuedOptions.get(req)) {
  if (!options || req.destroyed) return;
  if ((agent.sockets[key]?.length || 0) + (agent[opening].get(key) || 0) >= agent.maxSockets) return;
  let socket;
  while (agent.freeSockets[key]?.length) {
    const free = agent.freeSockets[key];
    const candidate = free[agent.scheduling === "fifo" ? 0 : free.length - 1];
    removeEntry(agent.freeSockets, key, candidate);
    if (!candidate.destroyed && candidate.writable && !candidate.readableEnded) {
      socket = candidate;
      break;
    }
  }
  if (!socket && agent.totalSocketCount >= agent.maxTotalSockets) {
    // An idle connection to another origin cannot service the waiter.
    Object.values(agent.freeSockets)[0]?.[0]?.destroy();
    return;
  }
  const queued = removeEntry(agent.requests, key, req);
  if (queued) queuedOptions.delete(req);
  if (socket) {
    agent.reuseSocket(socket, req);
    (agent.sockets[key] ??= []).push(socket);
    req.onSocket(socket);
    return true;
  }

  agent.totalSocketCount++;
  agent[opening].set(key, (agent[opening].get(key) || 0) + 1);
  function ready(err, socket) {
    const n = agent[opening].get(key) - 1;
    if (n) agent[opening].set(key, n);
    else agent[opening].delete(key);
    if (err) {
      agent.totalSocketCount--;
      req.onSocket(null, err);
      wakeQueued(agent);
      return;
    }
    socket[pool] = { agent, options, key, private: req[isolated] };
    (agent.sockets[key] ??= []).push(socket);
    socket.once("close", forgetSocket);
    socket.once("agentRemove", forgetSocket);
    socket.on("timeout", discardIdle);
    socket.on("free", makeFree);
    if (queued) {
      // A replacement for a closed connection becomes available to
      // the queued request through the same free event as an idle one.
      socket[pool].waiter = req;
      socket.emit("free");
    } else req.onSocket(socket);
  }
  try {
    agent.createSocket(req, options, ready);
  } catch (err) {
    agent.totalSocketCount--;
    agent[opening].set(key, agent[opening].get(key) - 1);
    throw err;
  }
  return true;
}
Agent.prototype.addRequest = function (req, options, port, localAddress) {
  if (typeof options === "string") options = { host: options, port, localAddress };
  const opts = { ...this.options, ...options, path: options.socketPath };
  if (this.protocol === "https:") {
    if (opts.servername == null) {
      const authority = req.getHeader("host");
      let name = opts.host;
      if (typeof authority === "string" && authority) {
        name = authority.startsWith("[") ? authority.slice(1, authority.indexOf("]")) : authority.split(":", 1)[0];
      }
      opts.servername = name && !net.isIP(name) ? name : "";
    }
    req[isolated] = customTLS(opts);
  }
  const key = this[poolKey] ? this[poolKey](opts) : this.getName(opts);
  if (req[assigned]) return;
  req[assigned] = true;
  opts._agentKey = key;
  // The common path needs no queue entry. Adding and deleting a temporary
  // property here otherwise gives each request a private object shape.
  if (!startSocket(this, req, key, opts)) {
    queuedOptions.set(req, opts);
    (this.requests[key] ??= []).push(req);
  }
};
