// Socket and server overloads use different rules for missing ports. Keep
// listen's overload selection at the JS boundary, before native registration.
(function (net, validators) {
  "use strict";
  const { coded, invalidType } = validators;
  const { Server: NativeServer, isIP, isIPv4, isIPv6, BlockList, SocketAddress } = net;
  Object.defineProperties(net, {
    BlockList: { configurable: true, enumerable: true, get: () => BlockList },
    SocketAddress: { configurable: true, enumerable: true, get: () => SocketAddress },
  });
  net.isIP = (value) => isIP(String(value));
  net.isIPv4 = (value) => isIPv4(String(value));
  net.isIPv6 = (value) => isIPv6(String(value));

  const inspect = Symbol.for("nodejs.util.inspect.custom");
  net.BlockList.prototype[inspect] = function (depth, opts) {
    if (depth != null && depth < 0) return "[BlockList]";
    return "BlockList " + require("node:util").inspect({ rules: this.rules }, opts);
  };
  const { listen, close, address } = NativeServer.prototype;
  const native = new WeakMap();
  // The ES5 Server.call(this, ...) form has a JS receiver with an existing
  // prototype. Keep only native operations on the backing server.
  function initializeReceiver(receiver, opts, cb) {
    const handle = new NativeServer(opts);
    native.set(receiver, handle);
    for (const name of ["listening", "maxConnections"]) {
      const descriptor = { configurable: true, get: () => handle[name] };
      if (name === "maxConnections")
        descriptor.set = (v) => {
          handle[name] = v;
        };
      Object.defineProperty(receiver, name, descriptor);
    }
    Object.defineProperty(handle, "_handle", {
      configurable: true,
      get: () => receiver._handle,
      set: (value) => {
        receiver._handle = value;
      },
    });
    for (const name of ["getConnections", "ref", "unref", "_acceptCluster"]) {
      Object.defineProperty(receiver, name, {
        configurable: true,
        writable: true,
        value(...args) {
          const value = handle[name](...args);
          return value === handle ? receiver : value;
        },
      });
    }
    for (const event of ["listening", "close", "connection", "error", "drop"]) {
      handle.on(event, (...args) => receiver.emit(event, ...args));
    }
    if (cb) receiver.on("connection", cb);
    return receiver;
  }
  function Server(options, cb) {
    if (typeof options === "function") {
      cb = options;
      options = undefined;
    }
    if (options != null && typeof options !== "object") throw invalidType("options", "of type object", options);
    const opts = { ...options };
    opts.noDelay = !!opts.noDelay;
    opts.keepAlive = !!opts.keepAlive;
    opts.keepAliveInitialDelay = Math.max(0, Math.trunc(opts.keepAliveInitialDelay || 0));
    const server =
      !new.target && this instanceof Server ? initializeReceiver(this, opts, cb) : new NativeServer(opts, cb);
    server._workers = [];
    server.noDelay = opts.noDelay;
    server.keepAlive = opts.keepAlive;
    server.keepAliveInitialDelay = Math.trunc(opts.keepAliveInitialDelay / 1000);
    server.allowHalfOpen = !!opts.allowHalfOpen;
    server.pauseOnConnect = !!opts.pauseOnConnect;
    if (new.target && new.target !== Server) Object.setPrototypeOf(server, new.target.prototype);
    return server;
  }
  Object.setPrototypeOf(Server, NativeServer);
  Server.prototype = NativeServer.prototype;
  Object.defineProperty(Server.prototype, "constructor", { value: Server, writable: true, configurable: true });

  function listenOptions(input, host, backlog) {
    const opts =
      typeof input === "object" && input !== null
        ? { ...input }
        : typeof input === "string" && !(Number(input) >= 0)
          ? { path: input }
          : { port: input };
    if (typeof host === "string") opts.host = host;
    if (typeof host === "number") opts.backlog = host;
    if (typeof backlog === "number") opts.backlog = backlog;
    function invalid(reason) {
      const text = require("node:util").inspect(input);
      throw coded(TypeError, "ERR_INVALID_ARG_VALUE", `The argument 'options' ${reason}. Received ${text}`);
    }
    if ("port" in opts) {
      const value = opts.port ?? 0;
      if (typeof value !== "number" && typeof value !== "string") invalid("is invalid");
      const port = Number(value);
      if (!Number.isInteger(port) || !(port >= 0 && port <= 65535) || String(value).trim() === "")
        throw coded(RangeError, "ERR_SOCKET_BAD_PORT", `Port should be >= 0 and < 65536. Received ${value}.`);
      opts.port = port;
    } else if ("path" in opts) {
      if (typeof opts.path !== "string") invalid("is invalid");
      if (opts.path[0] === "\0" && (opts.readableAll || opts.writableAll))
        throw coded(
          TypeError,
          "ERR_INVALID_ARG_VALUE",
          "can not set readableAll or writableAllt to true when path is abstract unix socket"
        );
    } else if (!Number.isInteger(opts.fd) || opts.fd < 0) {
      invalid('must have the property "port" or "path"');
    }
    const signal = opts.signal;
    if (signal !== undefined && (typeof signal?.aborted !== "boolean" || typeof signal.addEventListener !== "function"))
      throw invalidType("options.signal", "an instance of AbortSignal", signal);
    return opts;
  }

  Server.prototype[Symbol.for("nodejs.rejection")] = function (err, event, socket) {
    if (event === "connection" || event === "secureConnection") socket.destroy(err);
    else this.emit("error", err);
  };

  const { getConnections } = NativeServer.prototype;
  Server.prototype.getConnections = function (cb) {
    if (!this._workers?.length) return getConnections.call(this, cb);
    return getConnections.call(this, (err, local) => {
      cb(err, local + this._workers.reduce((n, worker) => n + worker.pending.size, 0));
    });
  };
  // Keep transferred connections in the server's close barrier until the
  // receiving process acknowledges close or disconnects.
  Server.prototype[Symbol.for("lexe.ipc.track")] = function (peer, seq) {
    const list = this._workers;
    let worker = list.find((w) => w.peer === peer);
    if (!worker) {
      const pending = new Set();
      let done;
      const closed = new Promise((resolve) => {
        done = resolve;
      });
      const cleanup = () => {
        peer.removeListener("internalMessage", onMessage);
        peer.removeListener("disconnect", cleanup);
        list.splice(list.indexOf(worker), 1);
        done();
      };
      const onMessage = (msg) => {
        if (msg.cmd === "NODE_SOCKET_CLOSED" && pending.delete(msg.seq) && !pending.size) cleanup();
      };
      worker = { peer, pending, closed };
      list.push(worker);
      peer.on("internalMessage", onMessage);
      peer.once("disconnect", cleanup);
    }
    worker.pending.add(seq);
  };

  Server.prototype[Symbol.for("lexe.ipc.handle")] = function () {
    return ["server", this._handle?.fd];
  };
  Server.prototype.address = function () {
    const handle = this._handle;
    const value = address.call(native.get(this) || this);
    if (!value || typeof value === "string" || !handle?.getsockname) return value;
    const out = {};
    const status = handle.getsockname(out);
    if (status) {
      const code = require("node:util").getSystemErrorName(status);
      throw Object.assign(new Error("address " + code), { code, errno: status, syscall: "address" });
    }
    return out;
  };

  Server.prototype.listen = function (...args) {
    if (this.listening)
      throw coded(Error, "ERR_SERVER_ALREADY_LISTEN", "Listen method has been called more than once without closing.");
    const cb = typeof args[args.length - 1] === "function" ? args.pop() : null;
    const opts = listenOptions(...args);
    const server = this;
    const target = native.get(this) || this;
    const handle = (this._handle = {
      jsOwnerRef: server,
      getsockname(out) {
        Object.assign(out, address.call(target));
        return 0;
      },
      [Symbol.for("lexe.ipc.handle")]() {
        return ["server", this.fd];
      },
      close() {
        if (server._handle === this) server.close();
      },
      onconnection(err, handle) {
        if (err) return server.emit("error", err);
        const socket = handle.jsOwnerRef;
        socket.server = socket._server = server;
        if (server.noDelay) socket.setNoDelay(true);
        if (server.keepAlive) socket.setKeepAlive(true, server.keepAliveInitialDelay * 1000);
      },
    });
    function bind(options) {
      listen.call(target, options);
      const result = server.address();
      if (result && typeof result === "object")
        server._connectionKey = `${result.family.slice(-1)}:${result.address}:${opts.port}`;
    }
    if (cb) this.once("listening", cb);
    // Skip an unscoped link-local address if another address can be
    // bound. A late lookup must never bind a closed or restarted server.
    const dns = opts.host && !net.isIP(opts.host) && !opts.path && globalThis.process?.getBuiltinModule?.("dns");
    if (dns) {
      dns.lookup(opts.host, { all: true }, (error, addresses) => {
        if (server._handle !== handle) return;
        if (error) {
          server._handle = null;
          server.emit("error", error);
          return;
        }
        const selected = addresses.find(({ address }) => !/^fe[89ab][\da-f]:/i.test(address)) || addresses[0];
        bind({ ...opts, host: selected.address });
      });
    } else {
      bind(opts);
    }
    const signal = opts.signal;
    if (signal) {
      if (signal.aborted) this.close();
      else {
        const abort = () => this.close();
        signal.addEventListener("abort", abort, { once: true, [Symbol.for("lexe.event.resistStop")]: true });
        this.once("close", () => signal.removeEventListener("abort", abort));
      }
    }
    return this;
  };
  Server.prototype.close = function (cb) {
    const running = !!this._handle;
    if (this._handle) this._handle.fd = -1;
    this._handle = null;
    if (typeof cb === "function") {
      this.once("close", running ? cb : () => cb(coded(Error, "ERR_SERVER_NOT_RUNNING", "Server is not running.")));
    }
    close.call(native.get(this) || this);
    return this;
  };
  Server.prototype[Symbol.asyncDispose] = function () {
    return new Promise((resolve) => this.close(() => resolve()));
  };
  net.Server = Server;
  net.createServer = (opts, cb) => new Server(opts, cb);
});
