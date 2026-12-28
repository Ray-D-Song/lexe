(function () {
  "use strict";

  function build(createHandle, net, validators) {
    const { invalidType, outOfRange, coded, validateFunction } = validators;
    const { Duplex } = require("node:stream");

    const resources = new WeakMap();
    function provider(type, parent) {
      if (!globalThis.invokeAsyncHook) return;
      const { AsyncResource } = require("node:async_hooks");
      return new AsyncResource(type, {
        requireManualDestroy: true,
        triggerAsyncId: parent?.asyncId(),
      });
    }
    function complete(request, fn, receiver, ...args) {
      if (!request) return Reflect.apply(fn, receiver, args);
      try {
        return request.runInAsyncScope(fn, receiver, ...args);
      } finally {
        request.emitDestroy();
      }
    }

    function Socket(options) {
      if (!(this instanceof Socket)) return new Socket(options);
      const opts = typeof options === "number" ? { fd: options } : options || {};
      for (const key of ["objectMode", "readableObjectMode", "writableObjectMode"]) {
        if (opts[key])
          throw coded(
            TypeError,
            "ERR_INVALID_ARG_VALUE",
            `The property 'options.${key}' is not supported. Received ${opts[key]}`
          );
      }
      if (opts.fd !== undefined) {
        if (typeof opts.fd !== "number") throw invalidType("options.fd", "of type number", opts.fd);
        if (!Number.isInteger(opts.fd) || opts.fd < 0 || opts.fd > 0x7fffffff)
          throw outOfRange("options.fd", ">= 0 and <= 2147483647", opts.fd);
      }
      const superOpts = {
        allowHalfOpen: opts.allowHalfOpen === true,
        readable: opts.readable !== false,
        writable: opts.writable !== false,
        // The socket emits its own `close`; Duplex must not add one.
        emitClose: false,
        autoDestroy: true,
        // Writable queues strings in their original encoding. Convert at the
        // transport boundary, including writes batched while corked.
        decodeStrings: false,
      };
      if (typeof opts.highWaterMark === "number") {
        superOpts.highWaterMark = opts.highWaterMark;
      }
      if (typeof opts.readableHighWaterMark === "number") {
        superOpts.readableHighWaterMark = opts.readableHighWaterMark;
      }
      if (typeof opts.writableHighWaterMark === "number") {
        superOpts.writableHighWaterMark = opts.writableHighWaterMark;
      }
      Duplex.call(this, superOpts);

      // A subclass (`tls.TLSSocket`) supplies its own backend through the
      // static `_createHandle`, so one glue class serves both. An explicit
      // `_handleFactory` wraps an already-built native handle (how `tls.connect`
      // hands its TLS backend to the object returned to the caller).
      const makeHandle = opts._handleFactory || this.constructor._createHandle || createHandle;
      this._makeHandle = makeHandle;
      this._handle = opts.handle || makeHandle(opts);
      if (opts._acceptedTransport) {
        resources.set(this, { socket: provider(opts._acceptedTransport) });
      }
      this._noDelay = false;
      this._keepAlive = false;
      this._keepAliveDelay = 0;
      if (!opts.handle && this._handle && typeof this._handle.setOwner === "function") {
        this._handle.setOwner(this);
      }
      // The native driver emits its own `close` when the transport ends.
      // Remember that so `_destroy` does not emit a second one.
      this._closeEmitted = false;
      this.timeout = undefined;
      this._timeoutTimer = null;
      this._bindAbortSignal(opts.signal);

      this.connecting = false;
      this._pending = !opts.handle && opts.fd === undefined;
      this.allowHalfOpen = opts.allowHalfOpen === true;
      this._bytesRead = 0;
      this._bytesFlushed = 0;
      const onread = opts.onread;
      if (
        onread &&
        typeof onread.callback === "function" &&
        (onread.buffer instanceof Uint8Array || typeof onread.buffer === "function")
      ) {
        const { buffer, callback } = onread;
        // The native reader takes at most this many bytes per read. Keep
        // the caller-owned view in JS, never across an asynchronous borrow.
        this._nextReadSize = () => {
          const view = typeof buffer === "function" ? buffer() : buffer;
          if (!(view instanceof Uint8Array) || view.byteLength === 0) {
            throw new TypeError("onread.buffer must supply a non-empty Uint8Array");
          }
          this._readView = view;
          return view.byteLength;
        };
        this._readCallback = callback;
      }

      // `pause()` stops the native loop; `resume()` must restart it. Node only
      // calls `_read` when it wants data, which never happens if the loop is
      // parked, so wake it explicitly on resume.
      this.on("pause", () => {
        if (this._handle && typeof this._handle.pauseReading === "function") {
          this._handle.pauseReading();
        }
      });
      this.on("resume", () => {
        if (!this.destroyed && !this._unref && !this.pending && !this._readableState.ended) this._handle?.ref?.();
        if (this._handle && typeof this._handle.resumeReading === "function") {
          this._handle.resumeReading();
        }
      });
      if (opts.fd !== undefined) {
        this.fd = opts.fd;
        if (!this._handle.adoptFd?.(opts.fd)) this._stdioFd = opts.fd;
      }
      if (opts.handle && opts.readable !== false) this._handle.readStart?.();
      this.on("end", () => {
        if (!this.allowHalfOpen) this._onReadableStreamEnd();
      });
    }

    function writeAfterFIN(chunk, encoding, callback) {
      if (!this.writableEnded) return Duplex.prototype.write.call(this, chunk, encoding, callback);
      const cb = typeof encoding === "function" ? encoding : callback;
      const err = coded(Error, "EPIPE", "This socket has been ended by the other party");
      if (typeof cb === "function") process.nextTick(cb, err);
      this.destroy(err);
      return false;
    }

    function bytes(chunk, encoding) {
      if (typeof chunk !== "string") return chunk;
      if (encoding === "buffer")
        throw coded(TypeError, "ERR_INVALID_ARG_TYPE", "Second argument must be a buffer");
      return Buffer.from(chunk, encoding);
    }

    class SocketMethods extends Duplex {
      // Only native events represent a transport state transition. An
      // application may emit its own events with the same names.
      _onSocketEvent(event, ...args) {
        if (event === "close") {
          const hadError = args[0];
          this._removeAbortListener?.();
          this._closeEmitted = true;
          this._pending = true;
          this.connecting = false;
          this._clearTimeout();
          if (hadError && !this.destroyed) {
            this.destroy();
          }
        } else if (event === "error" && args[0]?.syscall) {
          // A user's error handler may destroy synchronously, before the
          // native read loop gets a chance to report close(hadError).
          this._hadSocketError = true;
        } else if (event === "connect") {
          this._hadSocketError = false;
          this.connecting = false;
          this._pending = false;
          if (this.isPaused() && !this.listenerCount("readable") && this._handle?.pauseReading) {
            this._handle.pauseReading();
            this._handle.unref();
          }
          if (this._connectNoDelay) this.setNoDelay(true);
          if (this._connectKeepAlive) this.setKeepAlive(true, this._connectKeepAliveDelay);
          this._resetTimeout();
        }
        const state = resources.get(this);
        if (state) {
          if (event === "lookup" && state.lookup) {
            const request = state.lookup;
            state.lookup = null;
            return complete(request, this.emit, this, event, ...args);
          }
          if (event === "connect" && state.connect) {
            const request = state.connect;
            state.connect = null;
            return complete(request, this.emit, this, event, ...args);
          }
          if (event === "close") {
            resources.delete(this);
            state.lookup?.emitDestroy();
            state.connect?.emitDestroy();
            return complete(state.socket, this.emit, this, event, ...args);
          }
        }
        return this.emit(event, ...args);
      }
      get [Symbol.for("lexe.net.asyncId")]() {
        return resources.get(this)?.socket?.asyncId();
      }

      [Symbol.for("lexe.ipc.handle")]() {
        return ["socket", this._handle?.fd];
      }

      [Symbol.for("lexe.ipc.release")](peer, seq) {
        if (seq !== undefined) this.server?.[Symbol.for("lexe.ipc.track")]?.(peer, seq);
        this._handle?.releaseForTransfer?.();
        this._handle = null;
        this._pending = true;
        this.readable = this.writable = false;
      }

      _clearTimeout() {
        if (this._timeoutTimer !== null) {
          globalThis.clearTimeout(this._timeoutTimer);
          this._timeoutTimer = null;
        }
      }

      _onTimeout() {
        if (this.destroyed) return;
        const queued = this._handle?.writeQueueSize || 0;
        if (queued && queued < this._writeQueueSize) {
          this._writeQueueSize = queued;
          this._resetTimeout();
          return;
        }
        this.emit("timeout");
      }

      _resetTimeout() {
        this._clearTimeout();
        if (this.timeout > 0 && !this.destroyed) {
          const delay = Math.min(Math.trunc(this.timeout), 2147483647);
          this._timeoutTimer = globalThis.setTimeout(() => {
            this._timeoutTimer = null;
            this._onTimeout();
          }, delay);
          if (this._timeoutTimer && typeof this._timeoutTimer.unref === "function") {
            this._timeoutTimer.unref();
          }
        }
      }

      // Count native reads once. User calls to Readable.push() can add
      // buffered data but never constitute network traffic.
      _onSocketData(chunk, encoding) {
        const socket = resources.get(this)?.socket;
        if (socket) return socket.runInAsyncScope(this._pushData, this, chunk, encoding);
        return this._pushData(chunk, encoding);
      }

      _pushData(chunk, encoding) {
        if (chunk !== null && chunk !== undefined && chunk.length > 0) {
          this._bytesRead += chunk.length;
          this._resetTimeout();
          if (this._readCallback && this._readView) {
            const view = this._readView;
            this._readView = null;
            view.set(chunk);
            if (this._readCallback(chunk.length, view) === false) this.pause();
            return !this.isPaused();
          }
        }
        return this.push(chunk, encoding);
      }

      // --- Duplex read hooks ------------------------------------------------
      // The native loop drives `push` directly as bytes arrive. `_read` only
      // tells the handle "the consumer drained, carry on". Returning from a
      // paused loop happens through `resumeReading`, which wakes the native
      // reader without pulling bytes through a second buffer.

      // onread delivers directly into a caller-owned buffer, bypassing
      // Readable's queue. A subsequent read must wake a parked transport
      // even if the stream is still marked as reading.
      read(size) {
        if (this._readCallback && !this.connecting && !this.destroyed) this._handle?.resumeReading?.();
        return super.read(size);
      }

      pause() {
        if (this._readCallback && !this.connecting && !this.destroyed) this._handle?.pauseReading?.();
        return super.pause();
      }

      resume() {
        if (this._readCallback && !this.connecting && !this.destroyed) this._handle?.resumeReading?.();
        return super.resume();
      }

      end(data, encoding, callback) {
        super.end(data, encoding, callback);
        return this;
      }

      _read(size) {
        const handle = this._handle;
        if (!handle) return;
        // Data is delivered by the native read loop calling `push`; `_read`
        // only tells that loop "the consumer drained, continue". Pulling here
        // as well would create a second data path.
        if (typeof handle.resumeReading === "function") handle.resumeReading();
      }

      _onReadableStreamEnd() {
        this.write = writeAfterFIN;
      }

      _writev(entries, callback) {
        const chunks = entries.map(({ chunk, encoding }) => bytes(chunk, encoding));
        this._write(Buffer.concat(chunks), "buffer", callback);
      }

      _write(chunk, encoding, callback) {
        const data = bytes(chunk, encoding);
        this._writingBytes = data.length;
        this._writeBytes(data, (err) => {
          this._writingBytes = 0;
          if (!err) this._bytesFlushed += data.length;
          callback(err);
        });
      }

      _writeBytes(chunk, callback) {
        if (this._stdioFd !== undefined) {
          try {
            const { writeSync } = require("node:fs");
            let offset = 0;
            while (offset < chunk.length) {
              const sent = writeSync(this._stdioFd, chunk, offset, chunk.length - offset);
              if (!sent) throw coded(Error, "EIO", "write EIO");
              offset += sent;
            }
          } catch (error) {
            callback(error);
            return;
          }
          callback();
          return;
        }
        const handle = this._handle;
        if (!handle) {
          callback(coded(Error, "ERR_SOCKET_CLOSED", "Socket is closed"));
          return;
        }
        // Before the native writer exists there is nowhere to put these bytes.
        // Hold the callback instead of calling into the handle: `Writable` only
        // runs one `_write` at a time, so every later chunk waits in
        // `_writableState` with correct `writableLength`, ordering and
        // backpressure. `_onWritesReady` re-enters once the transport attaches.
        if (handle.destroyed) {
          callback(coded(Error, "EBADF", "write EBADF"));
          return;
        }
        if (!handle.transportAttached) {
          this._pendingWrite = { chunk, callback };
          return;
        }
        const bytes = chunk.length;
        this._writeQueueSize = bytes;
        if (this._readableState.ended && !this._unref) handle.ref?.();
        this._resetTimeout();
        const onWriteDone = (err) => {
          this._resetTimeout();
          callback(err);
          if (this._readableState.ended && !this.writableLength && !this.writableEnded) handle.unref?.();
        };
        try {
          const written = handle.tryWrite?.(chunk) || 0;
          if (written < bytes) {
            const socket = resources.get(this)?.socket;
            const write = socket && provider("WRITEWRAP", socket);
            try {
              handle.write(
                written ? chunk.subarray(written) : chunk,
                write ? (err) => complete(write, onWriteDone, this, err) : onWriteDone
              );
            } catch (error) {
              write?.emitDestroy();
              throw error;
            }
            return;
          }
        } catch (err) {
          callback(err || new Error("Socket write failed"));
          return;
        }
        // Exceptions thrown by user callbacks are not write errors. Never
        // invoke the Writable completion callback a second time.
        onWriteDone();
      }

      // The native driver attached a writer; flush the write we held back.
      _onWritesReady() {
        if (this.connecting && !this.encrypted) {
          if (this._pendingWrite) this.once("connect", this._onWritesReady);
          return;
        }
        this._pending = false;
        const pending = this._pendingWrite;
        if (!pending) return;
        this._pendingWrite = null;
        this._writeBytes(pending.chunk, pending.callback);
      }

      _final(callback) {
        const handle = this._handle;
        if (!this.connecting && this.pending && !handle?.transportAttached) {
          this.push(null);
          this.read(0);
          handle?.unref?.();
        } else if (handle && typeof handle.end === "function") {
          const socket = resources.get(this)?.socket;
          if (socket && !this._readableState.ended && handle.transportAttached) {
            const shutdown = provider("SHUTDOWNWRAP", socket);
            try {
              return handle.end((err) => complete(shutdown, callback, this, err));
            } catch (error) {
              shutdown?.emitDestroy();
              throw error;
            }
          }
          handle.end();
        }
        callback();
      }

      _destroy(err, callback) {
        this._removeAbortListener?.();
        this._clearTimeout();
        this.connecting = false;
        // A write still held back because the transport never attached can
        // never complete: fail it the way Node does instead of dropping it.
        const pending = this._pendingWrite;
        this._pendingWrite = null;
        if (pending) {
          const reason =
            err ||
            coded(Error, "ERR_SOCKET_CLOSED_BEFORE_CONNECTION", "Socket closed before the connection was established");
          process.nextTick(() => pending.callback(reason));
        }
        // Duplex reports the error through callback. Passing it to the
        // transport too would emit it twice on an attached socket.
        this._handle?.destroy?.();
        callback(err);
        // `emitClose: false` above means Duplex adds no `close` of its own. The
        // native side only emits one while it still owns this object, and
        // `handle.destroy()` drops that link first, so emit here. Deferred like
        // Node, so a listener attached right after `destroy()` still sees it.
        if (!this._closeEmitted) {
          this._closeEmitted = true;
          const failed = !!err || !!this._hadSocketError;
          const close = () => this._onSocketEvent("close", failed);
          if (this._tlsTransferred) process.nextTick(() => setImmediate(close));
          else process.nextTick(close);
        }
      }

      _takeBufferedInput(size) {
        // Transport ownership has already moved. read() would emit a data
        // event on the old socket and hand those bytes to two consumers.
        const state = this._readableState;
        const bytes = require("node:stream").Readable._fromList(size, state);
        if (bytes) state.length -= bytes.length;
        return bytes;
      }

      _onEof() {
        if (this._readableState?.ended) return;
        // EOF is a native read completion too. Deliver it inside the same
        // TCPWRAP, PIPEWRAP or TLSWRAP scope as the preceding payloads.
        this._onSocketData(null);
        // Flush an empty stream without forcing a paused consumer into
        // flowing mode. Buffered bytes belong to the next read or resume.
        if (!this.readableLength) this.read(0);
        // Half-open and paused sockets may wait indefinitely for user code.
        // Otherwise the queued 'end' will finish the writer. Keep the handle
        // alive through shutdown (including TLS close_notify) and 'close'.
        if ((this.allowHalfOpen || this.readableLength) && !this.writableLength && !this.writableEnded)
          this._handle?.unref();
      }

      _onClose(hadError, handle = this._handle) {
        // The same Duplex can already own a new connection by the time
        // the previous transport finishes shutting down.
        if (this._closeEmitted || this._handle !== handle) return;
        this.connecting = false;
        this._clearTimeout();
        const close = () => {
          if (this._closeEmitted || this._handle !== handle) return;
          this._closeEmitted = true;
          this._onSocketEvent("close", !!hadError);
        };
        // The transport may already be gone while push(null) and _final
        // still have end/finish queued. An explicit destroy can preempt
        // either wait and owns close in that case.
        const afterEnd = () => {
          if (this._closeEmitted || this._handle !== handle) return;
          if (!hadError && !this.destroyed && this._writableState?.ending && !this.writableFinished) {
            this.once("finish", close);
          } else {
            close();
          }
        };
        if (!hadError && !this.destroyed && this._readableState?.ended && !this.readableEnded) {
          this.once("end", () => process.nextTick(afterEnd));
        } else {
          process.nextTick(afterEnd);
        }
      }

      // --- public surface ---------------------------------------------------

      _bindAbortSignal(signal) {
        if (signal === undefined) return;
        if (
          typeof signal?.aborted !== "boolean" ||
          typeof signal.addEventListener !== "function" ||
          typeof signal.removeEventListener !== "function"
        ) {
          const error = new TypeError('The "signal" option must be an AbortSignal');
          error.code = "ERR_INVALID_ARG_TYPE";
          throw error;
        }
        this._removeAbortListener?.();
        const abort = () => {
          if (this.destroyed) return;
          const err = new Error("The operation was aborted", { cause: signal.reason });
          err.name = "AbortError";
          err.code = "ABORT_ERR";
          this.destroy(err);
        };
        if (signal.aborted) {
          process.nextTick(abort);
          return;
        }
        signal.addEventListener("abort", abort, {
          once: true,
          [Symbol.for("lexe.event.resistStop")]: true,
        });
        this._removeAbortListener = () => {
          signal.removeEventListener("abort", abort);
          this._removeAbortListener = undefined;
        };
      }

      connect(...args) {
        if (this.write === writeAfterFIN) delete this.write;
        return this._connect(...args);
      }

      _connect(...args) {
        const [input, cb] = args[0]?.[normalizedArgsSymbol] ? args[0] : normalizeArgs(args);
        const opts = { ...input };
        if (opts.path == null) {
          if (opts.port === undefined)
            throw coded(TypeError, "ERR_MISSING_ARGS", 'The "options" or "port" or "path" argument must be specified');
          if (typeof opts.port !== "number" && typeof opts.port !== "string")
            throw invalidType("port", "of type number or string", opts.port);
          const n = Number(opts.port);
          if (String(opts.port).trim() === "" || !Number.isInteger(n) || n < 0 || n > 65535)
            throw coded(RangeError, "ERR_SOCKET_BAD_PORT", `Port should be >= 0 and < 65536. Received ${opts.port}.`);
          opts.port = n;
          if (opts.host != null && typeof opts.host !== "string")
            throw invalidType("options.host", "of type string", opts.host);
          opts.host ||= "localhost";
          if (opts.family === "IPv4") opts.family = 4;
          if (opts.family === "IPv6") opts.family = 6;
          if (opts.localAddress != null && !net.isIP(opts.localAddress))
            throw coded(TypeError, "ERR_INVALID_IP_ADDRESS", "Invalid IP address: " + opts.localAddress);
          if (opts.localPort != null && typeof opts.localPort !== "number")
            throw invalidType("options.localPort", "of type number", opts.localPort);
          if (
            opts.localPort != null &&
            (!Number.isInteger(opts.localPort) || opts.localPort < 0 || opts.localPort > 65535)
          )
            throw outOfRange("options.localPort", ">= 0 and <= 65535", opts.localPort);
          if (opts.autoSelectFamily !== undefined && typeof opts.autoSelectFamily !== "boolean")
            throw invalidType("options.autoSelectFamily", "of type boolean", opts.autoSelectFamily);
          if (
            opts.autoSelectFamilyAttemptTimeout !== undefined &&
            typeof opts.autoSelectFamilyAttemptTimeout !== "number"
          )
            throw invalidType(
              "options.autoSelectFamilyAttemptTimeout",
              "of type number",
              opts.autoSelectFamilyAttemptTimeout
            );
          if (opts.lookup != null) validateFunction(opts.lookup, "options.lookup");
          if (opts.hints) {
            const dns = require("node:dns");
            if (opts.hints & ~(dns.ADDRCONFIG | dns.V4MAPPED | dns.ALL))
              throw coded(
                TypeError,
                "ERR_INVALID_ARG_VALUE",
                `The argument 'hints' is invalid. Received ${opts.hints}`
              );
          }
        } else if (typeof opts.path !== "string") {
          throw invalidType("options.path", "of type string", opts.path);
        }
        if (this.destroyed || this._closeEmitted) {
          this._undestroy();
          this._handle = this._makeHandle({ allowHalfOpen: this.allowHalfOpen });
          this._handle.setOwner(this);
          this._closeEmitted = false;
          this._noDelay = this._keepAlive = false;
          this._bytesRead = this._bytesFlushed = 0;
          this._pending = true;
        }
        if (!this._removeAbortListener) this._bindAbortSignal(opts.signal);
        if (opts.signal?.aborted) return this;
        if (cb) this.once("connect", cb);
        this.connecting = true;
        this._connectNoDelay = !!opts.noDelay;
        this._connectKeepAlive = !!opts.keepAlive;
        this._connectKeepAliveDelay = Math.max(0, Number(opts.keepAliveInitialDelay) || 0);
        // Apply the socket options on connection so changing them while
        // DNS is pending still acts on the actual connected transport.
        delete opts.noDelay;
        delete opts.keepAlive;
        delete opts.keepAliveInitialDelay;
        const dc = globalThis.__diagnosticsChannelState;
        if (dc && dc.hasSubscribers("net.client.socket")) {
          dc.publish("net.client.socket", { socket: this });
        }
        const pipe = opts.path != null;
        const socket = provider(pipe ? "PIPEWRAP" : "TCPWRAP");
        const state = {
          socket,
          lookup: !pipe && !net.isIP(opts.host) && !opts.lookup ? provider("GETADDRINFOREQWRAP", socket) : null,
          connect: provider(pipe ? "PIPECONNECTWRAP" : "TCPCONNECTWRAP", socket),
        };
        resources.set(this, state);
        try {
          this._handle.connect(opts);
        } catch (err) {
          resources.delete(this);
          state.lookup?.emitDestroy();
          state.connect?.emitDestroy();
          socket?.emitDestroy();
          this.connecting = false;
          if (cb) this.removeListener("connect", cb);
          throw err;
        }
        return this;
      }

      address() {
        const handle = this._handle;
        if (!handle) return {};
        return {
          address: handle.localAddress,
          family: handle.localFamily,
          port: handle.localPort,
        };
      }

      setTimeout(msecs, callback) {
        if (typeof msecs !== "number") {
          const err = new TypeError(
            `The "msecs" argument must be of type number. Received ${msecs === null ? "null" : typeof msecs}`
          );
          err.code = "ERR_INVALID_ARG_TYPE";
          throw err;
        }
        if (!Number.isFinite(msecs) || msecs < 0) {
          const err = new RangeError(
            `The value of "msecs" is out of range. It must be a non-negative finite number. Received ${msecs}`
          );
          err.code = "ERR_OUT_OF_RANGE";
          throw err;
        }
        if (callback !== undefined) validateFunction(callback);
        this.timeout = msecs;
        if (callback) {
          if (msecs === 0) this.removeListener("timeout", callback);
          else this.once("timeout", callback);
        }
        this._resetTimeout();
        return this;
      }

      destroySoon() {
        if (this.writable) {
          this.end();
        }
        if (this.writableFinished || (this._writableState && this._writableState.finished)) {
          this.destroy();
        } else {
          this.once("finish", () => this.destroy());
        }
      }

      resetAndDestroy() {
        if (!this._handle || (!this._handle.transportAttached && !this.connecting)) {
          const err = new Error("Socket is closed");
          err.code = "ERR_SOCKET_CLOSED";
          this.destroy(err);
          return this;
        }
        if (typeof this._handle.resetAndDestroy === "function") {
          this._handle.resetAndDestroy();
        }
        this.destroy();
        return this;
      }

      setNoDelay(noDelay = true) {
        if (this._noDelay !== !!noDelay && this._handle?.setNoDelay) {
          this._noDelay = !!noDelay;
          this._handle.setNoDelay(this._noDelay);
        }
        return this;
      }

      setKeepAlive(enable, initialDelay = 0) {
        const seconds = Math.max(0, (initialDelay / 1000) | 0);
        if (this._handle?.setKeepAlive && (this._keepAlive !== !!enable || this._keepAliveDelay !== seconds)) {
          this._keepAlive = !!enable;
          this._keepAliveDelay = seconds;
          this._handle.setKeepAlive(this._keepAlive, seconds);
        }
        return this;
      }

      ref() {
        this._unref = false;
        if (this._handle && typeof this._handle.ref === "function") this._handle.ref();
        return this;
      }

      unref() {
        this._unref = true;
        if (this._handle && typeof this._handle.unref === "function") this._handle.unref();
        return this;
      }

      get pending() {
        // Lexe allocates the native handle before a transport is attached.
        return !this._handle || this.connecting || this._pending;
      }
      get bytesRead() {
        return this._bytesRead || 0;
      }
      get bytesWritten() {
        if (this._bytesFlushed === undefined) return undefined;
        let total = this._bytesFlushed + (this._writingBytes || 0);
        for (const { chunk, encoding } of this.writableBuffer) {
          total += typeof chunk === "string" ? Buffer.byteLength(chunk, encoding) : chunk.length;
        }
        return total;
      }
      get bufferSize() {
        // A native buffer exists from connect/adoption until teardown.
        // TLS creates its transport in the constructor.
        if (this.destroyed || this._closeEmitted || (this._pending && !this.connecting && !this.encrypted)) {
          return undefined;
        }
        return this.writableLength;
      }
      get readyState() {
        if (this.connecting) return "opening";
        if (this.readable && this.writable) return "open";
        return this.readable ? "readOnly" : this.writable ? "writeOnly" : "closed";
      }
      get localAddress() {
        return this._handle ? this._handle.localAddress : undefined;
      }
      get localPort() {
        return this._handle ? this._handle.localPort : undefined;
      }
      get localFamily() {
        return this._handle ? this._handle.localFamily : undefined;
      }
      get remoteAddress() {
        return this._handle ? this._handle.remoteAddress : undefined;
      }
      get remotePort() {
        return this._handle ? this._handle.remotePort : undefined;
      }
      get remoteFamily() {
        return this._handle ? this._handle.remoteFamily : undefined;
      }
    }

    Object.setPrototypeOf(Socket, Duplex);
    Socket.prototype = SocketMethods.prototype;
    Object.defineProperty(Socket.prototype, "constructor", { value: Socket, writable: true, configurable: true });
    for (const key of [
      "address", "connect", "destroySoon", "end", "pause", "read", "ref", "resetAndDestroy",
      "resume", "setKeepAlive", "setNoDelay", "setTimeout", "unref",
    ]) Object.defineProperty(Socket.prototype, key, { enumerable: true });
    for (const key of [
      "bytesRead", "bytesWritten", "localAddress", "localFamily", "localPort", "remoteAddress",
      "remoteFamily", "remotePort", "readyState", "bufferSize",
    ]) {
      Object.defineProperty(Socket.prototype, key, {
        configurable: false,
        enumerable: key !== "bufferSize" && key !== "readyState",
      });
    }
    return Socket;
  }

  function makeConnect(SocketClass) {
    return function connect(...args) {
      const normalized = normalizeArgs(args);
      const options = normalized[0];
      const instance = new SocketClass(options && typeof options === "object" ? options : undefined);
      if (options?.timeout != null) instance.setTimeout(options.timeout);
      if (instance && typeof instance.connect === "function") {
        instance.connect(normalized);
      }
      return instance;
    };
  }

  const normalizedArgsSymbol = Symbol("normalizedArgs");

  function toNumber(x) {
    return (x = Number(x)) >= 0 ? x : false;
  }

  function isPipeName(s) {
    return typeof s === "string" && toNumber(s) === false;
  }

  function normalizeArgs(args) {
    let arr;
    if (args.length === 0) {
      arr = [{}, null];
      arr[normalizedArgsSymbol] = true;
      return arr;
    }

    const arg0 = args[0];
    let options = {};
    if (typeof arg0 === "object" && arg0 !== null) {
      options = arg0;
    } else if (isPipeName(arg0)) {
      options.path = arg0;
    } else {
      options.port = arg0;
      if (args.length > 1 && typeof args[1] === "string") {
        options.host = args[1];
      }
    }

    const cb = args[args.length - 1];
    arr = typeof cb !== "function" ? [options, null] : [options, cb];
    arr[normalizedArgsSymbol] = true;
    return arr;
  }

  return { build, makeConnect, normalizeArgs };
})();
