(function (proto, installFileResponses, retain) {
  // Keep the native emitter and I/O methods on Http2Stream. The stream
  // prototypes supply the standard Duplex state, pipe and iteration APIs.
  let Duplex;
  if (typeof require === "function") {
    Duplex = require("node:stream").Duplex;
    Object.setPrototypeOf(proto, Duplex.prototype);
  }

  class ServerHttp2Stream {}
  class ClientHttp2Stream {}
  Object.setPrototypeOf(ServerHttp2Stream.prototype, proto);
  Object.setPrototypeOf(ClientHttp2Stream.prototype, proto);
  // Only the server side may initiate a response or send 1xx headers.
  for (const name of ["respond", "additionalHeaders", "pushStream", "writeHead", "addTrailers"]) {
    const descriptor = Object.getOwnPropertyDescriptor(proto, name);
    if (!descriptor) continue;
    Object.defineProperty(ServerHttp2Stream.prototype, name, descriptor);
    if (descriptor.configurable) delete proto[name];
  }
  installFileResponses(ServerHttp2Stream.prototype, retain);
  const inspect = Symbol.for("nodejs.util.inspect.custom");
  const cleanup = Symbol("removeAbortListener");

  Object.defineProperties(proto, {
    [Symbol.for("lexe.http2.init")]: {
      value(session, id, server, signal) {
        Object.setPrototypeOf(this, server ? ServerHttp2Stream.prototype : ClientHttp2Stream.prototype);
        if (Duplex) Duplex.call(this, { autoDestroy: false, highWaterMark: this.writableHighWaterMark });
        this.session = session;
        this.id = id;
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
        this[cleanup]?.();
        this[cleanup] = undefined;
      },
    },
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
})
