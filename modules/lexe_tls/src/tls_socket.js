(function () {
  "use strict";

  function build(createHandle, NetSocket, { coded, invalidType, validateFunction, outOfRange }, traceTls) {
    function x509(cert) {
      if (!cert?.raw) return undefined;
      const { X509Certificate } = require("node:crypto");
      const result = new X509Certificate(cert.raw);
      if (cert.issuerCertificate && cert.issuerCertificate !== cert) {
        Object.defineProperty(result, Symbol.for("lexe.x509.issuer"), { value: x509(cert.issuerCertificate) });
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
        if (opts.enableTrace != null && typeof opts.enableTrace !== "boolean")
          throw invalidType("options.enableTrace", "of type boolean", opts.enableTrace);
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
        this.secureConnecting = true;
        this.servername = opts.servername || null;
        this.alpnProtocol = false;
        this.authorized = false;
        this.authorizationError = null;
        this.encrypted = true;
        this.ssl = this._handle;
        if (opts.enableTrace ?? traceTls) this.enableTrace();
        this._tlsWrappedSocket = socket || null;
        this._starttlsOptions = supplied ? null : opts;
        this.server = this._server = opts.server;
        if (socket) {
          this.connecting = !!socket.connecting;
          this._pending = false;
          if (opts.isServer) {
            if (socket instanceof NetSocket && socket._handle?.transportAttached) socket.pause();
            if (provider) provider.runInAsyncScope(this._handle.starttlsServer, this._handle, socket, opts);
            else this._handle.starttlsServer(socket, opts);
          }
        }
        this._isServer = !!opts.isServer;
        this._established = false;
        this._controlReleased = false;
      }

      _onSocketData(chunk, encoding) {
        const provider = providers.get(this);
        if (provider) return provider.runInAsyncScope(super._onSocketData, this, chunk, encoding);
        return super._onSocketData(chunk, encoding);
      }

      get [Symbol.for("lexe.net.asyncId")]() {
        return providers.get(this)?.asyncId();
      }

      // secure and secureConnect are notifications from one native handshake.
      [Symbol.for("lexe.tls.handshake")](client) {
        // The provider has completed verification. Publish the negotiated
        // values together before either secure event can run user code.
        const handle = this._handle;
        this.secureConnecting = false;
        this.servername = handle.servername || this.servername || false;
        this.alpnProtocol = handle.alpnProtocol;
        this.authorized = handle.authorized;
        this.authorizationError = handle.authorizationError ?? null;
        const notify = () => {
          this.emit("secure");
          if (client) this.emit("secureConnect");
        };
        const provider = providers.get(this);
        if (provider) provider.runInAsyncScope(notify);
        else notify();
      }

      _onSocketEvent(event, ...args) {
        const provider = providers.get(this);
        if (event === "connect" && provider) {
          return provider.runInAsyncScope(super._onSocketEvent, this, event, ...args);
        }
        if (event === "close") this.ssl = null;
        if (event === "error" && !this._handle?.secureConnecting) this.secureConnecting = false;
        if (event === "close" && !this.destroyed) {
          this._closeEmitted = true;
          this.destroy();
        }
        if (event === "error" && this._isServer && !this._secureEstablished) {
          const handled = super._onSocketEvent("_tlsError", ...args);
          if (handled && !this.listenerCount("error")) return true;
        }
        if (event === "close" && provider) {
          providers.delete(this);
          try {
            return super._onSocketEvent(event, ...args);
          } finally {
            provider.emitDestroy();
          }
        }
        return super._onSocketEvent(event, ...args);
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
      _connect(...args) {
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

      _destroySSL() {
        this._handle?.destroy();
      }

      setKeyCert(context) {
        const tls = require("node:tls");
        const wrapper = context instanceof tls.SecureContext ? context : tls.createSecureContext(context);
        this._replacementContext = wrapper.context;
      }

      _onReadableStreamEnd() {
        super._onReadableStreamEnd();
        if (!this.writableEnded) this.end();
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

      _writeBytes(chunk, callback) {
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
        if (!size || chunk.length <= size) return super._writeBytes(chunk, callback);
        // A write to the TLS writer creates at least one record. Wait for it
        // to drain before submitting the next fragment, including on close.
        let offset = 0;
        const next = (error) => {
          if (error || offset >= chunk.length) return callback(error);
          const bytes = chunk.subarray(offset, offset + size);
          offset += bytes.length;
          super._writeBytes(bytes, (err) => process.nextTick(next, err));
        };
        next();
      }

      _destroy(error, callback) {
        this.ssl = null;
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

      enableTrace() {
        this._handle?.enableTrace();
      }

      setSession(session) {
        if (typeof session === "string") session = Buffer.from(session, "latin1");
        if (!ArrayBuffer.isView(session))
          throw invalidType("session", "an instance of Buffer or TypedArray", session);
        this._handle?.setSession(session);
      }

      disableRenegotiation() {
        this._renegotiationDisabled = true;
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
        this.servername = name;
        if (this._starttlsOptions) this._starttlsOptions = { ...this._starttlsOptions, servername: name };
        return this;
      }

      renegotiate(options, cb) {
        if (options === null || typeof options !== "object" || Array.isArray(options)) {
          throw invalidType("options", "of type object", options);
        }
        if (cb !== undefined) validateFunction(cb, "callback");
        const handle = this._handle;
        if (!this._renegotiationDisabled && typeof handle?.renegotiate === "function") {
          return handle.renegotiate(options, cb);
        }
        if (typeof cb === "function") {
          const err =
            !this._renegotiationDisabled && this.getProtocol() === "TLSv1.3"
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

    for (const key of Object.getOwnPropertyNames(TLSSocket.prototype)) {
      if (key.startsWith("_") || key === "constructor") continue;
      const descriptor = Object.getOwnPropertyDescriptor(TLSSocket.prototype, key);
      if (typeof descriptor.value === "function") Object.defineProperty(TLSSocket.prototype, key, { enumerable: true });
    }
    // Every TLSSocket — plain `new TLSSocket()` included — must own a TLS
    // backend, not inherit net.Socket's. Subclasses of the net class read this
    // static through `this.constructor`.
    TLSSocket._createHandle = (opts) => createHandle(opts);

    return TLSSocket;
  }

  return { build };
})();
