// SPDX-License-Identifier: Apache-2.0
// Shared HTTP/1 protocol state. The parser never calls back into JS while
// holding a reference to socket data. Dispatch the recorded spans in order.
const { coded, invalidType, outOfRange, validateFunction, validateNumber } = validators;
const { Stream, Readable, getDefaultHighWaterMark } = require("node:stream");
const { EventEmitter } = require("node:events");
const { AsyncResource } = require("node:async_hooks");
const channel = process.getBuiltinModule("diagnostics_channel")?.channel ?? (() => ({ hasSubscribers: false }));
const net = require("node:net");
const { nextTick } = process;
let debugHttp;
function logHttp(message) {
  debugHttp ??= require("node:util").debuglog("http", (log) => { debugHttp = log; });
  debugHttp(message);
}
const { Buffer } = require("node:buffer");
const empty = Buffer.alloc(0);
const resource = Symbol("asyncResource");
const created = channel("http.client.request.created");
const startRequest = channel("http.client.request.start");
const requestError = channel("http.client.request.error");
const gotResponse = channel("http.client.response.finish");
const serverRequest = channel("http.server.request.start");
const sentResponse = channel("http.server.response.finish");
const serverResponseCreated = channel("http.server.response.created");

function inherit(ctor, base) {
  Object.setPrototypeOf(ctor, base);
  Object.setPrototypeOf(ctor.prototype, base.prototype);
}
function highWaterMark() {
  return getDefaultHighWaterMark(false);
}
function validateBoolean(value, name) {
  if (value !== undefined && typeof value !== "boolean") throw invalidType(name, "of type boolean", value);
}
function integer(value, name, min = 0) {
  if (value === undefined) return;
  if (typeof value !== "number") throw invalidType(name, "of type number", value);
  if (!Number.isInteger(value)) throw outOfRange(name, "an integer", value);
  return validateNumber(value, name, min, Number.MAX_SAFE_INTEGER);
}
function parserOptions(opts) {
  integer(opts.maxHeaderSize, "maxHeaderSize");
  validateBoolean(opts.insecureHTTPParser, "options.insecureHTTPParser");
  validateBoolean(opts.joinDuplicateHeaders, "joinDuplicateHeaders");
}
function resetError(message = "socket hang up") {
  return coded(Error, "ECONNRESET", message);
}

let idleLimit = 1000;
const idleParsers = [];
function noop() {}
http.setMaxIdleHTTPParsers = function setMaxIdleHTTPParsers(max) {
  if (max === undefined) throw invalidType("max", "of type number", max);
  integer(max, "max", 1);
  idleLimit = max;
  if (idleParsers.length > max) idleParsers.length = max;
};

function createParser(socket, owner, server, handlers) {
  const entry = idleParsers.pop() || { native: allocateParser(), parser: {} };
  const { native, parser } = entry;
  const lenient = owner.insecureHTTPParser ?? process.execArgv.includes("--insecure-http-parser");
  native.reset(
    server,
    !server && owner.method === "HEAD",
    !server && owner.method === "CONNECT",
    lenient,
    owner.maxHeaderSize || http.maxHeaderSize
  );
  let stopped = false;
  Object.assign(parser, {
    socket,
    incoming: null,
    outgoing: server ? null : owner,
    maxHeaderPairs: typeof owner.maxHeadersCount === "number" ? 2 * owner.maxHeadersCount : 2000,
    close() {
      if (stopped) return;
      stopped = true;
      if (socket.parser === parser) socket.parser = null;
      parser.socket = parser.incoming = parser.outgoing = null;
      parser.free?.();
      delete parser.free;
      parser.close = parser.execute = parser.resume = noop;
      if (idleParsers.length < idleLimit) idleParsers.push(entry);
    },
    resume() {
      if (!stopped) socket.resume?.();
    },
    execute(chunk) {
      if (stopped) return;
      const events = chunk === undefined ? native.execute() : native.execute(chunk);
      for (let i = 0; !stopped && i < events.length; i++) {
        const part = events[i];
        if (part === true) {
          handlers.begin?.();
        } else if (typeof part === "number") {
          const message = parser.incoming;
          const size = events[++i];
          if (server && message) {
            message._bodyLength += size;
            if (message._bodyLength > owner.maxBodySize) {
              handlers.error(coded(Error, "ERR_HTTP_BODY_TOO_LARGE", "Request body too large"));
              return;
            }
          }
          if (!message || message._dumped || message.destroyed) continue;
          const data = chunk.subarray(part, part + size);
          const ok = message[resource].runInAsyncScope(message.push, message, data);
          if (!ok && !message._dumped) socket.pause?.();
        } else if (Array.isArray(part)) {
          const message = parser.incoming;
          if (message) {
            message.once("end", () => {
              if (parser.incoming === message) parser.incoming = null;
            });
            message.complete = true;
            if (part.length) message._addHeaderLines(part, limit(part));
            message[resource].runInAsyncScope(message.push, message, null);
            if (!socket._paused) socket.resume?.();
          }
          handlers.complete?.(message);
        } else {
          const Ctor = server ? owner[incomingClass] : IncomingMessage;
          const message = new Ctor(socket);
          message.httpVersionMajor = part.major;
          message.httpVersionMinor = part.minor;
          message.httpVersion = part.major + "." + part.minor;
          message.upgrade = part.upgrade;
          if (server) {
            message.url = part.target;
            message._bodyLength = 0;
            message.method = part.method;
          } else {
            message.statusCode = part.status;
            message.statusMessage = part.target;
          }
          message.joinDuplicateHeaders = !!owner.joinDuplicateHeaders;
          message._addHeaderLines(part.fields, limit(part.fields));
          parser.incoming = message;
          if (part.upgrade) {
            const head = chunk.subarray(events.bytesParsed);
            parser.close();
            handlers.upgrade(message, head);
            return;
          }
          try {
            if (!handlers.headers(message, part.keepAlive)) parser.incoming = null;
          } catch (err) {
            // Preserve subsequent body/end events if uncaughtException is handled.
            nextTick(() => {
              throw err;
            });
          }
        }
      }
      if (!stopped && events.code) {
        const reason = events.reason || "";
        const error = coded(Error, events.code, "Parse Error" + (reason ? ": " + reason : ""));
        Object.assign(error, { reason, bytesParsed: events.bytesParsed, rawPacket: chunk });
        handlers.error(error);
      }
    },
  });
  function limit(fields) {
    return parser.maxHeaderPairs > 0 ? Math.min(fields.length, parser.maxHeaderPairs) : fields.length;
  }
  return (socket.parser = parser);
}

