// SPDX-License-Identifier: Apache-2.0
const unescaped = /[^\x21-\xff]/;
const noChunk = new Set(["GET", "HEAD", "DELETE", "OPTIONS", "TRACE", "CONNECT"]);
const onClose = Symbol("requestClose");
function normalizeOptions(input, extra) {
  if (typeof input === "string") input = new URL(input);
  if (input instanceof URL) input = require("node:url").urlToHttpOptions(input);
  return { ...input, ...(typeof extra === "object" && extra) };
}
function requestHost(opts, key) {
  const value = opts[key];
  if (value != null && typeof value !== "string")
    throw invalidType("options." + key, "of type string or one of undefined or null", value);
  return value;
}
function timeoutValue(ms) {
  validateNumber(ms, "timeout", 0, Infinity);
  if (ms > 2147483647) {
    process.emitWarning(
      ms + " does not fit into a 32-bit signed integer.\nTimer duration was truncated to 2147483647.",
      "TimeoutOverflowWarning"
    );
    return 2147483647;
  }
  return Math.trunc(ms);
}
function ClientRequest(input, options, callback) {
  logHttp("creating client request");
  if (!(this instanceof ClientRequest)) return new ClientRequest(input, options, callback);
  const opts = normalizeOptions(input, options);
  if (typeof options === "function") callback = options;
  OutgoingMessage.call(this, opts);
  const base = opts._defaultAgent || http.globalAgent;
  let agent = opts.agent;
  if (agent === false) agent = new base.constructor();
  else if (agent == null) agent = typeof opts.createConnection === "function" ? undefined : base;
  else if (typeof agent?.addRequest !== "function")
    throw invalidType("options.agent", "one of Agent-like Object, undefined, or false", agent);
  this.agent = agent;
  const protocol = opts.protocol || base.protocol;
  const expected = agent?.protocol || base.protocol;
  if (opts.path != null && unescaped.test(opts.path))
    throw coded(TypeError, "ERR_UNESCAPED_CHARACTERS", "Request path contains unescaped characters");
  if (protocol !== expected)
    throw coded(TypeError, "ERR_INVALID_PROTOCOL", `Protocol "${protocol}" not supported. Expected "${expected}"`);
  this.protocol = protocol;
  const defaultPort = opts.defaultPort || agent?.defaultPort || (protocol === "https:" ? 443 : 80);
  opts.port ||= defaultPort;
  opts.host = requestHost(opts, "hostname") || requestHost(opts, "host") || "localhost";
  this.host = opts.host;
  this.path = opts.path || "/";
  if (opts.method != null && typeof opts.method !== "string")
    throw invalidType("options.method", "of type string", opts.method);
  if (opts.method) validateHeaderName(opts.method, "Method");
  this.method = opts.method?.toUpperCase() || "GET";
  this.useChunkedEncodingByDefault = !noChunk.has(this.method);
  this.shouldKeepAlive = !!agent && (agent.keepAlive || Number.isFinite(agent.maxSockets));
  if (protocol === "https:" && customTLS(opts)) this.shouldKeepAlive = false;
  this._defaultHeaders = opts.setDefaultHeaders !== false;
  this.aborted = this.reusedSocket = this.upgradeOrConnect = false;
  this.parser = this.res = this.timeoutCb = null;
  this.maxHeadersCount = opts.maxHeadersCount ?? null;
  parserOptions(opts);
  this.maxHeaderSize = opts.maxHeaderSize;
  this.insecureHTTPParser = opts.insecureHTTPParser;
  this.joinDuplicateHeaders = opts.joinDuplicateHeaders;
  if (opts.timeout !== undefined) this.timeout = timeoutValue(opts.timeout);
  if (callback) this.once("response", callback);
  const raw = Array.isArray(opts.headers);
  if (raw) this[rawFields] = pairs(opts.headers);
  if (opts.headers) addHeaders(this, opts.headers);
  if (!raw) {
    if ((opts.setHost === undefined ? this._defaultHeaders : opts.setHost) && !this.getHeader("host")) {
      let host = this.host;
      if (host.indexOf(":") !== host.lastIndexOf(":") && !host.startsWith("[")) host = "[" + host + "]";
      if (opts.port && Number(opts.port) !== Number(agent?.defaultPort)) host += ":" + opts.port;
      this.setHeader("Host", host);
    }
    if (opts.auth && !this.hasHeader("authorization"))
      this.setHeader("Authorization", "Basic " + Buffer.from(opts.auth).toString("base64"));
  }
  const host = this.getHeader("host");
  if (!raw && host != null && typeof host !== "string") throw invalidType("host", "of type string", host);
  if (raw || this.hasHeader("expect")) this._implicitHeader();
  const signal = opts.signal;
  delete opts.signal;
  this[resource] = new AsyncResource("HTTPCLIENTREQUEST");
  this._onFinish = () => {
    if (this.res?.readableEnded) this[onClose]?.();
  };
  beginRequest(this, false);
  if (created.hasSubscribers) created.publish({ request: this });
  if (signal) {
    const abort = () => {
      const error = coded(Error, "ABORT_ERR", "The operation was aborted");
      error.name = "AbortError";
      error.cause = signal.reason;
      this.destroy(error);
    };
    if (signal.aborted) {
      abort();
      return;
    }
    signal.addEventListener("abort", abort, { once: true, [Symbol.for("lexe.event.resistStop")]: true });
    this.once("close", () => signal.removeEventListener("abort", abort));
  }
  if (agent) agent.addRequest(this, opts);
  else {
    opts.path = opts.socketPath;
    connectWith(opts.createConnection, opts, opts, (err, socket) => this.onSocket(socket, err));
  }
}
inherit(ClientRequest, OutgoingMessage);
const client = ClientRequest.prototype;
client._implicitHeader = function () {
  validateHeaderName(this.method, "Method");
  if (unescaped.test(this.path))
    throw coded(TypeError, "ERR_UNESCAPED_CHARACTERS", "Request path contains unescaped characters");
  this._storeHeader(this.method + " " + this.path + " HTTP/1.1\r\n");
};
client.setNoDelay = function (value = true) {
  if (this.socket) this.socket.setNoDelay(value);
  else this.once("socket", (socket) => socket.setNoDelay(value));
};
client.setSocketKeepAlive = function (value = false, delay = 0) {
  if (this.socket) this.socket.setKeepAlive(value, delay);
  else this.once("socket", (socket) => socket.setKeepAlive(value, delay));
};
function listenTimeout(req, socket) {
  if (req.timeoutCb) return;
  req.timeoutCb = () => req.emit("timeout");
  socket.once("timeout", req.timeoutCb);
}
client.setTimeout = function (ms, cb) {
  if (this._ended) return this;
  ms = timeoutValue(ms);
  const set = (socket) => {
    listenTimeout(this, socket);
    if (socket.connecting) socket.once("connect", () => socket.setTimeout?.(ms));
    else socket.setTimeout?.(ms);
  };
  if (this.socket) set(this.socket);
  else this.once("socket", set);
  if (cb) this.once("timeout", cb);
  return this;
};
client.clearTimeout = function () {
  return this.setTimeout(0);
};
client.abort = function () {
  if (this.aborted) return;
  this.aborted = true;
  nextTick(() => this.emit("abort"));
  this.destroy();
};
client.destroy = function (err) {
  if (this.destroyed) return this;
  this.destroyed = true;
  this._error = err;
  this.res?._dump();
  const queued = queuedOptions.get(this);
  if (queued) {
    const key = queued._agentKey;
    nextTick(() => {
      removeEntry(this.agent.requests, key, this);
      queuedOptions.delete(this);
      wakeQueued(this.agent);
    });
  }
  if (this.socket) this.socket.destroy(err);
  else if (err || this.aborted || this[assigned]) nextTick(requestClosed, this);
  return this;
};
function emitRequestError(req, err) {
  if (req._hadError) return;
  req._hadError = true;
  if (requestError.hasSubscribers) requestError.publish({ request: req, error: err });
  req.emit("error", err);
}
function requestClosed(req) {
  if (req._closed) return;
  req.destroyed = true;
  if (!req.res && (!req.aborted || req.socket) && !req._hadError) emitRequestError(req, req._error || resetError());
  req.outputData.length = 0;
  req.outputSize = 0;
  emitClose(req);
  req[resource].emitDestroy();
}

