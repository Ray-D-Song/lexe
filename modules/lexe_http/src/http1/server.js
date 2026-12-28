// SPDX-License-Identifier: Apache-2.0
function ServerResponse(req, options) {
  OutgoingMessage.call(this, options);
  this.req = req;
  this.sendDate = true;
  this._hasBody = req?.method !== "HEAD";
  this._rejectNonStandardBodyWrites = !!options?.rejectNonStandardBodyWrites;
  if (req?.httpVersionMajor === 0 || (req?.httpVersionMajor === 1 && req.httpVersionMinor < 1)) {
    this.useChunkedEncodingByDefault = chunked.test(req.headers?.te);
    this.shouldKeepAlive = false;
  }
}
inherit(ServerResponse, OutgoingMessage);
const response = ServerResponse.prototype;
response.statusCode = 200;
response.statusMessage = undefined;
function socketClosed() {
  const res = this._httpMessage;
  if (res) {
    res.destroyed = true;
    emitClose(res);
  }
}
response.assignSocket = function (socket) {
  if (socket._httpMessage)
    throw coded(Error, "ERR_HTTP_SOCKET_ASSIGNED", "ServerResponse has an already assigned socket");
  this.socket = socket;
  socket._httpMessage = this;
  socket.on("close", socketClosed);
  socket.on("drain", drainMessage);
  this.emit("socket", socket);
  this._flush();
};
response.detachSocket = function (socket) {
  socket.removeListener("close", socketClosed);
  socket.removeListener("drain", drainMessage);
  socket._httpMessage = null;
  this.socket = null;
};
response.writeContinue = function (cb) {
  this._sent100 = true;
  this._writeRaw(Buffer.from("HTTP/1.1 100 Continue\r\n\r\n"), cb);
};
response.writeProcessing = function (cb) {
  this._writeRaw(Buffer.from("HTTP/1.1 102 Processing\r\n\r\n"), cb);
};
response.writeEarlyHints = function (hints, cb) {
  const links = validators.earlyHints(hints);
  if (!links) return;
  let text = "HTTP/1.1 103 Early Hints\r\n" + formatField("Link", links.join(", "));
  for (const [name, value] of Object.entries(hints)) if (name !== "link") text += formatField(name, value);
  this._writeRaw(Buffer.from(text + "\r\n", "latin1"), cb);
};
response._implicitHeader = function () {
  this.writeHead(this.statusCode);
};
response.writeHead = function (status, reason, fields) {
  if (this._header) throw headersSent("write");
  const code = status | 0;
  if (code < 100 || code > 999)
    throw coded(
      RangeError,
      "ERR_HTTP_INVALID_STATUS_CODE",
      "Invalid status code: " + (typeof status === "object" ? require("node:util").inspect(status) : status)
    );
  if (typeof reason !== "string") {
    if (reason != null) fields = reason;
    reason = this.statusMessage || http.STATUS_CODES[code] || "unknown";
  }
  if (invalidChar.test(reason)) throw coded(TypeError, "ERR_INVALID_CHAR", "Invalid character in statusMessage");
  if (fields) addHeaders(this, fields);
  this.statusCode = code;
  this.statusMessage = reason;
  if (code === 204 || code === 304 || code < 200) this._hasBody = false;
  if (this._expect_continue && !this._sent100) this.shouldKeepAlive = false;
  this._storeHeader(`HTTP/1.1 ${code} ${reason}\r\n`);
  return this;
};
response.writeHeader = response.writeHead;

