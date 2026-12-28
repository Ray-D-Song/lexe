// SPDX-License-Identifier: Apache-2.0
(function (target, streamPrototype, validators, fields) {
  "use strict";
  const { coded, invalidType, earlyHints } = validators;
  const headerToken = /^[!#$%&'*+\-.^_`|~a-zA-Z0-9]+$/;
  function headerName(name) {
    if (typeof name !== "string") throw invalidType("name", "of type string", name);
    return name.trim().toLowerCase();
  }
  function field(name, value) {
    const key = headerName(name);
    if (key.startsWith(":")) {
      throw coded(TypeError, "ERR_HTTP2_PSEUDOHEADER_NOT_ALLOWED", "Cannot set HTTP/2 pseudo-headers");
    }
    if (!headerToken.test(key)) {
      throw coded(TypeError, "ERR_INVALID_HTTP_TOKEN", `Header name must be a valid HTTP token ["${key}"]`);
    }
    if (value == null) {
      throw coded(TypeError, "ERR_HTTP2_INVALID_HEADER_VALUE", `Invalid value "${value}" for header "${key}"`);
    }
    if (/[^\t\x20-\x7e\x80-\xff]/.test(value)) {
      throw coded(TypeError, "ERR_INVALID_CHAR", `Invalid character in header content ["${key}"]`);
    }
    return key;
  }
  function checkMutable(response) {
    if (response.headersSent) throw coded(Error, "ERR_HTTP2_HEADERS_SENT", "Response has already been initiated.");
  }
  let warned = false;
  let warnedConnection = false;
  function dropConnection(name, value) {
    if (!fields.forbidden(name, value)) return false;
    if (!warnedConnection) {
      warnedConnection = true;
      process.emitWarning(
        "The provided connection header is not valid, the value will be dropped from the header and will never be in use.",
        "UnsupportedWarning"
      );
    }
    return true;
  }
  function warnStatusMessage() {
    if (warned) return;
    warned = true;
    process.emitWarning("Status message is not supported by HTTP/2 (RFC7540 8.1.2.4)", "UnsupportedWarning");
  }

  let ReadableBase = null;
  let StreamBase = null;
  if (typeof require === "function") {
    try {
      const streamMod = require("node:stream");
      if (streamMod && typeof streamMod.Readable === "function") {
        ReadableBase = streamMod.Readable;
      }
      if (streamMod && typeof streamMod.Stream === "function") {
        StreamBase = streamMod.Stream;
      }
    } catch {}
  }

  const EventEmitterProto = Object.getPrototypeOf(streamPrototype);

  function buildRawHeaders(headers) {
    const raw = [];
    if (!headers || typeof headers !== "object") return raw;
    const pseudo = [":path", ":method", ":scheme", ":authority", ":protocol"];
    const names = Object.keys(headers).filter((k) => !k.startsWith(":"));
    for (const key of [...pseudo, ...names]) {
      const val = headers[key];
      if (Array.isArray(val)) {
        for (const item of val) raw.push(key, String(item));
      } else if (val !== undefined) {
        raw.push(key, String(val));
      }
    }
    return raw;
  }

  const sockets = new WeakMap();
  function socketFor(stream) {
    if (!stream) return null;
    if (sockets.has(stream)) return sockets.get(stream);
    const socket = stream.session?.socket;
    if (!socket) return stream;
    const owner = (key) => {
      switch (key) {
        case "destroyed":
        case "readable":
        case "writable":
        case "on":
        case "once":
        case "end":
        case "emit":
        case "destroy":
          return stream;
        case "setTimeout":
          return stream.session;
        default:
          return socket;
      }
    };
    const proxy = new Proxy(
      {},
      {
        getPrototypeOf() {
          return Object.getPrototypeOf(socket);
        },
        get(_, key) {
          const target = owner(key);
          const value = target[key];
          return typeof value === "function" ? value.bind(target) : value;
        },
        set(_, key, value) {
          owner(key)[key] = value;
          return true;
        },
        has(_, key) {
          return key in owner(key);
        },
      }
    );
    sockets.set(stream, proxy);
    return proxy;
  }

  function Http2ServerRequest(stream, headers, options, rawHeaders) {
    if (ReadableBase) {
      ReadableBase.call(this, { autoDestroy: false, ...options });
    }
    this._stream = stream || null;
    this._headers = headers || (stream && stream.headers) || {};
    this._rawHeaders = Array.isArray(rawHeaders) ? rawHeaders : buildRawHeaders(this._headers);
    this._trailers = {};
    this._rawTrailers = [];
    this._aborted = false;
    this._complete = false;
    this._urlOverride = undefined;

    if (stream && typeof stream.on === "function") {
      // Attaching a data listener starts flow on the native stream. Defer
      // it until _read so an unused request cannot fill a second queue.
      if (ReadableBase) {
        this.on("pause", () => stream.pause());
        this.on("resume", () => stream.resume());
      } else {
        stream.on("data", (chunk) => this.emit("data", chunk));
      }
      stream.on("end", () => {
        this._complete = true;
        if (typeof this.push === "function") this.push(null);
        else if (typeof this.emit === "function") this.emit("end");
      });
      stream.on("trailers", (trailers, _flags, raw) => {
        this._trailers = trailers || {};
        this._rawTrailers = raw ?? buildRawHeaders(this._trailers);
      });
      stream.on("aborted", () => {
        this._aborted = true;
        if (typeof this.emit === "function") this.emit("aborted");
      });
      // The compatibility objects do not re-emit underlying stream errors.
      stream.on("error", () => {});
      stream.on("close", () => {
        if (typeof this.emit === "function") this.emit("close");
      });
    }
  }

  if (ReadableBase) {
    Object.setPrototypeOf(Http2ServerRequest.prototype, ReadableBase.prototype);
    Object.setPrototypeOf(Http2ServerRequest, ReadableBase);
  } else if (EventEmitterProto) {
    Object.setPrototypeOf(Http2ServerRequest.prototype, EventEmitterProto);
  }

  Object.defineProperties(Http2ServerRequest.prototype, {
    aborted: {
      configurable: true,
      get() {
        return this._aborted;
      },
    },
    complete: {
      configurable: true,
      get() {
        return this._complete;
      },
    },
    stream: {
      configurable: true,
      get() {
        return this._stream;
      },
    },
    headers: {
      configurable: true,
      get() {
        return this._headers;
      },
    },
    rawHeaders: {
      configurable: true,
      get() {
        return this._rawHeaders;
      },
    },
    trailers: {
      configurable: true,
      get() {
        return this._trailers;
      },
    },
    rawTrailers: {
      configurable: true,
      get() {
        return this._rawTrailers;
      },
    },
    httpVersionMajor: {
      configurable: true,
      get() {
        return 2;
      },
    },
    httpVersionMinor: {
      configurable: true,
      get() {
        return 0;
      },
    },
    httpVersion: {
      configurable: true,
      get() {
        return "2.0";
      },
    },
    socket: {
      configurable: true,
      get() {
        return socketFor(this._stream);
      },
    },
    connection: {
      configurable: true,
      get() {
        return this.socket;
      },
    },
    method: {
      configurable: true,
      get() {
        return this._headers[":method"] ?? this._stream?.method;
      },
      set(value) {
        if (typeof value !== "string") throw invalidType("method", "of type string", value);
        if (!value.trim())
          throw coded(TypeError, "ERR_INVALID_ARG_VALUE", `The argument 'method' is invalid. Received '${value}'`);
        this._headers[":method"] = value;
      },
    },
    authority: {
      configurable: true,
      get() {
        return this._headers[":authority"] ?? this._headers.host;
      },
    },
    scheme: {
      configurable: true,
      get() {
        return (this._stream && this._stream.scheme) || this._headers[":scheme"] || "http";
      },
    },
    url: {
      configurable: true,
      get() {
        if (this._urlOverride !== undefined) return this._urlOverride;
        return (this._stream && this._stream.url) || this._headers[":path"] || "/";
      },
      set(val) {
        this._urlOverride = val;
      },
    },
  });

  Http2ServerRequest.prototype._read = function _read() {
    const stream = this._stream;
    if (!stream || stream.closed) return;
    if (!this._didRead) {
      this._didRead = true;
      stream.on("data", (chunk) => {
        if (!this.push(chunk)) stream.pause();
      });
    } else {
      process.nextTick(() => stream.resume());
    }
  };

  function setTimeout(msecs, callback) {
    const stream = this._stream;
    if (!stream || stream.closed || stream.destroyed || this._writableEnded || stream.writableEnded) {
      return this;
    }
    if (callback !== undefined && typeof callback !== "function") {
      throw Object.assign(new TypeError('The "callback" argument must be of type function'), {
        code: "ERR_INVALID_ARG_TYPE",
      });
    }
    stream.setTimeout(msecs);
    if (callback) this.once("timeout", callback);
    if (!this._forwardTimeout) {
      this._forwardTimeout = () => this.emit("timeout");
      stream.on("timeout", this._forwardTimeout);
    }
    return this;
  }

  Http2ServerRequest.prototype.setTimeout = setTimeout;

  function Http2ServerResponse(stream, options) {
    if (StreamBase) {
      StreamBase.call(this, options);
    }
    this._stream = stream || null;
    this._headers = Object.create(null);
    this._trailers = null;
    this._statusCode = 200;
    this._sendDate = true;
    this._headersSent = false;
    this._writableEnded = false;
    this._writableFinished = false;
    if (stream) {
      stream.on("drain", () => this.emit("drain"));
      stream.once("finish", () => {
        this._writableFinished = true;
      });
      stream.once("close", () => {
        this._closed = true;
        this._writableEnded = true;
        this.emit("finish");
        this.emit("close");
      });
    }
  }

  if (StreamBase) {
    Object.setPrototypeOf(Http2ServerResponse.prototype, StreamBase.prototype);
    Object.setPrototypeOf(Http2ServerResponse, StreamBase);
  } else if (EventEmitterProto) {
    Object.setPrototypeOf(Http2ServerResponse.prototype, EventEmitterProto);
  }

  Object.defineProperties(Http2ServerResponse.prototype, {
    _header: {
      configurable: true,
      get() {
        return undefined;
      },
    },
    writableEnded: {
      configurable: true,
      get() {
        return this._writableEnded;
      },
    },
    finished: {
      configurable: true,
      get() {
        return this._writableEnded;
      },
    },
    writableFinished: {
      configurable: true,
      get() {
        return this._writableFinished;
      },
    },
    writableCorked: {
      configurable: true,
      get() {
        return this._stream?.writableCorked ?? 0;
      },
    },
    writableHighWaterMark: {
      configurable: true,
      get() {
        return this._stream?.writableHighWaterMark ?? 16384;
      },
    },
    writableLength: {
      configurable: true,
      get() {
        return this._stream?.writableLength ?? 0;
      },
    },
    socket: {
      configurable: true,
      get() {
        return this._closed ? undefined : socketFor(this._stream);
      },
    },
    connection: {
      configurable: true,
      get() {
        return this.socket;
      },
    },
    stream: {
      configurable: true,
      get() {
        return this._stream;
      },
    },
    headersSent: {
      configurable: true,
      get() {
        return this._headersSent;
      },
    },
    sendDate: {
      configurable: true,
      get() {
        return this._sendDate;
      },
      set(val) {
        this._sendDate = Boolean(val);
      },
    },
    statusCode: {
      configurable: true,
      get() {
        return this._statusCode;
      },
      set(val) {
        const code = val | 0;
        if (code >= 100 && code < 200) {
          throw coded(RangeError, "ERR_HTTP2_INFO_STATUS_NOT_ALLOWED", "Informational status codes cannot be used");
        }
        if (code < 200 || code > 599) {
          throw coded(RangeError, "ERR_HTTP2_STATUS_INVALID", "Invalid status code: " + code);
        }
        this._statusCode = code;
        if (this._stream) {
          this._stream.statusCode = code;
        }
      },
    },
    statusMessage: {
      configurable: true,
      get() {
        warnStatusMessage();
        return "";
      },
      set() {
        warnStatusMessage();
      },
    },
  });

  Http2ServerResponse.prototype.setHeader = function setHeader(name, value) {
    checkMutable(this);
    const key = field(name, value);
    if (!dropConnection(key, value)) this._headers[key] = value;
    return this;
  };

  Http2ServerResponse.prototype.appendHeader = function appendHeader(name, value) {
    checkMutable(this);
    const key = field(name, value);
    if (dropConnection(key, value)) return this;
    const prev = this._headers[key];
    this._headers[key] = prev === undefined ? value : [].concat(prev, value);
    return this;
  };

  Http2ServerResponse.prototype.getHeader = function getHeader(name) {
    return this._headers[headerName(name)];
  };

  Http2ServerResponse.prototype.hasHeader = function hasHeader(name) {
    return Object.hasOwn(this._headers, headerName(name));
  };

  Http2ServerResponse.prototype.removeHeader = function removeHeader(name) {
    checkMutable(this);
    const key = headerName(name);
    if (key === "date") this.sendDate = false;
    delete this._headers[key];
  };

  Http2ServerResponse.prototype.getHeaderNames = function getHeaderNames() {
    return Object.keys(this._headers);
  };

  Http2ServerResponse.prototype.getHeaders = function getHeaders() {
    const out = Object.create(null);
    for (const key of Object.keys(this._headers)) {
      out[key] = this._headers[key];
    }
    return out;
  };

  Http2ServerResponse.prototype.flushHeaders = function flushHeaders() {
    if (this._headersSent || this._stream?.closed || this._stream?.destroyed) return;
    this._stream?.writeHead?.(this._statusCode, this._headers, this._sendDate);
    this._headersSent = true;
  };

  Http2ServerResponse.prototype.writeHead = function writeHead(statusCode, statusMessage, headers) {
    if (this._stream?.closed || this._stream?.destroyed) return this;
    checkMutable(this);
    if (typeof statusMessage === "string") warnStatusMessage();
    else if (statusMessage != null) headers = statusMessage;
    this.statusCode = statusCode;
    if (Array.isArray(headers)) {
      const tuples = Array.isArray(headers[0]);
      if (!tuples && headers.length % 2) {
        throw coded(TypeError, "ERR_INVALID_ARG_VALUE", "The argument 'headers' is invalid");
      }
      const first = new Set();
      for (let i = 0; i < headers.length; i += tuples ? 1 : 2) {
        const item = tuples ? headers[i] : [headers[i], headers[i + 1]];
        if (!Array.isArray(item) || item.length !== 2) {
          throw coded(TypeError, "ERR_INVALID_ARG_VALUE", "The argument 'headers' is invalid");
        }
        const [name, value] = item;
        const key = headerName(name);
        if (first.has(key)) this.appendHeader(name, value);
        else this.setHeader(name, value);
        first.add(key);
      }
    } else if (headers) {
      for (const [name, value] of Object.entries(headers)) this.setHeader(name, value);
    }
    this.flushHeaders();
    return this;
  };

  Http2ServerResponse.prototype.cork = function cork() {
    this._stream?.cork();
  };

  Http2ServerResponse.prototype.uncork = function uncork() {
    this._stream?.uncork();
  };

  Http2ServerResponse.prototype.setTrailer = function setTrailer(name, value) {
    if (!this._trailers) this._trailers = Object.create(null);
    this._trailers[field(name, value)] = value;
  };

  Http2ServerResponse.prototype.addTrailers = function addTrailers(headers) {
    if (!headers || typeof headers !== "object") return;
    for (const key of Object.keys(headers)) {
      this.setTrailer(key, headers[key]);
    }
  };

  function toBufferChunk(chunk, encoding) {
    if (chunk === undefined || chunk === null) return null;
    if (typeof Buffer === "function") {
      if (Buffer.isBuffer(chunk)) return chunk;
      if (chunk instanceof Uint8Array) return Buffer.from(chunk.buffer, chunk.byteOffset, chunk.byteLength);
      return Buffer.from(String(chunk), typeof encoding === "string" ? encoding : "utf8");
    }
    return chunk;
  }

  Http2ServerResponse.prototype.write = function write(chunk, encoding, callback) {
    let enc = encoding;
    let cb = callback;
    if (typeof encoding === "function") {
      cb = encoding;
      enc = undefined;
    }
    if (this._destroyed || (this._stream?.destroyed && !this._closed)) return false;
    if (this._writableEnded && !this._closed && this._stream?.writableEnded) {
      // The stream owns the queued end frame. Its late-write path runs
      // the callback, reports the error and resets the peer in that order.
      return this._stream.write(chunk, enc, cb);
    }
    if (this._writableEnded || this._stream?.closed || this._stream?.destroyed) {
      if (typeof cb === "function")
        process.nextTick(cb, coded(Error, "ERR_HTTP2_INVALID_STREAM", "The stream has been destroyed"));
      return false;
    }
    if (!this._headersSent) this.flushHeaders();
    const buf = toBufferChunk(chunk, enc);
    if (buf !== null && this._stream && typeof this._stream.write === "function") {
      return this._stream.write(buf, cb);
    }
    if (typeof cb === "function") queueMicrotask(cb);
    return !this._writableEnded;
  };

  Http2ServerResponse.prototype.end = function end(chunk, encoding, callback) {
    let data = chunk;
    let enc = encoding;
    let cb = callback;
    if (typeof chunk === "function") {
      cb = chunk;
      data = undefined;
      enc = undefined;
    } else if (typeof encoding === "function") {
      cb = encoding;
      enc = undefined;
    }

    if (this._writableEnded) {
      if (typeof cb === "function") queueMicrotask(cb);
      return this;
    }

    const lastBuf = toBufferChunk(data, enc);
    if (this._stream?.endAfterHeaders && this.req && !this.req.readableDidRead && this.req.readableFlowing === null)
      this.req.resume();

    if (!this._headersSent) {
      this.flushHeaders();
    }

    this._writableEnded = true;

    if (this._trailers && this._stream && typeof this._stream.addTrailers === "function") {
      this._stream.addTrailers(this._trailers);
    }
    if (this._stream && typeof this._stream.end === "function") {
      if (typeof cb === "function") this._stream.once("finish", cb);
      this._stream.end(lastBuf === null ? undefined : lastBuf);
    } else {
      process.nextTick(() => {
        this._writableFinished = true;
        if (typeof cb === "function") cb();
        this.emit("finish");
        this.emit("close");
      });
    }
    return this;
  };

  Http2ServerResponse.prototype.destroy = function destroy(err) {
    if (this._destroyed || this._closed) return this;
    this._destroyed = true;
    if (this._stream) this._stream.destroy(err);
    else process.nextTick(() => this.emit("close"));
    return this;
  };

  Http2ServerResponse.prototype.setTimeout = setTimeout;

  Http2ServerResponse.prototype.createPushResponse = function createPushResponse(headers, callback) {
    if (typeof callback !== "function") {
      const err = new TypeError('The "callback" argument must be of type function');
      err.code = "ERR_INVALID_ARG_TYPE";
      throw err;
    }
    if (
      !this._stream ||
      this._stream.closed ||
      this._stream.destroyed ||
      typeof this._stream.pushStream !== "function"
    ) {
      const err = new Error("The stream has been destroyed");
      err.code = "ERR_HTTP2_INVALID_STREAM";
      queueMicrotask(() => callback(err));
      return;
    }
    this._stream.pushStream(headers || {}, {}, (err, pushStream) => {
      if (err) return callback(err);
      callback(null, new Http2ServerResponse(pushStream));
    });
  };

  Http2ServerResponse.prototype.writeContinue = function writeContinue() {
    if (this._headersSent || this._stream.closed || this._stream.destroyed) return false;
    this._stream.additionalHeaders({ ":status": 100 });
    return true;
  };
  Http2ServerResponse.prototype.writeEarlyHints = function writeEarlyHints(hints) {
    const links = earlyHints(hints);
    if (links) this._stream.additionalHeaders({ ...hints, link: links.join(", "), ":status": 103 });
  };

  for (const prototype of [Http2ServerRequest.prototype, Http2ServerResponse.prototype]) {
    for (const name of Object.keys(prototype)) {
      Object.defineProperty(prototype, name, { enumerable: false });
    }
  }
  target.Http2ServerRequest = Http2ServerRequest;
  target.Http2ServerResponse = Http2ServerResponse;

  return {
    wrapRequestResponse(stream, options) {
      if (
        !this.listenerCount("request") &&
        !this.listenerCount("connect") &&
        !this.listenerCount("checkContinue") &&
        !this.listenerCount("checkExpectation")
      )
        return;
      const Request = options?.Http2ServerRequest ?? Http2ServerRequest;
      const Response = options?.Http2ServerResponse ?? Http2ServerResponse;
      const req = new Request(stream, stream.headers, options, stream[Symbol.for("lexe.http2.raw")]);
      const res = new Response(stream, options);
      res.req = req;
      if (req.method === "CONNECT") {
        if (!this.emit("connect", req, res)) res.writeHead(405).end();
        return;
      }
      const expect = req.headers.expect;
      if (expect !== undefined) {
        if (/^100-continue$/i.test(expect)) {
          if (this.emit("checkContinue", req, res)) return;
          res.writeContinue();
        } else {
          if (!this.emit("checkExpectation", req, res)) res.writeHead(417).end();
          return;
        }
      }
      this.emit("request", req, res);
    },
  };
});
