(function () {
  "use strict";

  function build(createHandle, NetSocket, { coded, invalidType, validateFunction, outOfRange }) {
    function x509(cert) {
      if (!cert?.raw) return undefined;
      const { X509Certificate } = require("node:crypto");
      const result = new X509Certificate(cert.raw);
      if (cert.issuerCertificate && cert.issuerCertificate !== cert) {
        Object.defineProperty(result, "issuerCertificate", { value: x509(cert.issuerCertificate) });
      }
      return result;
    }

    const providers = new WeakMap();
    class TLSSocket extends NetSocket {
      constructor(socket, options) {
        const opts = options || {};
        if (
          socket &&
          (typeof socket.on !== "function" || typeof socket.write !== "function" || typeof socket.read !== "function")
        ) {
          throw invalidType("socket", "an instance of Duplex", socket);
        }
        if (opts.SNICallback != null) validateFunction(opts.SNICallback, "options.SNICallback");
        // Callers that already own a native handle (`tls.connect` performs the
        // handshake itself) pass `_handleFactory`; otherwise this class creates
        // its own backend through the factory the module supplied.
        const supplied = opts._nativeHandle ? () => opts._nativeHandle : opts._handleFactory;
        super({
          // Only forward a factory when the caller already owns a handle.
          // Otherwise `net.Socket` resolves `this.constructor._createHandle`,
          // which the TLSSocket class sets to the TLS backend factory.
          ...(supplied ? { _handleFactory: supplied } : {}),
          allowHalfOpen: (socket ? socket.allowHalfOpen : opts.allowHalfOpen) === true,
          signal: opts.signal,
          onread: opts.onread,
          highWaterMark: opts.highWaterMark ?? require("node:stream").getDefaultHighWaterMark(false),
        });

        const provider = globalThis.invokeAsyncHook
          ? new (require("node:async_hooks").AsyncResource)("TLSWRAP", { requireManualDestroy: true })
          : null;
        if (provider) providers.set(this, provider);
        this._tlsWrappedSocket = socket || null;
        this._starttlsOptions = supplied ? null : opts;
        this.server = this._server = opts.server;
        if (socket) {
          this.connecting = !!socket.connecting;
          this.pending = false;
          if (opts.isServer) {
            if (socket instanceof NetSocket && socket._handle?.transportAttached) socket.pause();
            if (provider) provider.runInAsyncScope(this._handle.starttlsServer, this._handle, socket, opts);
            else this._handle.starttlsServer(socket, opts);
          }
        }
        this._isServer = !!opts.isServer;
        this._established = false;
        this._controlReleased = false;
        this._servername = opts.servername || null;

        // Node installs `writeAfterFIN` when the peer ends a non-half-open
        // socket; `_onEof` applies it, since the native side now always keeps
        // the write half open (TLS ends one direction at a time).
        this.on("end", () => {
          if (!this.allowHalfOpen) this._onReadableStreamEnd();
        });

        // Wake the native reader when the consumer drains, same as net.Socket.
        this.on("resume", () => {
          const handle = this._handle;
          if (handle && typeof handle.resumeReading === "function") {
            handle.resumeReading();
          }
        });

        // TLS decrypts inbound records inside the native layer, so the byte
        // counter has to be fed where plaintext is handed to the readable
        // side. Wrapping `push` keeps that in JS and leaves the shared read
        // loop untouched.
        const push = this.push;
        this.push = (chunk, encoding) => {
          if (chunk !== null && chunk !== undefined) {
            this.bytesRead += chunk.length;
          }
          return provider ? provider.runInAsyncScope(push, this, chunk, encoding) : push.call(this, chunk, encoding);
        };
      }

      get [Symbol.for("lexe.net.asyncId")]() {
        return providers.get(this)?.asyncId();
      }

      // secure and secureConnect are notifications from one native handshake.
      [Symbol.for("lexe.tls.handshake")](client) {
        const notify = () => {
          this.emit("secure");
          if (client) this.emit("secureConnect");
        };
        const provider = providers.get(this);
        if (provider) provider.runInAsyncScope(notify);
        else notify();
      }

      emit(event, ...args) {
        const provider = providers.get(this);
        if (event === "connect" && provider) {
          return provider.runInAsyncScope(super.emit, this, event, ...args);
        }
        if (event === "close" && !this.destroyed) {
          this._closeEmitted = true;
          this.destroy();
        }
        if (event === "error" && this._isServer && !this._secureEstablished) {
          const handled = super.emit("_tlsError", ...args);
          if (handled && !this.listenerCount("error")) return true;
        }
        if (event === "close" && provider) {
          providers.delete(this);
          try {
            return super.emit(event, ...args);
          } finally {
            provider.emitDestroy();
          }
        }
        return super.emit(event, ...args);
      }

      // JS transports keep their own read and write queues. Limit each
      // direction to a single in-flight chunk and propagate EOF separately.
      _bindEncryptedStream(source, send, receive) {
        this._parent = source;
        // A JS Duplex has no OS descriptor. Pending in-memory reads must
        // not keep the process alive once all real handles have closed.
        if (!(source instanceof NetSocket)) {
          this.once("secure", () =>
            setImmediate(() => {
              if (!this.writableLength) this.unref();
            })
          );
        }
        let ended = false;
        let writes;
        const ondata = (bytes) => {
          if (ended || !bytes.length) return;
          source.pause();
          try {
            const pending = writes ? writes.then(() => send(bytes)) : send(bytes);
            writes = pending;
            pending.then((alive) => {
              if (writes !== pending) return;
              writes = undefined;
              if (alive && !ended && !this.destroyed) source.resume();
            }, fail);
          } catch (err) {
            fail(err);
          }
        };
        const end = () => {
          if (ended) return;
          ended = true;
          Promise.resolve(writes)
            .then(() => send(null))
            .catch(fail);
        };
        const fail = (err) => {
          end();
          if (!this.destroyed) this.destroy(err);
        };
        source.on("error", fail);
        source.on("end", end);
        source.once("close", () => {
          source.removeListener("error", fail);
          end();
        });
        source.on("data", ondata);
        if (source.readableEnded || source.destroyed) end();
        else source.resume();

        const flush = async () => {
          for (;;) {
            const packet = await receive();
            if (!packet) {
              if (!source.destroyed && !source.writableEnded) source.end();
              return;
            }
            const [data, ack] = packet;
            if (source.destroyed) return ack(false);
            try {
              await new Promise((resolve, reject) => {
                source.write(data, (err) => (err ? reject(err) : resolve()));
              });
              ack(true);
            } catch (err) {
              ack(false);
              throw err;
            }
          }
        };
        flush().catch(fail);
        this.once("close", () => {
          source.removeListener("data", ondata);
          source.removeListener("end", end);
          // close_notify can finish TLS while the parent's readable side
          // is still paused, particularly for an allowHalfOpen socket.
          end();
          source.destroy();
        });
      }

      // A TLSSocket constructed without a parent can initiate its own
      // connection. Keep the original Duplex and the listeners on it.
      connect(...args) {
        if (!this._starttlsOptions) throw coded(Error, "ERR_SOCKET_ALREADY_BOUND", "Socket is already bound");
        const cb = typeof args.at(-1) === "function" ? args.pop() : null;
        let opts;
        if (typeof args[0] === "object") opts = args[0];
        else if (typeof args[0] === "string" && !/^\d+$/.test(args[0])) opts = { path: args[0] };
        else opts = { port: args[0], host: args[1] };
        if (cb) this.once("connect", cb);
        // A manually driven TLSSocket exposes the verification result via
        // ssl.verifyError(). tls.connect() still defaults to mandatory trust.
        const config = { rejectUnauthorized: false, ...this._starttlsOptions, ...opts, _tlsSocket: this };
        this._starttlsOptions = null;
        this.connecting = true;
        return require("node:tls").connect(config);
      }

      get ssl() {
        return this.destroyed || this._closeEmitted ? null : this._handle;
      }

      _destroySSL() {
        this._handle?.destroy();
      }

      get bufferSize() {
        return this.destroyed || this._closeEmitted ? undefined : this.writableLength;
      }

      setKeyCert(context) {
        this._replacementContext =
          context instanceof require("node:tls").SecureContext
            ? context
            : require("node:tls").createSecureContext(context);
      }

      _onReadableStreamEnd() {
        if (!this.allowHalfOpen) {
          // Node: a non-half-open socket ends its write side when the peer
          // ends, then turns later writes into EPIPE.
          this.write = writeAfterFIN;
          if (!this.writableEnded) this.end();
        }
      }

      exportKeyingMaterial(length, label, context) {
        if (!this._secureEstablished || !this.ssl) {
          throw coded(Error, "ERR_TLS_INVALID_STATE", "TLS socket connection must be securely established");
        }
        if (typeof length !== "number") throw invalidType("length", "of type number", length);
        if (!Number.isInteger(length) || length <= 0 || length > 65535) {
          throw outOfRange("length", ">= 1 and <= 65535", length);
        }
        if (typeof label !== "string") throw invalidType("label", "of type string", label);
        if (context !== undefined && !ArrayBuffer.isView(context)) {
          throw invalidType("context", "an instance of Buffer, TypedArray, or DataView", context);
        }
        return this._handle.exportKeyingMaterial(length, label, context);
      }

      getEphemeralKeyInfo() {
        if (!this.ssl) return null;
        if (this._isServer) return null;
        const group = this._handle.negotiatedGroup();
        const size = { X25519: 253, X448: 448, secp256r1: 256, secp384r1: 384, secp521r1: 521 }[group];
        if (!size) return {};
        return { type: "ECDH", name: group === "secp256r1" ? "prime256v1" : group, size };
      }

      setMaxSendFragment(size) {
        if (typeof size !== "number") throw invalidType("size", "of type number", size);
        if (!Number.isInteger(size) || size < -2147483648 || size > 2147483647) {
          throw outOfRange("size", "a signed 32-bit integer", size);
        }
        if (size < 512 || size > 16384 || !this._handle) return false;
        this._fragmentSize = size;
        return true;
      }

      _write(chunk, encoding, callback) {
        const size = this._fragmentSize;
        if (this._parent && !(this._parent instanceof NetSocket)) {
          // Complete in the IO callback phase after pending bridge writes
          // have had an opportunity to reach the user-supplied stream.
          const done = callback;
          this._handle?.ref();
          callback = (error) =>
            setImmediate(() => {
              done(error);
              if (!this.writableLength) this.unref();
            });
        }
        if (!size || chunk.length <= size) return super._write(chunk, encoding, callback);
        // A write to the TLS writer creates at least one record. Wait for it
        // to drain before submitting the next fragment, including on close.
        let offset = 0;
        const next = (error) => {
          if (error || offset >= chunk.length) return callback(error);
          const bytes = chunk.subarray(offset, offset + size);
          offset += bytes.length;
          super._write(bytes, encoding, (err) => process.nextTick(next, err));
        };
        next();
      }

      _destroy(error, callback) {
        if (this._pendingWrite && !this._secureEstablished) {
          const pending = this._pendingWrite;
          this._pendingWrite = null;
          process.nextTick(pending.callback, coded(Error, "ECANCELED", "write ECANCELED"));
        }
        if (this._parent && (error || !this.writableFinished)) this._parent.destroy();
        if (!this._secureEstablished && !this._parent) this._tlsWrappedSocket?.destroy();
        super._destroy(error, callback);
      }

      _final(callback) {
        // Wait for close_notify before Duplex auto-destroy can close the TCP
        // descriptor. The handle receives the callback even when there's no
        // final data chunk.
        if (this._handle?.transportAttached) return this._handle.end(callback);
        super._final(callback);
      }

      // --- TLS-only surface -------------------------------------------------

      get _secureEstablished() {
        return this._established || !!this._handle?._secureEstablished;
      }

      set _secureEstablished(value) {
        this._established = value;
      }

      get _secureEstablishedFlag() {
        return this._secureEstablished;
      }

      get encrypted() {
        return true;
      }

      get secureConnecting() {
        if (this._secureEstablished) return false;
        const handle = this._handle;
        return handle ? handle.secureConnecting : true;
      }

      get servername() {
        const handle = this._handle;
        return handle?.servername || this._servername || (this._secureEstablished ? false : null);
      }

      get alpnProtocol() {
        const handle = this._handle;
        return handle ? handle.alpnProtocol : false;
      }

      get authorized() {
        const handle = this._handle;
        return handle ? handle.authorized : false;
      }

      get authorizationError() {
        const handle = this._handle;
        return handle?.authorizationError ?? null;
      }

      setSecureEstablished() {
        this._secureEstablished = true;
        this._controlReleased = true;
      }

      getPeerCertificate(detailed) {
        const handle = this._handle;
        if (!handle || typeof handle.getPeerCertificate !== "function") return {};
        return handle.getPeerCertificate(!!detailed);
      }

      getCertificate() {
        const handle = this._handle;
        if (!handle || typeof handle.getCertificate !== "function") return {};
        return handle.getCertificate();
      }

      getPeerX509Certificate() {
        return x509(this.getPeerCertificate(true));
      }

      getX509Certificate() {
        return x509(this.getCertificate());
      }

      getCipher() {
        const handle = this._handle;
        if (!handle || typeof handle.getCipher !== "function") return {};
        return handle.getCipher();
      }

      getSharedSigalgs() {
        return this._handle?.getSharedSigalgs?.() ?? [];
      }

      getFinished() {
        return this._handle?.finished?.(false) ?? undefined;
      }

      getPeerFinished() {
        return this._handle?.finished?.(true) ?? undefined;
      }

      getProtocol() {
        const handle = this._handle;
        if (!handle || typeof handle.getProtocol !== "function") return null;
        return handle.getProtocol();
      }

      isSessionReused() {
        const handle = this._handle;
        if (!handle || typeof handle.isSessionReused !== "function") return false;
        return handle.isSessionReused();
      }

      getSession() {
        const handle = this._handle;
        if (!handle || typeof handle.getSession !== "function") return undefined;
        return handle.getSession();
      }

      getTLSTicket() {
        const handle = this._handle;
        if (!handle || typeof handle.getTLSTicket !== "function") return undefined;
        return handle.getTLSTicket();
      }

      // `setServername` before a handshake reconnects with SNI; after it, TLS
      // forbids renegotiation, so the request is ignored like Node.
      setServername(name) {
        if (typeof name !== "string") throw invalidType("name", "of type string", name);
        if (this._isServer)
          throw coded(Error, "ERR_TLS_SNI_FROM_SERVER", "Cannot issue SNI from a TLS server-side socket");
        if (this._secureEstablished) return this;
        this._servername = name;
        return this;
      }

      // A TLS socket has no half-open negotiation: renegotiation is a no-op
      // unless the handle supports it.
      renegotiate(options, cb) {
        if (options === null || typeof options !== "object" || Array.isArray(options)) {
          throw invalidType("options", "of type object", options);
        }
        if (cb !== undefined) validateFunction(cb, "callback");
        const handle = this._handle;
        if (handle && typeof handle.renegotiate === "function") {
          return handle.renegotiate(options, cb);
        }
        if (typeof cb === "function") {
          const err =
            this.getProtocol() === "TLSv1.3"
              ? Object.assign(
                  coded(Error, "ERR_SSL_WRONG_SSL_VERSION", "error:0A00010A:SSL routines::wrong ssl version"),
                  { library: "SSL routines", reason: "wrong ssl version" }
                )
              : coded(Error, "ERR_TLS_RENEGOTIATION_DISABLED", "TLS renegotiation is disabled");
          process.nextTick(cb, err);
        }
        return false;
      }
    }

    // Node's `net.Socket` error for a write after the peer's FIN.
    function writeAfterFIN(chunk, encoding, cb) {
      if (!this.writableEnded) {
        return NetSocket.prototype.write.call(this, chunk, encoding, cb);
      }
      if (typeof encoding === "function") {
        cb = encoding;
        encoding = null;
      }
      const er = new Error("This socket has been ended by the other party");
      er.code = "EPIPE";
      if (typeof cb === "function") process.nextTick(cb, er);
      this.destroy(er);
      return false;
    }

    TLSSocket.prototype._writeAfterFIN = writeAfterFIN;
    // Every TLSSocket — plain `new TLSSocket()` included — must own a TLS
    // backend, not inherit net.Socket's. Subclasses of the net class read this
    // static through `this.constructor`.
    TLSSocket._createHandle = (opts) => createHandle(opts);

    return TLSSocket;
  }

  return { build };
})();