client.onSocket = function (socket, error) {
  const req = this;
  function earlyError(err) {
    if (!req._closed) emitRequestError(req, err);
  }
  socket?.once("error", earlyError);
  nextTick(() =>
    req[resource].runInAsyncScope(() => {
      if (req.destroyed || error) {
        if (socket) {
          if (socket.errored) emitRequestError(req, socket.errored);
          if (!socket.destroyed) socket.removeListener("error", earlyError);
          if (
            !error &&
            socket[pool] &&
            req.agent.keepAlive &&
            !socket.destroyed &&
            !socket.connecting &&
            !socket.secureConnecting &&
            req.shouldKeepAlive
          )
            socket.emit("free");
          else {
            socket.once("error", noop);
            socket.destroy();
          }
        }
        if (error && !req.destroyed) emitRequestError(req, error);
        requestClosed(req);
        return;
      }
      socket.removeListener("error", earlyError);
      assignSocket(req, socket);
    })
  );
};
function assignSocket(req, socket) {
  req.socket = socket;
  socket._httpMessage = req;
  const scope = req[resource];
  let parser;
  function fail(error) {
    if (req._closed) return;
    socket.removeListener("data", data);
    socket.removeListener("end", end);
    if (!req.aborted && !(req.res && error.code === "HPE_INVALID_EOF_STATE")) emitRequestError(req, error);
    socket.destroy();
  }
  function data(chunk) {
    scope.runInAsyncScope(parser.execute, parser, chunk);
  }
  function end() {
    if (!req._hadError) scope.runInAsyncScope(parser.execute, parser);
    if (!req.res && !req.aborted && !req.destroyed) emitRequestError(req, resetError());
    if (!req.res?.complete) socket.destroy();
    else if (!socket.destroySoon && !socket.writableEnded) socket.end();
  }
  function close() {
    detach();
    if (req.res && !req.res.complete) req.res.destroy(resetError("aborted"));
    requestClosed(req);
  }
  function responseTimeout() {
    req.res?.emit("timeout");
  }
  function detach() {
    parser.close();
    req.parser = null;
    socket._httpMessage = null;
    socket.removeListener("data", data);
    socket.removeListener("end", end);
    socket.removeListener("error", fail);
    socket.removeListener("close", close);
    socket.removeListener("drain", drainMessage);
    if (req.timeoutCb) socket.removeListener("timeout", req.timeoutCb);
    socket.removeListener("timeout", responseTimeout);
  }
  req[onClose] = function () {
    if (!req.writableFinished || !req._ended || req.destroyed) return;
    req.destroyed = true;
    detach();
    nextTick(() => {
      const reusable = req.shouldKeepAlive && !req[isolated];
      if (!reusable && socket[pool]) forgetSocket.call(socket);
      requestClosed(req);
      if (reusable) socket.emit("free");
      else if (!socket.destroyed) {
        if (socket.destroySoon) socket.destroySoon();
        else socket.end();
      }
    });
  };
  parser = req.parser = createParser(socket, req, false, {
    error: fail,
    upgrade(res, head) {
      const event = req.method === "CONNECT" ? "connect" : "upgrade";
      req.res = res;
      res.req = req;
      req.upgradeOrConnect = true;
      detach();
      socket.emit("agentRemove");
      socket.readableFlowing = null;
      const handled = req.emit(event, res, socket, head);
      if (!handled) socket.destroy();
      requestClosed(req);
    },
    headers(res, keepAlive) {
      if (req.res) {
        socket.destroy();
        return false;
      }
      res[resource] = scope;
      if (res.statusCode < 200 && res.statusCode !== 101) {
        if (res.statusCode === 100) req.emit("continue");
        req.emit("information", {
          statusCode: res.statusCode,
          statusMessage: res.statusMessage,
          httpVersion: res.httpVersion,
          httpVersionMajor: res.httpVersionMajor,
          httpVersionMinor: res.httpVersionMinor,
          headers: res.headers,
          rawHeaders: res.rawHeaders,
        });
        return false;
      }
      req.res = res;
      res.req = req;
      if (!keepAlive) req.shouldKeepAlive = false;
      res.once("end", () => {
        req._ended = true;
        if (req.timeoutCb) socket.removeListener("timeout", req.timeoutCb);
        socket.removeListener("timeout", responseTimeout);
        req[onClose]();
      });
      socket.once("timeout", responseTimeout);
      if (gotResponse.hasSubscribers) gotResponse.publish({ request: req, response: res });
      reportPerf(req, false);
      if (!req.emit("response", res) || req.aborted) res._dump();
      return true;
    },
  });
  socket.on("error", fail);
  socket.on("close", close);
  socket.on("end", end);
  socket.on("drain", drainMessage);
  if (req.timeout !== undefined || socket.timeout) {
    if (req.timeout !== undefined && socket.timeout !== req.timeout) socket.setTimeout?.(req.timeout);
    listenTimeout(req, socket);
  }
  req.emit("socket", socket);
  if (startRequest.hasSubscribers) startRequest.publish({ request: req });
  if (req.destroyed) return;
  socket.on("data", data);
  req._flush();
}

function request(input, options, callback) {
  return new ClientRequest(input, options, callback);
}
function get(input, options, callback) {
  const req = request(input, options, callback);
  req.end();
  return req;
}