const sessions = Symbol("connections");
const interval = Symbol("connectionsCheckingInterval");
const closing = Symbol("closing");
function initServer(server, options, listener, secure) {
  logHttp("creating server");
  const opts = options || {};
  parserOptions(opts);
  validateBoolean(opts.requireHostHeader, "requireHostHeader");
  validateBoolean(opts.rejectNonStandardBodyWrites, "rejectNonStandardBodyWrites");
  server.uniqueHeaders = opts.uniqueHeaders;
  server[incomingClass] = opts.IncomingMessage || IncomingMessage;
  server[responseClass] = opts.ServerResponse || ServerResponse;
  server.requestTimeout = integer(opts.requestTimeout, "requestTimeout") ?? 300000;
  server.headersTimeout = integer(opts.headersTimeout, "headersTimeout") ?? Math.min(60000, server.requestTimeout);
  if (server.requestTimeout && server.headersTimeout > server.requestTimeout)
    throw outOfRange("headersTimeout", "<= requestTimeout", server.headersTimeout);
  server.keepAliveTimeout = integer(opts.keepAliveTimeout, "keepAliveTimeout") ?? 5000;
  server.connectionsCheckingInterval =
    integer(opts.connectionsCheckingInterval, "connectionsCheckingInterval") ?? 30000;
  server.maxHeaderSize = opts.maxHeaderSize;
  server.maxBodySize = integer(opts.maxBodySize, "maxBodySize") ?? 16 * 1024 * 1024;
  server.maxHeadersCount = opts.maxHeadersCount ?? null;
  server.maxRequestsPerSocket = opts.maxRequestsPerSocket ?? 0;
  server.insecureHTTPParser = opts.insecureHTTPParser;
  server.joinDuplicateHeaders = opts.joinDuplicateHeaders;
  server.rejectNonStandardBodyWrites = !!opts.rejectNonStandardBodyWrites;
  server.requireHostHeader = opts.requireHostHeader !== false;
  server.httpAllowHalfOpen = false;
  server.timeout = 0;
  server[sessions] = new Set();
  server.on(secure ? "secureConnection" : "connection", connectionListener);
  server.on("listening", () => {
    server[closing] = false;
    server[interval] = setInterval(checkTimeouts, server.connectionsCheckingInterval, server);
    server[interval].unref();
  });
  server.on("close", () => clearInterval(server[interval]));
  if (listener) server.on("request", listener);
  return server;
}
function normalizeServerOptions(opts) {
  if (opts != null && (typeof opts !== "object" || Array.isArray(opts)))
    throw invalidType("options", "of type object", opts);
  return { noDelay: true, ...opts, allowHalfOpen: true };
}
function Server(options, listener) {
  if (typeof options === "function") {
    listener = options;
    options = undefined;
  }
  const opts = normalizeServerOptions(options);
  const server =
    !new.target && this instanceof Server
      ? net.Server.call(this, opts)
      : Reflect.construct(net.Server, [opts], new.target || Server);
  return initServer(server, opts, listener, false);
}
inherit(Server, net.Server);
function installServerMethods(ctor, base) {
  const proto = ctor.prototype;
  proto.setTimeout = function (ms, cb) {
    this.timeout = ms;
    if (cb) this.on("timeout", cb);
    return this;
  };
  proto.close = function (cb) {
    this[closing] = true;
    this.closeIdleConnections();
    return cb === undefined ? base.prototype.close.call(this) : base.prototype.close.call(this, cb);
  };
  proto.closeAllConnections = function () {
    for (const state of this[sessions]) state.socket.destroy();
  };
  proto.closeIdleConnections = function () {
    for (const state of this[sessions]) {
      // A newly accepted connection is already waiting for the first
      // request. Only a completed keep-alive exchange can be idle.
      if (!state.active && !state.responses.length && !state.failed) state.socket.destroy();
    }
  };
  proto[Symbol.for("nodejs.rejection")] = function (err, event, ...args) {
    if (event !== "request") return this.emit("error", err);
    const res = args[1];
    if (res.headersSent) res.destroy(err);
    else {
      for (const name of res.getHeaderNames()) res.removeHeader(name);
      res.statusCode = 500;
      res.end(http.STATUS_CODES[500]);
    }
  };
  if (Symbol.asyncDispose)
    proto[Symbol.asyncDispose] = function () {
      return new Promise((resolve, reject) =>
        this.close((err) => (err && err.code !== "ERR_SERVER_NOT_RUNNING" ? reject(err) : resolve()))
      );
    };
}
installServerMethods(Server, net.Server);

// Header and request deadlines are absolute. Idle timeout is a separate
// socket timer, reset on activity and after every keep-alive response.
function checkTimeouts(server) {
  if (!(server.requestTimeout || server.headersTimeout)) return;
  const now = Date.now();
  for (const state of server[sessions]) {
    if (!state.active) continue;
    const elapsed = now - state.started;
    if (
      (server.requestTimeout && elapsed > server.requestTimeout) ||
      (!state.headers && server.headersTimeout && elapsed > server.headersTimeout)
    )
      state.fail(coded(Error, "ERR_HTTP_REQUEST_TIMEOUT", "Request timeout"));
  }
}