const singleton = new Set([
  "age",
  "authorization",
  "content-length",
  "content-type",
  "etag",
  "expires",
  "from",
  "host",
  "if-modified-since",
  "if-unmodified-since",
  "last-modified",
  "location",
  "max-forwards",
  "proxy-authorization",
  "referer",
  "retry-after",
  "server",
  "user-agent",
]);
const incomingClass = Symbol("IncomingMessage");
const responseClass = Symbol("ServerResponse");

function IncomingMessage(socket) {
  Readable.call(this, { highWaterMark: socket?.readableHighWaterMark });
  this.client = this.socket = socket;
  this.httpVersion = this.httpVersionMajor = this.httpVersionMinor = null;
  this.complete = this.aborted = this._dumped = this._consuming = false;
  this.rawHeaders = [];
  this.rawTrailers = [];
  this.joinDuplicateHeaders = undefined;
  this.url = "";
  this.method = this.statusCode = this.statusMessage = null;
  this.upgrade = null;
  this[resource] = null;
}
inherit(IncomingMessage, Readable);
Object.defineProperty(IncomingMessage.prototype, "connection", {
  get() {
    return this.socket;
  },
  set(value) {
    this.socket = value;
  },
});
const storedFields = Object.create(null);
for (const key of ["headers", "trailers", "headersDistinct", "trailersDistinct"]) {
  const store = (storedFields[key] = Symbol(key));
  const raw = key.startsWith("headers") ? "rawHeaders" : "rawTrailers";
  const distinct = key.endsWith("Distinct");
  Object.defineProperty(IncomingMessage.prototype, key, {
    enumerable: false,
    get() {
      if (this[store] !== undefined) return this[store];
      const lines = this[raw],
        object = {};
      for (let i = 0; i < lines.length; i += 2) {
        const name = lines[i].toLowerCase(),
          value = lines[i + 1];
        if (!Object.hasOwn(object, name)) {
          Object.defineProperty(object, name, {
            value: distinct || name === "set-cookie" ? [value] : value,
            writable: true,
            enumerable: true,
            configurable: true,
          });
        } else if (distinct || name === "set-cookie") object[name].push(value);
        else if (this.joinDuplicateHeaders || !singleton.has(name))
          object[name] += (name === "cookie" ? "; " : ", ") + value;
      }
      return (this[store] = object);
    },
    set(value) {
      this[store] = value;
    },
  });
}

IncomingMessage.prototype._addHeaderLines = function (lines, n) {
  const trailers = this.complete;
  this[trailers ? "rawTrailers" : "rawHeaders"] = n === lines.length ? lines : lines.slice(0, n);
  for (const key of trailers ? ["trailers", "trailersDistinct"] : ["headers", "headersDistinct"]) {
    const existing = this[storedFields[key]];
    if (existing !== undefined) {
      this[key] = undefined;
      const added = this[key];
      for (const name of Object.keys(added))
        Object.defineProperty(existing, name, {
          value: added[name],
          writable: true,
          configurable: true,
          enumerable: true,
        });
      this[key] = existing;
    }
  }
};
IncomingMessage.prototype.setTimeout = function (ms, cb) {
  if (cb) this.on("timeout", cb);
  this.socket.setTimeout(ms);
  return this;
};
IncomingMessage.prototype._read = function () {
  this._consuming = true;
  if (!this.complete) this.socket?.resume?.();
};
IncomingMessage.prototype._destroy = function (err, cb) {
  if (!this.complete || !this.readableEnded) {
    this.aborted = true;
    this.emit("aborted");
    if (this.socket && !this.socket.destroyed && !this.socket._closeEmitted) this.socket.destroy(err);
  }
  nextTick(() => cb(this.listenerCount("error") ? err : null));
};
IncomingMessage.prototype._dump = function () {
  if (this._dumped) return;
  this._dumped = true;
  if (!this.complete) this.socket?.resume?.();
  this.removeAllListeners("data");
  this.resume();
};
