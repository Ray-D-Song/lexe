(function (proto, installFileResponses, retain, closeReader, discardRequest, { normalize, validators }, client) {
  const { invalidType, outOfRange, validateFunction } = validators;
  // Duplex owns readable buffering, encoding, flow mode and iteration. Native
  // events and inherited stream methods use the same listener table.
  const Duplex = typeof require === "function" && require("node:stream").Duplex;
  if (Duplex) Object.setPrototypeOf(proto, Duplex.prototype);

  // The native frame log carries only stream metadata. Allocate labels
  // on demand and keep session identities local to the current isolate.
  let debug;
  let logStream;
  if (Duplex && typeof process !== "undefined") {
    debug = require("node:util").debuglog("http2", (log) => { debug = log; });
    if (process.env.NODE_DEBUG_NATIVE?.split(/[,\s]+/).some(v => v === "*" || v.toLowerCase() === "http2")) {
      let seq = 0;
      const labels = new WeakMap();
      logStream = (stream, session, server) => {
        if (!labels.has(session)) labels.set(session, ++seq);
        const peer = `Http2Session ${server ? "server" : "client"} (${labels.get(session)})`;
        const serial = ++seq;
        const log = message => process._rawDebug(`HttpStream ${stream.id} (${serial}) [${peer}] ${message}`);
        if (stream.pending) stream.once("ready", () => log("reading starting"));
        else log("reading starting");
        stream.once("close", () => {
          log(`closed with code ${stream.rstCode}`);
          log("tearing down stream");
        });
      };
      const push = proto.push;
      proto.push = function pushFrame(chunk, encoding) {
        if (chunk !== null && labels.has(this.session)) {
          const role = this instanceof ServerHttp2Stream ? "server" : "client";
          process._rawDebug(`Http2Session ${role} (${labels.get(this.session)}) handling data frame for stream ${this.id}`);
        }
        return push.call(this, chunk, encoding);
      };
    }
  }

  let priorityWarned = false;
  function warnPriority(message) {
    if (priorityWarned) return;
    priorityWarned = true;
    if (typeof process !== "undefined") process.emitWarning(message, "DeprecationWarning", "DEP0194");
  }
  function requireStream(stream) {
    if (stream.destroyed || stream.closed)
      throw validators.coded(Error, "ERR_HTTP2_INVALID_STREAM", "The stream has been destroyed");
  }
  proto.priority = function priority() {
    warnPriority("http2Stream.priority is longer supported after priority signalling was deprecated in RFC 9113");
    requireStream(this);
  };

  const request = client.request;
  client.request = function (headers, options) {
    if (options?.weight !== undefined)
      warnPriority("Priority signaling has been deprecated as of RFC 9113.");
    const fields = normalize(headers, "request");
    if (Array.isArray(headers)) {
      // The array overload prepends any missing pseudo-headers.
      Object.defineProperty(fields, Symbol.for("lexe.http2.raw"), { value: true });
    }
    return options === undefined ? request.call(this, fields) : request.call(this, fields, options);
  };

  const close = proto.close;
  proto.close = function (code = 0, callback) {
    if (typeof code === "function") { callback = code; code = 0; }
    if (typeof code !== "number") throw invalidType("code", "of type number", code);
    if (!Number.isInteger(code)) throw outOfRange("code", "an integer", code);
    if (code < 0 || code > 0xffffffff) throw outOfRange("code", ">= 0 && <= 4294967295", code);
    if (callback !== undefined) validateFunction(callback);
    return callback ? close.call(this, code, callback) : close.call(this, code);
  };

  class ServerHttp2Stream {}
  class ClientHttp2Stream {}
  Object.setPrototypeOf(ServerHttp2Stream.prototype, proto);
  Object.setPrototypeOf(ClientHttp2Stream.prototype, proto);
  // Only the server side may initiate a response or send 1xx headers.
  for (const name of ["respond", "additionalHeaders", "pushStream", "writeHead", "addTrailers"]) {
    const descriptor = Object.getOwnPropertyDescriptor(proto, name);
    if (!descriptor) continue;
    if (name === "additionalHeaders") {
      const additional = descriptor.value;
      descriptor.value = function (headers) {
        requireStream(this);
        return additional.call(this, normalize(headers, "response"));
      };
    }
    if (name === "pushStream") {
      const push = descriptor.value;
      descriptor.value = function (headers, options, callback) {
        if (this.id && !(this.id & 1))
          throw validators.coded(Error, "ERR_HTTP2_NESTED_PUSH", "A push stream cannot initiate another push stream.");
        if (!this.pushAllowed)
          throw validators.coded(Error, "ERR_HTTP2_PUSH_DISABLED", "HTTP/2 client has disabled push streams");
        if (typeof options === "function") { callback = options; options = {}; }
        validateFunction(callback);
        return push.call(this, normalize(headers, "request"), options, callback);
      };
    }
    if (name === "respond") {
      const respond = descriptor.value;
      descriptor.value = function (headers, options) {
        headers = normalize(headers, "response");
        const status = Number(headers[":status"] ?? 200);
        if (!Number.isInteger(status) || status < 200 || status > 599) {
          const err = new RangeError("Invalid status code: " + status);
          err.code = "ERR_HTTP2_STATUS_INVALID";
          throw err;
        }
        if (headers[":status"] !== undefined) headers[":status"] = status;
        return respond.call(this, headers, options);
      };
    }
    Object.defineProperty(ServerHttp2Stream.prototype, name, descriptor);
    if (descriptor.configurable) delete proto[name];
  }
  const canPush = Object.getOwnPropertyDescriptor(proto, "pushAllowed").get;
  Object.defineProperty(ServerHttp2Stream.prototype, "pushAllowed", {
    get() { return canPush.call(this) && (this.id & 1) === 1 && this.session?.remoteSettings.enablePush !== false; },
  });
  installFileResponses(ServerHttp2Stream.prototype, retain, validators);
  const inspect = Symbol.for("nodejs.util.inspect.custom");
  const cleanup = Symbol("removeAbortListener");
  const streams = Symbol.for("lexe.http2.active");

  function drainUnusedRequest(stream) {
    // A response may finish before a POST has exhausted the receive window.
    // Keep explicit pause and pull-mode readers in control of the request.
    if (!stream.closed && !stream.destroyed && !stream.readableEnded &&
        !stream.readableDidRead && stream.readableFlowing === null) {
      stream.resume();
      discardRequest(stream);
    }
  }

  function onResponseFinish() {
    if (!this.readableEnded && this.readableFlowing === null) {
      setImmediate(drainUnusedRequest, this);
    }
  }

  Object.defineProperties(proto, {
    [Symbol.for("lexe.http2.init")]: {
      value(session, id, server, signal) {
        Object.setPrototypeOf(this, server ? ServerHttp2Stream.prototype : ClientHttp2Stream.prototype);
        if (Duplex) Duplex.call(this, { autoDestroy: false, decodeStrings: false, highWaterMark: this.writableHighWaterMark });
        if (Duplex && server) this.once("finish", onResponseFinish);
        this.session = session;
        this.id = id;
        debug?.("creating %s stream", server ? "server" : "client");
        logStream?.(this, session, server);
        if (Duplex && server && this.method === "HEAD" && id && !(id & 1)) {
          this._writableState.ended = true;
        }
        // A blocked reader cannot observe transport EOF until it resumes.
        // Wake it on actual session teardown, never on graceful close().
        if (!session[streams]) {
          const active = session[streams] = new Map();
          session.prependOnceListener("close", () => {
            for (const stream of active.values()) closeReader(stream, session[Symbol.for("lexe.http2.shutdown")]);
            active.clear();
          });
        }
        session[streams].set(server ? id : this, this);
        if (!server && session.encrypted) {
          this.once("response", headers => {
            if (headers[":status"] !== 421 || !this.sentHeaders) return;
            const authority = this.sentHeaders[":authority"] ?? this.sentHeaders.host;
            try {
              const origin = new URL("https://" + authority).origin;
              session.originSet = session.originSet?.filter(item => item !== origin);
            } catch {}
          });
        }
        if (signal) {
          const abort = () => {
            const error = new Error("The operation was aborted", { cause: signal.reason });
            error.name = "AbortError";
            error.code = "ABORT_ERR";
            this.destroy(error);
          };
          if (signal.aborted) process.nextTick(abort);
          else {
            signal.addEventListener("abort", abort, { once: true });
            this[cleanup] = () => signal.removeEventListener("abort", abort);
          }
        }
      },
    },
    [Symbol.for("lexe.http2.release")]: {
      value() {
        this.session[streams].delete(this instanceof ServerHttp2Stream ? this.id : this);
        if (this.session.closed) this.session[Symbol.for("lexe.http2.detach")]?.();
        if (Duplex && this.destroyed) this._destroy(null, () => {});
        this[cleanup]?.();
        this[cleanup] = undefined;
      },
    },
    bufferSize: { get() { return this.writableLength; } },
    pending: { get() { return this.id === undefined; } },
    state: {
      get() {
        if (this.closed) return {};
        const localClose = Number(this.writableEnded);
        const remoteClose = Number(this.readableEnded);
        return {
          state: this.pending ? 1 : localClose ? 5 : remoteClose ? 6 : 2,
          weight: 16,
          sumDependencyWeight: 0,
          localClose,
          remoteClose,
          localWindowSize: this.session.localSettings?.initialWindowSize ?? 65535,
        };
      },
    },
    [inspect]: {
      value(depth, options, inspectValue) {
        const state = { id: this.id, closed: this.closed, destroyed: this.destroyed, state: this.state,
          readableState: this._readableState, writableState: this._writableState };
        return "Http2Stream {\n" + Object.entries(state)
          .map(([key, val]) => "  " + key + ": " + inspectValue(val, { ...options, depth: 0, customInspect: false }))
          .join(",\n") + "\n}";
      },
    },
  });
  return !!Duplex;
})
