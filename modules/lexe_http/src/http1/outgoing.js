// SPDX-License-Identifier: Apache-2.0
const token = /^[!#$%&'*+\-.^_`|~a-zA-Z0-9]+$/;
const invalidChar = /[^\t\x20-\x7e\x80-\xff]/;
const chunked = /(?:^|,)\s*chunked\s*(?:,|$)/i;
const closeToken = /(?:^|,)\s*close\s*(?:,|$)/i;
const headers = Symbol("headers");
const removed = Symbol("removed");
const unique = Symbol("uniqueHeaders");
const rawFields = Symbol("rawFields");
const sent = Symbol("sent");
const kSocket = Symbol("socket");

function validateHeaderName(name, label = "Header name") {
  if (typeof name !== "string" || !token.test(name))
    throw coded(TypeError, "ERR_INVALID_HTTP_TOKEN", `${label} must be a valid HTTP token ["${name}"]`);
}
function validateHeaderValue(name, value, kind = "header") {
  if (value === undefined)
    throw coded(TypeError, "ERR_HTTP_INVALID_HEADER_VALUE", `Invalid value "undefined" for header "${name}"`);
  if (invalidChar.test(value))
    throw coded(TypeError, "ERR_INVALID_CHAR", `Invalid character in ${kind} content ["${name}"]`);
}
function withoutStackTrace(validate) {
  return function (name, value) {
    try {
      return validate(name, value);
    } catch (error) {
      if (error instanceof TypeError && error.code) {
        error.stack = `${error.name} [${error.code}]: ${error.message}`;
      }
      throw error;
    }
  };
}
validateHeaderName.withoutStackTrace = withoutStackTrace(validateHeaderName);
validateHeaderValue.withoutStackTrace = withoutStackTrace(validateHeaderValue);
function headerKey(name) {
  if (typeof name !== "string") throw invalidType("name", "of type string", name);
  return name.toLowerCase();
}
function headersSent(verb) {
  return coded(Error, "ERR_HTTP_HEADERS_SENT", "Cannot " + verb + " headers after they are sent to the client");
}
function uniqueNames(input) {
  if (Array.isArray(input)) return new Set(input.map(headerKey));
}
function pairs(list) {
  if (!Array.isArray(list)) return Object.entries(list);
  if (Array.isArray(list[0])) return list;
  if (list.length % 2 !== 0)
    throw coded(TypeError, "ERR_INVALID_ARG_VALUE", "The argument 'headers' must have an even number of elements");
  const entries = [];
  for (let i = 0; i < list.length; i += 2) entries.push([list[i], list[i + 1]]);
  return entries;
}
function addHeaders(message, input) {
  const replace = new Set();
  for (const [name, value] of pairs(input)) {
    const key = headerKey(name);
    if (replace.has(key)) message.appendHeader(name, value);
    else message.setHeader(name, value);
    replace.add(key);
  }
}
function formatField(name, value, join, trailer = false) {
  validateHeaderName(name, trailer ? "Trailer name" : "Header name");
  if (Array.isArray(value)) {
    if (join) value = value.join("; ");
    else return value.map((item) => formatField(name, item, false, trailer)).join("");
  }
  validateHeaderValue(name, value, trailer ? "trailer" : "header");
  return name + ": " + value + "\r\n";
}

function OutgoingMessage(options) {
  if (!(this instanceof OutgoingMessage)) return new OutgoingMessage(options);
  Stream.call(this, { captureRejections: true });
  this.outputData = [];
  this.outputSize = 0;
  this.writable = true;
  this.destroyed = this.finished = this._closed = false;
  this._last = this._headerSent = this.chunkedEncoding = false;
  this.shouldKeepAlive = this.useChunkedEncodingByDefault = true;
  this.sendDate = this.strictContentLength = false;
  this._hasBody = true;
  this._trailer = "";
  this._header = this[kSocket] = null;
  this._contentLength = null;
  this._keepAliveTimeout = 0;
  this._defaultHeaders = true;
  this._highWaterMark = options?.highWaterMark ?? highWaterMark();
  this._corked = this[sent] = 0;
  this._needDrain = this._finished = false;
  this[headers] = Object.create(null);
  this[removed] = new Set();
  this[unique] = uniqueNames(options?.uniqueHeaders);
}
inherit(OutgoingMessage, Stream);
const outgoing = OutgoingMessage.prototype;
Object.defineProperties(outgoing, {
  socket: {
    get() {
      return this[kSocket];
    },
    set(value) {
      const previous = this[kSocket];
      if (value === previous) return;
      // Carry the message's corks across assignment and release only
      // those corks on the old socket, leaving the owner's corks intact.
      for (let i = 0; i < this._corked; i++) {
        value?.cork?.();
        previous?.uncork?.();
      }
      this[kSocket] = value;
    },
  },
  connection: {
    get() {
      return this.socket;
    },
    set(value) {
      this.socket = value;
    },
  },
  headersSent: {
    configurable: true,
    enumerable: true,
    get() {
      return !!this._header;
    },
  },
  writableObjectMode: {
    get() {
      return false;
    },
  },
  writableEnded: {
    get() {
      return this.finished;
    },
  },
  writableFinished: {
    get() {
      return this.finished && this.writableLength === 0;
    },
  },
  writableHighWaterMark: {
    get() {
      return this.socket?.writableHighWaterMark ?? this._highWaterMark;
    },
  },
  writableLength: {
    get() {
      return this.outputSize + (this.socket?.writableLength || 0);
    },
  },
  writableCorked: {
    get() {
      return this._corked;
    },
  },
  writableNeedDrain: {
    get() {
      return !this.destroyed && !this.finished && this._needDrain;
    },
  },
  closed: {
    get() {
      return this._closed;
    },
  },
  errored: {
    get() {
      return this._error;
    },
  },
  _headers: {
    configurable: true,
    get() {
      return this.getHeaders();
    },
    set(value) {
      this[headers] = Object.create(null);
      if (value) addHeaders(this, value);
    },
  },
  _headerNames: {
    configurable: true,
    get() {
      const names = Object.create(null);
      for (const [key, [name]] of Object.entries(this[headers])) names[key] = name;
      return names;
    },
  },
});
outgoing.setHeader = function (name, value) {
  if (this._header) throw headersSent("set");
  validateHeaderName(name);
  validateHeaderValue(name, value);
  this[headers][name.toLowerCase()] = [name, value];
  return this;
};
outgoing.setHeaders = function (input) {
  if (this._header) throw headersSent("set");
  if (!(input instanceof Map) && !(typeof Headers === "function" && input instanceof Headers))
    throw invalidType("headers", "an instance of Headers or Map", input);
  for (const [key, value] of input) this.setHeader(key, value);
  if (input.getSetCookie) {
    const items = input.getSetCookie();
    if (items.length) this.setHeader("Set-Cookie", items);
  }
  return this;
};
outgoing.appendHeader = function (name, value) {
  if (this._header) throw headersSent("append");
  validateHeaderName(name);
  const field = this[headers][name.toLowerCase()];
  if (!field) return this.setHeader(name, value);
  validateHeaderValue(name, value);
  if (!Array.isArray(field[1])) field[1] = [field[1]];
  if (Array.isArray(value)) field[1].push(...value);
  else field[1].push(value);
  return this;
};
outgoing.getHeader = function (name) {
  return this[headers][headerKey(name)]?.[1];
};
outgoing.hasHeader = function (name) {
  return Object.hasOwn(this[headers], headerKey(name));
};
outgoing.getHeaderNames = function () {
  return Object.keys(this[headers]);
};
outgoing.getRawHeaderNames = function () {
  return Object.values(this[headers]).map((h) => h[0]);
};
outgoing.getHeaders = function () {
  const result = Object.create(null);
  for (const [key, entry] of Object.entries(this[headers])) result[key] = entry[1];
  return result;
};
outgoing.removeHeader = function (name) {
  if (this._header) throw headersSent("remove");
  const key = headerKey(name);
  this[removed].add(key);
  if (key === "date") this.sendDate = false;
  delete this[headers][key];
};
outgoing.addTrailers = function (list) {
  let text = "";
  for (const [name, value] of pairs(list)) text += formatField(name, value, this[unique]?.has(headerKey(name)), true);
  this._trailer = text;
};
outgoing._implicitHeader = function () {
  throw coded(Error, "ERR_METHOD_NOT_IMPLEMENTED", "The _implicitHeader() method is not implemented");
};

// Commit default headers and framing together, after the caller has had
// the chance to override or remove them. An explicit zero is a known size.
outgoing._storeHeader = function (start) {
  const entries = this[headers];
  let text = start;
  if (this[rawFields]) {
    for (const [name, value] of this[rawFields]) text += formatField(name, value, false);
  } else {
    for (const [key, [name, value]] of Object.entries(entries))
      text += formatField(name, value, key === "cookie" || this[unique]?.has(key));
  }
  if (this.sendDate && !entries.date) text += "Date: " + new Date().toUTCString() + "\r\n";
  if (entries.connection) this.shouldKeepAlive = !closeToken.test(entries.connection[1]);
  if (entries["content-length"]) this._contentLength = Number(entries["content-length"][1]);
  if (entries["transfer-encoding"]) this.chunkedEncoding = chunked.test(entries["transfer-encoding"][1]);
  if (!this._hasBody && this.chunkedEncoding && (this.statusCode === 204 || this.statusCode === 304)) {
    this.chunkedEncoding = this.shouldKeepAlive = false;
  }
  const lengthKnown = this._contentLength !== null && !this[removed].has("content-length");
  const implicitChunk = this.useChunkedEncodingByDefault && !this[removed].has("transfer-encoding");
  if (
    !entries["transfer-encoding"] &&
    !entries["content-length"] &&
    this._hasBody &&
    !this.method &&
    (!this._defaultHeaders || (!implicitChunk && (!lengthKnown || !this.useChunkedEncodingByDefault)))
  ) {
    this.shouldKeepAlive = false;
  }
  if (!entries.connection && this._defaultHeaders && !this[removed].has("connection")) {
    if (this.shouldKeepAlive && !this._last && !this.maxRequestsOnConnectionReached) {
      text += "Connection: keep-alive\r\n";
      if (this._keepAliveTimeout && !entries["keep-alive"]) {
        text += "Keep-Alive: timeout=" + Math.trunc(this._keepAliveTimeout / 1000);
        if (this._maxRequestsPerSocket) text += ", max=" + this._maxRequestsPerSocket;
        text += "\r\n";
      }
    } else text += "Connection: close\r\n";
  }
  if (!this.shouldKeepAlive) this._last = true;
  if (!entries["transfer-encoding"] && !entries["content-length"] && this._hasBody && this._defaultHeaders) {
    if (this.useChunkedEncodingByDefault && lengthKnown && !entries.trailer)
      text += "Content-Length: " + this._contentLength + "\r\n";
    else if (implicitChunk) {
      this.chunkedEncoding = true;
      text += "Transfer-Encoding: chunked\r\n";
    }
  }
  if (!this.chunkedEncoding && entries.trailer)
    throw coded(Error, "ERR_HTTP_TRAILER_INVALID", "Trailers are invalid with this transfer encoding");
  this._header = text + "\r\n";
  if (entries.expect) this._send(empty);
};

function bytes(chunk, encoding) {
  if (typeof chunk === "string") return Buffer.from(chunk, encoding);
  if (chunk instanceof Uint8Array) return chunk;
  if (chunk === null) throw coded(TypeError, "ERR_STREAM_NULL_VALUES", "May not write null values to stream");
  throw invalidType("chunk", "of type string or an instance of Buffer or Uint8Array", chunk);
}
function emitClose(message) {
  if (message._closed) return;
  message._closed = true;
  message.emit("close");
}
function drainMessage() {
  const message = this._httpMessage;
  if (message && message.writableNeedDrain && !message.outputSize) {
    message._needDrain = false;
    message.emit("drain");
  }
}
outgoing.cork = function () {
  this._corked++;
  this.socket?.cork?.();
};
outgoing.uncork = function () {
  if (!this._corked) return;
  this._corked--;
  this.socket?.uncork?.();
};
outgoing.setTimeout = function (ms, cb) {
  if (cb) this.on("timeout", cb);
  if (this.socket) this.socket.setTimeout(ms);
  else this.once("socket", (socket) => socket.setTimeout(ms));
  return this;
};
outgoing[Symbol.for("nodejs.rejection")] = function (error) {
  this.destroy(error);
};
outgoing.destroy = function (err) {
  if (this.destroyed) return this;
  this.destroyed = true;
  this._error = err;
  if (this.socket) this.socket.destroy(err);
  else this.once("socket", (socket) => socket.destroy(err));
  return this;
};
outgoing.pipe = function () {
  this.emit("error", coded(Error, "ERR_STREAM_CANNOT_PIPE", "Cannot pipe, not readable"));
};
outgoing.flushHeaders = function () {
  if (!this._header) this._implicitHeader();
  this._send(empty);
};
outgoing._flush = function () {
  const socket = this.socket;
  if (!socket || this.destroyed) return;
  if (this.outputData.length) {
    const queued = this.outputData;
    this.outputData = [];
    this._onPendingData?.(-this.outputSize);
    this.outputSize = 0;
    socket.cork?.();
    for (const { data, callback } of queued) socket.write(data, callback);
    socket.uncork?.();
  }
  if (!socket.writableNeedDrain) drainMessage.call(socket);
};
outgoing._writeRaw = function (data, callback) {
  const socket = this.socket;
  if (!socket || (socket._httpMessage && socket._httpMessage !== this)) {
    this.outputData.push({ data, callback });
    this.outputSize += data.byteLength;
    this._onPendingData?.(data.byteLength);
    return this.outputSize < this.writableHighWaterMark;
  }
  // A parser error may already be flushing a terminal error response.
  // The original message can still be ended by a queued 'end' listener.
  if (socket.destroyed || socket.writableEnded) return false;
  return socket.write(data, callback);
};
outgoing._send = function (data, callback) {
  if (!this._headerSent) {
    this._headerSent = true;
    if (this._header) {
      const prefix = Buffer.from(this._header, "latin1");
      if (!data.byteLength) return this._writeRaw(prefix, callback);
      if (data.byteLength < 8192) data = Buffer.concat([prefix, data]);
      else this._writeRaw(prefix);
    }
  }
  return this._writeRaw(data, callback);
};

function failedWrite(message, callback, afterEnd) {
  const err = afterEnd
    ? coded(Error, "ERR_STREAM_WRITE_AFTER_END", "write after end")
    : coded(Error, "ERR_STREAM_DESTROYED", "Cannot call write after a stream was destroyed");
  const report = afterEnd && !message._closed && !message.destroyed;
  nextTick(() => {
    callback?.(err);
    if (report) message.emit("error", err);
  });
  return false;
}
function writeData(message, data, ending, callback) {
  const size = data.byteLength;
  const total = message[sent] + size;
  if (message.strictContentLength && message._hasBody && !message.chunkedEncoding) {
    const length = message.getHeader("content-length") ?? message._contentLength;
    if (length !== null && (total > Number(length) || (ending && total !== Number(length))))
      throw coded(
        Error,
        "ERR_HTTP_CONTENT_LENGTH_MISMATCH",
        `Response body's content-length of ${total} byte(s) does not match the content-length of ${length} byte(s) set in header`
      );
  }
  if (!message._header) {
    if (ending) message._contentLength = size;
    message._implicitHeader();
  }
  if (!message._hasBody) {
    if (message._rejectNonStandardBodyWrites && size)
      throw coded(
        Error,
        "ERR_HTTP_BODY_NOT_ALLOWED",
        "Adding content for this request method or response status is not allowed."
      );
    if (callback) nextTick(callback);
    return true;
  }
  message[sent] = total;
  if (message.socket?.cork && !message.socket.writableCorked) {
    const socket = message.socket;
    socket.cork();
    if (!ending) nextTick(() => socket.uncork());
  }
  if (size && message.chunkedEncoding) {
    message._send(Buffer.from(size.toString(16)));
    message._writeRaw(crlf);
    message._writeRaw(data);
    return message._writeRaw(crlf, callback);
  }
  if (ending && message._headerSent && !size) return true;
  return message._send(data, callback);
}
const crlf = Buffer.from("\r\n");
outgoing.write = function (chunk, encoding, callback) {
  if (typeof encoding === "function") {
    callback = encoding;
    encoding = undefined;
  }
  const data = bytes(chunk, encoding);
  if (this.finished || this.destroyed) return failedWrite(this, callback, this.finished);
  const accepted = writeData(this, data, false, callback);
  if (!accepted) this._needDrain = true;
  return accepted;
};
outgoing.end = function (chunk, encoding, callback) {
  if (typeof chunk === "function") {
    callback = chunk;
    chunk = undefined;
  } else if (typeof encoding === "function") {
    callback = encoding;
    encoding = undefined;
  }
  if (this.finished) {
    if (chunk != null) failedWrite(this, callback, true);
    else if (callback) {
      nextTick(callback, coded(Error, "ERR_STREAM_ALREADY_FINISHED", "Cannot call end after a stream was finished"));
    }
    return this;
  }
  if (this.destroyed) {
    if (callback) failedWrite(this, callback, false);
    return this;
  }
  const data = chunk == null ? empty : bytes(chunk, encoding);
  writeData(this, data, true);
  if (callback) this.once("finish", callback);
  this.finished = true;
  this._corked = 0;
  const finish = AsyncResource.bind(
    (err) => {
      if (err || this.destroyed || this._finished) return;
      this._finished = true;
      this.emit("prefinish");
      this.emit("finish");
      this._onFinish?.();
    },
    "HTTPWRITE",
    this
  );
  // A final zero-byte write is a barrier for the socket queue, including a
  // user-supplied Writable. Never report finish while writes are in flight.
  this._send(
    this.chunkedEncoding && this._hasBody ? Buffer.from("0\r\n" + this._trailer + "\r\n", "latin1") : empty,
    finish
  );
  const socket = this.socket;
  if (socket?.uncork) {
    for (let i = socket.writableCorked; i > 0; i--) socket.uncork();
  }
  return this;
};