function responseDone(state, res) {
  const { server, socket, responses } = state;
  const req = res.req;
  if (responses[0] !== res) return;
  responses.shift();
  if (sentResponse.hasSubscribers) sentResponse.publish({ request: req, response: res, socket, server });
  reportPerf(res, true);
  if (
    !req._readableState?.resumeScheduled &&
    !req.readableDidRead &&
    (!req._consuming || (req.readableFlowing !== true && !req.listenerCount("readable")))
  )
    req._dump();
  res.detachSocket(socket);
  nextTick(() => {
    res.destroyed = true;
    emitClose(res);
  });
  if (socket.destroyed || socket.writableEnded) return;
  if (res._last) {
    if (typeof socket.destroySoon === "function") socket.destroySoon();
    else socket.end();
  } else if (responses.length) {
    responses[0].assignSocket(socket);
  } else if (!state.active) {
    if (server[closing] && socket.listenerCount("data") <= 1) socket.end();
    else if (server.keepAliveTimeout) {
      state.idle = true;
      // Like Node 24.3, leave a one-second grace period beyond the
      // advertised deadline for requests already on their way.
      socket.setTimeout?.(Math.min(0x7fffffff, server.keepAliveTimeout + 1000));
    }
  }
}

function incoming(state, req, keepAlive) {
  const { server, socket, responses } = state;
  state.headers = true;
  // The parser can consume already buffered bytes on a later tick.
  // Keep the request linked to the accepted transport in either case.
  const scope = (req[resource] = new AsyncResource("HTTPINCOMINGMESSAGE", {
    triggerAsyncId: socket[Symbol.for("lexe.net.asyncId")],
  }));
  const res = new server[responseClass](req, server);
  res[resource] = scope;
  res.shouldKeepAlive = keepAlive;
  res._keepAliveTimeout = server.keepAliveTimeout;
  res._maxRequestsPerSocket = server.maxRequestsPerSocket;
  res._onPendingData = (delta) => {
    state.pending += delta;
    // Pending responses can exceed the high-water mark as a group even
    // if each individual socket.write() never needs a drain event.
    if (delta < 0 && socket._paused && state.pending < socket.writableHighWaterMark) nextTick(state.drain);
  };
  res.once("finish", () => responseDone(state, res));
  responses.push(res);
  if (responses.length === 1) res.assignSocket(socket);
  req.once("close", () => scope.emitDestroy());
  if (socket.writableNeedDrain || state.pending >= socket.writableHighWaterMark) {
    socket._paused = true;
    socket.pause();
  }
  beginRequest(res, true);
  if (serverResponseCreated.hasSubscribers) serverResponseCreated.publish({ request: req, response: res });
  const modern = req.httpVersionMajor === 1 && req.httpVersionMinor === 1;
  if (modern && server.requireHostHeader && req.headers.host == null) {
    res.writeHead(400, { Connection: "close" });
    res.end();
    return true;
  }
  if (modern && server.maxRequestsPerSocket > 0) {
    state.count++;
    res.maxRequestsOnConnectionReached = state.count >= server.maxRequestsPerSocket;
    if (state.count > server.maxRequestsPerSocket) {
      server.emit("dropRequest", req, socket);
      res.writeHead(503);
      res.end();
      return true;
    }
  }
  scope.runInAsyncScope(() => {
    // Subscribers can establish AsyncLocalStorage for this request. Run
    // them inside its scope so the next keep-alive request cannot inherit it.
    if (serverRequest.hasSubscribers) serverRequest.publish({ request: req, response: res, socket, server });
    if (modern && req.headers.expect) {
      if (/(?:^|,)\s*100-continue\s*(?:,|$)/i.test(req.headers.expect)) {
        res._expect_continue = true;
        if (server.emit("checkContinue", req, res)) return;
        res.writeContinue();
      } else {
        if (!server.emit("checkExpectation", req, res)) {
          res.writeHead(417);
          res.end();
        }
        return;
      }
    }
    server.emit("request", req, res);
  });
  return true;
}

