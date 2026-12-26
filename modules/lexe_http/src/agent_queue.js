// Each agent owns its active requests, idle sockets and FIFO waiters. The
// transport is attached to the socket, and is closed by socket.destroy().
(function (http, assign, reusable) {
  const queues = new WeakMap();
  const idle = new WeakMap();
  const proto = http.Agent.prototype;
  const native = Symbol("native connection");
  const prepare = Symbol.for("lexe.http.prepare");
  const active = new WeakSet();
  const creating = new WeakMap();

  function remove(table, key, value) {
    const list = table[key];
    if (!list) return;
    const index = list.indexOf(value);
    if (index < 0) return;
    list.splice(index, 1);
    if (!list.length) delete table[key];
    return true;
  }

  function wakePending(agent, replacementKey) {
    const origins = queues.get(agent);
    if (!origins) return;
    // Only an origin's oldest waiter is eligible. Scanning every request on
    // each release would make a burst to a single busy server quadratic.
    for (const [key, waiters] of origins) {
      for (const next of waiters) {
        if (!next(key === replacementKey)) break;
        replacementKey = undefined;
      }
    }
  }

  function forgetIdle(socket) {
    const state = idle.get(socket);
    if (!state) return;
    idle.delete(socket);
    const { agent, key, timer, discard } = state;
    if (timer) clearTimeout(timer);
    socket.off("error", discard);
    socket.off("close", discard);
    socket.off("agentRemove", discard);
    if (remove(agent.freeSockets, key, socket)) agent.totalSocketCount--;
  }

  function onSocketTimeout() {
    idle.get(this)?.discard();
  }

  function park(agent, key, socket) {
    function discard() {
      forgetIdle(socket);
      if (!socket.destroyed) socket.destroy();
      wakePending(agent);
    }
    const state = { agent, key, discard };
    idle.set(socket, state);
    (agent.freeSockets[key] ??= []).push(socket);
    agent.totalSocketCount++;
    socket.once("error", discard);
    socket.once("close", discard);
    socket.once("agentRemove", discard);
    if (socket.timeout > 0 && typeof setTimeout === "function") {
      state.timer = setTimeout(() => {
        if (idle.get(socket) === state) socket.emit("timeout");
      }, socket.timeout);
      state.timer.unref?.();
    }
  }

  proto.keepSocketAlive = function (socket) {
    socket.setKeepAlive?.(true, Number.isFinite(this.keepAliveMsecs) ? this.keepAliveMsecs : 0);
    socket.unref();
    socket.setTimeout(this.options?.timeout ?? 0);
    return true;
  };

  proto.reuseSocket = function (socket) {
    forgetIdle(socket);
  };

  proto.destroy = function () {
    for (const sockets of Object.values(this.freeSockets)) {
      for (const socket of sockets.slice()) {
        forgetIdle(socket);
        socket.destroy();
      }
    }
    for (const sockets of Object.values(this.sockets)) {
      for (const socket of sockets.slice()) {
        socket._httpMessage?.destroy();
        socket.destroy();
      }
    }
  };

  function attachSignal(req, signal) {
    if (!signal) return;
    const abort = () => {
      const error = new Error("The operation was aborted", { cause: signal.reason });
      error.name = "AbortError";
      error.code = "ABORT_ERR";
      req.destroy(error);
    };
    if (signal.aborted) {
      abort();
    } else {
      signal.addEventListener("abort", abort, { once: true });
      return () => signal.removeEventListener("abort", abort);
    }
  }

  // Requests normally let Hyper open the transport. A custom connection
  // factory can also supply a TCP socket synchronously or via its callback.
  proto.createConnection = function createConnection(options, cb) {
    if (options[native] && !options[Symbol.for("lexe.http.tlsHandshake")]) return options[native]();
    if (this.protocol === "https:") {
      return require("node:tls").connect({ ...this.options, ...options }, ...(cb ? [cb] : []));
    }
    const net = require("node:net");
    const socket = new net.Socket();
    const { signal, ...connect } = options;
    if (signal) {
      function abort() {
        const error = new Error("The operation was aborted", { cause: signal.reason });
        error.name = "AbortError";
        error.code = "ABORT_ERR";
        socket.destroy();
        process.nextTick(() => socket.emit("error", error));
      }
      if (signal.aborted) {
        abort();
        return socket;
      }
      signal.addEventListener("abort", abort, { once: true });
      socket.once("close", () => signal.removeEventListener("abort", abort));
    }
    socket.connect(connect, ...(cb ? [cb] : []));
    return socket;
  };

  proto.createSocket = function createSocket(req, options, callback) {
    const opts = { ...options, ...this.options };
    if (this.keepAlive) {
      opts.keepAlive = true;
      opts.keepAliveInitialDelay = this.keepAliveMsecs;
    }
    let done = false;
    function created(error, socket) {
      if (done) return;
      done = true;
      callback(error, socket);
    }
    const socket = this.createConnection(opts, created);
    if (socket) created(null, socket);
  };

  function resolveHost(socket, options) {
    return new Promise((resolve, reject) => {
      const { host, family, hints } = options;
      options.lookup(host, { family: family || 0, hints: hints || 0 }, (error, ip, kind) => {
        if (socket.destroyed) return;
        if (Array.isArray(ip)) ({ address: ip, family: kind } = ip[0] || {});
        socket.emit("lookup", error, ip, kind, host);
        if (error) reject(error);
        else if (!require("node:net").isIP(ip)) {
          const err = new TypeError("Invalid IP address: " + ip);
          err.code = "ERR_INVALID_IP_ADDRESS";
          reject(err);
        } else resolve(ip);
      });
    });
  }

  async function waitConnect(socket, secure) {
    if (secure && !socket.encrypted) {
      socket.destroy();
      throw Object.assign(new TypeError("HTTPS requires a TLS socket"), { code: "ERR_INVALID_ARG_TYPE" });
    }
    if (secure ? socket.secureConnecting : socket.connecting) {
      const event = secure ? "secureConnect" : "connect";
      await new Promise((resolve, reject) => {
        function clear() {
          socket.off("error", failed);
          socket.off(event, connected);
          socket.off("close", closed);
        }
        function failed(error) { clear(); reject(error); }
        function connected() { clear(); resolve(); }
        function closed() { failed(Object.assign(new Error("socket hang up"), { code: "ECONNRESET" })); }
        socket.once("error", failed);
        socket.once(event, connected);
        socket.once("close", closed);
      });
    }
    if (secure) return socket._handle || socket;
  }

  function remoteEnd() { idle.get(this)?.discard(); }

  proto.addRequest = function addRequest(req, options, signal, allowReuse = true) {
    const agent = this;
    const key = agent.getName(options);
    // Calling addRequest on a ClientRequest that already owns a slot must
    // not start a second transport. Discard stale entries supplied by users.
    if (active.has(req)) {
      for (const socket of agent.freeSockets[key]?.slice() || []) {
        if (!idle.has(socket) && !reusable(socket)) {
          remove(agent.freeSockets, key, socket);
          if (!socket._handle || typeof socket._handle.destroy === "function") socket.destroy();
        }
      }
      return;
    }
    active.add(req);
    req.agent = agent;
    const cleanup = attachSignal(req, signal);
    if (req.destroyed) return [undefined, cleanup];
    let origins = queues.get(agent);
    if (!origins) queues.set(agent, origins = new Map());
    let creatingByKey = creating.get(agent);
    if (!creatingByKey) creating.set(agent, creatingByKey = new Map());
    const { sockets, requests, freeSockets } = agent;
    let socket, ready, wake, reserved = false;

    function takeIdle() {
      while (allowReuse && freeSockets[key]?.length) {
        const list = freeSockets[key];
        const next = agent.scheduling === "fifo" ? list[0] : list[list.length - 1];
        if (idle.has(next)) forgetIdle(next);
        else remove(freeSockets, key, next);
        if (!next.destroyed && reusable(next)) return next;
        next.destroy();
      }
    }

    function dequeue() {
      const waiters = origins.get(key);
      if (!waiters?.delete(tryStart)) return false;
      if (!waiters.size) origins.delete(key);
      remove(requests, key, req);
      return true;
    }

    function failed(error) { req.destroy(error); }
    function ended() { if (!req.destroyed) req.destroy(); }

    let opening = false;
    function finishOpening() {
      if (!opening) return;
      opening = false;
      const remaining = creatingByKey.get(key) - 1;
      if (remaining) creatingByKey.set(key, remaining);
      else creatingByKey.delete(key);
    }
    function attach(value, reused, adopted) {
      finishOpening();
      if (req.destroyed) {
        value?.destroy();
        return;
      }
      const tlsHandoff = adopted && req.protocol === "https:";
      // The HTTP facade is a net.Socket. A supplied TLSSocket transfers
      // its encrypted transport to that facade after secureConnect.
      socket = reused || adopted ? assign(req, tlsHandoff ? undefined : (value._handle || value), reused) : value;
      if (reused) {
        agent.reuseSocket(socket, req);
      } else {
        if (adopted) {
          if (tlsHandoff) {
            socket.encrypted = true;
            socket.once("close", () => value.destroy());
          }
          socket[prepare] = async () => {
            const handle = await waitConnect(value, tlsHandoff);
            if (tlsHandoff) {
              socket.authorized = value.authorized;
              socket.authorizationError = value.authorizationError;
              socket.servername = value.servername;
            }
            return handle;
          };
        }
        else if (req.protocol === "http:" && typeof options.lookup === "function" &&
                 !require("node:net").isIP(options.host)) {
          socket[prepare] = () => resolveHost(socket, options);
        }
        socket.on("end", remoteEnd);
        socket.on("timeout", onSocketTimeout);
        socket.setTimeout = function (ms, cb) {
          this.timeout = ms;
          this._httpMessage?.setTimeout(ms);
          if (cb) this.once("timeout", cb);
          return this;
        };
        Object.defineProperty(socket, "writableLength", {
          configurable: true, get() { return this._httpMessage?.writableLength || 0; },
        });
      }
      socket.setTimeout(agent.options?.timeout ?? 0);
      req.timeoutCb = () => req.emit("timeout");
      socket.on("timeout", req.timeoutCb);
      socket.on("error", failed);
      socket.on("end", ended);
      socket._httpMessage = req;
      (sockets[key] ??= []).push(socket);
      if (wake) wake();
    }

    function tryStart(replacement = false) {
      if (req.destroyed) return;
      if ((sockets[key]?.length || 0) + (creatingByKey.get(key) || 0) >= agent.maxSockets) return;
      const previous = takeIdle();
      if (!previous && agent.totalSocketCount >= agent.maxTotalSockets) {
        const victim = Object.values(freeSockets)[0]?.[0];
        if (!victim) return;
        forgetIdle(victim);
        victim.destroy();
      }
      dequeue();
      agent.totalSocketCount++;
      reserved = true;
      if (previous) {
        attach(previous, true, false);
        return true;
      }

      opening = true;
      creatingByKey.set(key, (creatingByKey.get(key) || 0) + 1);
      let own;
      const opts = { ...options, _agentKey: key, path: options.socketPath,
        [native]() { return own = assign(req, undefined, false); },
      };
      agent.createSocket(req, opts, (error, transport) => {
        if (error) {
          req.destroy(error);
          return;
        }
        if (replacement) agent.emit("free", transport, opts);
        attach(transport, false, transport !== own);
      });
      if (!socket && !ready) ready = new Promise(resolve => { wake = resolve; });
      return true;
    }

    if (origins.has(key) || !tryStart()) {
      (requests[key] ??= []).push(req);
      ready = new Promise(resolve => { wake = resolve; });
      let waiters = origins.get(key);
      if (!waiters) origins.set(key, waiters = new Set());
      waiters.add(tryStart);
    }

    function release(complete, detached) {
      cleanup?.();
      active.delete(req);
      finishOpening();
      dequeue();
      if (reserved) agent.totalSocketCount--;
      if (!socket) {
        wake?.();
        wakePending(agent);
        return;
      }
      socket.off("timeout", req.timeoutCb);
      socket.off("error", failed);
      socket.off("end", ended);
      socket._httpMessage = null;
      remove(sockets, key, socket);
      if (detached) {
        socket.off("end", remoteEnd);
        socket.off("timeout", onSocketTimeout);
        delete socket.setTimeout;
        delete socket.writableLength;
        socket.emit("agentRemove");
        wakePending(agent);
        return;
      }
      const replace = socket.destroyed && requests[key]?.length;
      // The close notification can still be queued behind this response.
      // takeIdle always checks transport liveness before the next assignment.
      if (complete && allowReuse && !socket.destroyed &&
          (requests[key]?.length || (agent.keepAlive &&
           (freeSockets[key]?.length || 0) < agent.maxFreeSockets &&
           agent.keepSocketAlive(socket)))) {
        park(agent, key, socket);
      } else {
        socket.destroy();
      }
      if (complete) {
        agent.emit("free", socket, options);
        socket.emit("free");
      }
      wakePending(agent, replace ? key : undefined);
    }
    return [ready, release];
  };

  return function schedule(req, agent, options, signal, allowReuse) {
    if (agent == null && typeof options.createConnection === "function") {
      agent = new http.Agent();
      agent.createConnection = options.createConnection;
      allowReuse = false;
    }
    if (agent == null) agent = http.globalAgent;
    if (agent === false) agent = new http.Agent();
    if (typeof agent !== "object" || !agent) throw new TypeError("Invalid agent");
    if (agent.protocol && agent.protocol !== req.protocol) {
      const error = new TypeError('Protocol "' + req.protocol + '" not supported. Expected "' + agent.protocol + '"');
      error.code = "ERR_INVALID_PROTOCOL";
      throw error;
    }
    return agent.addRequest(req, options, signal, allowReuse);
  };
})