function connectionListener(socket) {
  const server = this;
  socket.server = socket._server = server;
  const state = {
    socket,
    server,
    responses: [],
    active: true,
    idle: false,
    headers: false,
    started: Date.now(),
    count: 0,
    pending: 0,
    fail,
    drain,
  };
  server[sessions].add(state);
  if (server.timeout) socket.setTimeout?.(server.timeout);
  socket.setEncoding = function () {
    throw coded(
      Error,
      "ERR_HTTP_SOCKET_ENCODING",
      "Changing the socket encoding is not allowed per RFC7230 Section 3."
    );
  };

  function fail(err) {
    if (!server[sessions].has(state)) return;
    if (state.failed) {
      if (server.emit("clientError", err, socket)) return;
      socket.destroy();
      return;
    }
    state.failed = true;
    state.active = false;
    if (server.emit("clientError", err, socket)) return;
    if (
      !socket.writable ||
      socket.destroyed ||
      socket._httpMessage?._headerSent ||
      err.code === "ECONNRESET" ||
      err.code === "EPIPE"
    ) {
      socket.destroy();
      return;
    }
    const status =
      err.code === "HPE_HEADER_OVERFLOW"
        ? 431
        : err.code === "HPE_CHUNK_EXTENSIONS_OVERFLOW" || err.code === "ERR_HTTP_BODY_TOO_LARGE"
          ? 413
          : err.code === "ERR_HTTP_REQUEST_TIMEOUT"
            ? 408
            : 400;
    socket.end(`HTTP/1.1 ${status} ${http.STATUS_CODES[status]}\r\nConnection: close\r\n\r\n`, () => socket.destroy());
  }
  function data(chunk) {
    if (!state.failed) socket.parser?.execute(chunk);
    else if (state.parseError) {
      const { code, reason, message } = state.parseError;
      const error = Object.assign(coded(Error, code, message), { reason, bytesParsed: 0, rawPacket: chunk });
      socket.emit("error", error);
    }
  }
  function end() {
    if (state.failed) {
      if (!server.httpAllowHalfOpen && socket.writable && !socket.writableEnded) socket.end();
      return;
    }
    socket.parser?.execute();
    if (state.failed || socket.destroyed || socket.writableEnded) return;
    if (server.httpAllowHalfOpen && state.responses.length) state.responses.at(-1)._last = true;
    else socket.end();
  }
  function timeout() {
    const req = socket.parser?.incoming;
    const reqTimeout = req && !req.complete && req.emit("timeout", socket);
    const resTimeout = socket._httpMessage?.emit("timeout", socket);
    const handled = server.emit("timeout", socket);
    if (!handled && !reqTimeout && !resTimeout) socket.destroy();
  }
  function drain() {
    if (socket._paused && !socket.writableNeedDrain && state.pending < socket.writableHighWaterMark) {
      socket._paused = false;
      socket.parser?.resume();
    }
  }
  function detach() {
    server[sessions].delete(state);
    socket.parser?.close();
    socket.removeListener("data", data);
    socket.removeListener("end", end);
    socket.removeListener("close", close);
    socket.removeListener("error", fail);
    socket.removeListener("drain", drain);
    socket.removeListener("timeout", timeout);
    delete socket.setEncoding;
  }
  function close() {
    if (this !== socket) return;
    const unfinished = socket.parser?.incoming;
    detach();
    if (unfinished && !unfinished.complete) unfinished.destroy(resetError("aborted"));
    for (const res of state.responses) {
      if (!res.req.readableEnded) res.req.destroy(resetError("aborted"));
      res.destroyed = true;
      emitClose(res);
    }
    state.responses.length = 0;
  }
  const handlers = {
    begin() {
      if (!state.active) state.started = Date.now();
      state.active = true;
      state.headers = false;
      if (state.idle) {
        socket.setTimeout?.(server.timeout);
        state.idle = false;
      }
    },
    headers(req, keepAlive) {
      return incoming(state, req, keepAlive);
    },
    complete() {
      state.active = false;
      if (!state.responses.length && server[closing]) socket.end();
    },
    upgrade(req, head) {
      const event = req.method === "CONNECT" ? "connect" : "upgrade";
      if (event === "upgrade" && server.listenerCount(event) === 0) {
        // A request advertising a protocol can still be served as HTTP.
        req.upgrade = false;
        req.complete = true;
        incoming(state, req, true);
        req.push(null);
        state.active = false;
        createParser(socket, server, true, handlers);
        if (head.length) data(head);
        return;
      }
      detach();
      socket.readableFlowing = null;
      socket.allowHalfOpen = server.httpAllowHalfOpen;
      if (!server.emit(event, req, socket, head)) socket.destroy();
    },
    error(err) {
      if (err.code?.startsWith("HPE_")) state.parseError = { code: err.code, reason: err.reason, message: err.message };
      socket.emit("error", err);
    },
  };
  createParser(socket, server, true, handlers);
  socket.on("error", fail);
  socket.on("close", close);
  socket.on("drain", drain);
  socket.on("timeout", timeout);
  socket.on("end", end);
  socket.on("data", data);
}
