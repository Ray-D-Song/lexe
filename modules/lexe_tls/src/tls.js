// Public Node overloads and validation. Keep native connection options separate
// from the caller's object, which may be reused or frozen.
(function (tls, validators) {
  "use strict";
  const { coded, invalidType, outOfRange, validateFunction } = validators;
  const {
    connect,
    createSecureContext: createNativeContext,
    checkServerIdentity,
    convertALPNProtocols,
    Server: NativeServer,
    getCACertificates,
  } = tls;
  const certs = new Map();
  tls.getCACertificates = function (type = "default") {
    if (typeof type !== "string") throw invalidType("type", "of type string", type);
    if (!certs.has(type)) {
      const pem = getCACertificates(type);
      certs.set(type, Object.freeze([...new Set(pem)]));
    }
    return certs.get(type);
  };
  Object.defineProperty(tls, "rootCertificates", {
    enumerable: true,
    get: () => tls.getCACertificates("bundled"),
  });

  tls.convertALPNProtocols = function (protocols, out) {
    if (ArrayBuffer.isView(protocols)) {
      const { buffer, byteOffset, byteLength } = protocols;
      out.ALPNProtocols = Buffer.from(new Uint8Array(buffer, byteOffset, byteLength));
    } else if (Array.isArray(protocols)) {
      for (const [index, value] of protocols.entries()) {
        const length = Buffer.byteLength(value);
        if (length > 255)
          throw coded(
            RangeError,
            "ERR_OUT_OF_RANGE",
            `The byte length of the protocol at index ${index} exceeds the maximum length. It must be <= 255. Received ${length}`
          );
      }
      convertALPNProtocols(protocols, out);
    }
  };

  tls.checkServerIdentity = function (hostname, cert) {
    const error = checkServerIdentity(String(hostname), cert);
    if (error) error.cert = cert;
    return error;
  };

  function validateMaterial(name, value) {
    if (typeof value !== "string" && !ArrayBuffer.isView(value)) {
      throw invalidType("options." + name, "of type string or an instance of Buffer, TypedArray, or DataView", value);
    }
  }

  function options(input) {
    const opts = { ...input };
    if (!opts.secureProtocol) {
      opts.minVersion ??= tls.DEFAULT_MIN_VERSION;
      opts.maxVersion ??= tls.DEFAULT_MAX_VERSION;
    }
    if (opts.secureOptions) {
      if (typeof opts.secureOptions !== "number")
        throw invalidType("secureOptions", "of type number", opts.secureOptions);
      if (!Number.isSafeInteger(opts.secureOptions))
        throw outOfRange("secureOptions", "an integer", opts.secureOptions);
    } else {
      delete opts.secureOptions;
    }
    if (!opts.session) delete opts.session;
    else if (typeof opts.session === "string") opts.session = Buffer.from(opts.session, "latin1");
    if (opts.enableTrace != null && typeof opts.enableTrace !== "boolean") {
      throw invalidType("options.enableTrace", "of type boolean", opts.enableTrace);
    }
    for (const key of [
      "ciphers",
      "ecdhCurve",
      "clientCertEngine",
      "privateKeyEngine",
      "privateKeyIdentifier",
      "secureProtocol",
      "sigalgs",
    ]) {
      if (opts[key] != null && typeof opts[key] !== "string") {
        throw invalidType("options." + key, "of type string", opts[key]);
      }
    }
    if (opts.passphrase != null && typeof opts.passphrase !== "string" && !ArrayBuffer.isView(opts.passphrase)) {
      throw invalidType("options.passphrase", "of type string", opts.passphrase);
    }
    if (ArrayBuffer.isView(opts.passphrase)) opts.passphrase = Buffer.from(opts.passphrase).toString();
    if (opts.handshakeTimeout != null && typeof opts.handshakeTimeout !== "number")
      throw invalidType("options.handshakeTimeout", "of type number", opts.handshakeTimeout);
    if (opts.sessionTimeout != null)
      validators.validateInt32(opts.sessionTimeout, "options.sessionTimeout", 0);
    for (const name of ["SNICallback", "ALPNCallback", "lookup"]) {
      if (opts[name] != null) validateFunction(opts[name], "options." + name);
    }
    if (opts.ticketKeys != null) {
      if (!ArrayBuffer.isView(opts.ticketKeys))
        throw invalidType("options.ticketKeys", "an instance of Buffer, TypedArray, or DataView", opts.ticketKeys);
      if (opts.ticketKeys.byteLength !== 48)
        throw coded(TypeError, "ERR_INVALID_ARG_VALUE", "The property 'options.ticketKeys' must be exactly 48 bytes");
    }
    for (const name of ["minVersion", "maxVersion"]) {
      if (opts[name] != null && !/^TLSv1(?:\.[123])?$/.test(opts[name])) {
        throw coded(
          TypeError,
          "ERR_TLS_INVALID_PROTOCOL_VERSION",
          `${opts[name]} is not a valid ${name} TLS protocol version`
        );
      }
    }
    if (opts.secureProtocol) {
      const method = opts.secureProtocol;
      if (opts.minVersion != null || opts.maxVersion != null)
        throw coded(
          TypeError,
          "ERR_TLS_PROTOCOL_VERSION_CONFLICT",
          "TLS protocol version conflicts with secureProtocol"
        );
      const match = /^(SSLv23|SSLv[23]|TLSv1(?:_[12])?|TLS)(?:_client|_server)?_method$/.exec(method);
      if (!match) throw coded(TypeError, "ERR_TLS_INVALID_PROTOCOL_METHOD", "Unknown method: " + method);
      if (match[1] === "SSLv2" || match[1] === "SSLv3") {
        throw coded(TypeError, "ERR_TLS_INVALID_PROTOCOL_METHOD", match[1] + " methods disabled");
      }
      if (match[1] === "TLSv1_2") {
        // Pass just the resolved bounds through connect -> createSecureContext.
        // A caller supplying both forms still fails validation above.
        opts.minVersion = opts.maxVersion = "TLSv1.2";
        delete opts.secureProtocol;
      }
    }
    if (opts.privateKeyEngine || opts.clientCertEngine) {
      const err = coded(
        Error,
        "ERR_CRYPTO_ENGINE_UNKNOWN",
        "could not load the shared library for the requested TLS engine"
      );
      err.opensslErrorStack = ["TLS engines are not supported by the active provider"];
      throw err;
    }
    for (const name of ["ca", "cert", "key", "crl"]) {
      const value = opts[name];
      if (name === "ca" && value === "") opts.ca = [];
      else if (!value) delete opts[name];
      else if (Array.isArray(value)) {
        for (const entry of value) validateMaterial(name, name === "key" && entry?.pem != null ? entry.pem : entry);
      } else validateMaterial(name, value);
    }
    if (opts.ALPNProtocols) tls.convertALPNProtocols(opts.ALPNProtocols, opts);
    return opts;
  }

  // The public context is a container. Native credential methods belong to
  // its handle, shared with the handshake for as long as the caller reuses it.
  function SecureContext(secureProtocol, secureOptions, minVersion, maxVersion) {
    if (!(this instanceof SecureContext))
      return new SecureContext(secureProtocol, secureOptions, minVersion, maxVersion);
    const opts =
      secureProtocol && typeof secureProtocol === "object"
        ? secureProtocol
        : { secureProtocol, secureOptions, minVersion, maxVersion };
    this.context = createNativeContext(options(opts));
  }
  tls.SecureContext = SecureContext;
  tls.createSecureContext = function createSecureContext(opts) {
    const wrapper = Object.create(SecureContext.prototype);
    wrapper.context = createNativeContext(options(opts));
    return wrapper;
  };
  let warnedIp = false;
  tls.connect = function (...args) {
    const cb = typeof args.at(-1) === "function" ? args.pop() : undefined;
    const first = args.shift();
    let input;
    if (typeof first === "string" || typeof first === "number") {
      const host = typeof args[0] === "string" ? args.shift() : undefined;
      input = { ...args[0] };
      if (typeof first === "string" && !/^\d+$/.test(first)) input.path = first;
      else input.port = first;
      if (host !== undefined) input.host = host;
    } else {
      input = first;
    }
    const opts = options(input);
    if ("checkServerIdentity" in opts) validateFunction(opts.checkServerIdentity, "options.checkServerIdentity");
    if (opts.servername && require("node:net").isIP(opts.servername) && !warnedIp) {
      warnedIp = true;
      process.emitWarning(
        "Setting the TLS ServerName to an IP address is not permitted by RFC 6066. This will be ignored in a future version.",
        "DeprecationWarning",
        "DEP0123"
      );
    }
    if (!opts.secureContext) {
      opts.ciphers ??= tls.DEFAULT_CIPHERS;
      opts.secureContext = tls.createSecureContext(opts);
    }
    if (!opts.socket && opts.path) {
      opts.socket = require("node:net").connect({ path: opts.path, allowHalfOpen: true });
    }
    const result = cb ? connect(opts, cb) : connect(opts);
    result.connecting = opts.socket ? !!opts.socket.connecting : true;
    if (opts.socket) {
      const source = opts.socket;
      result._tlsWrappedSocket = source;
      const fail = (error) => result.destroy(error);
      source.once("error", fail);
      const cleanup = () => source.removeListener("error", fail);
      result.once("close", cleanup);
      result.once("connect", cleanup);
    }
    return result;
  };

  const { Server: NetServer } = require("node:net");
  const configKey = Symbol("tls server configuration");

  function Server(input, listener) {
    if (typeof input === "function") {
      listener = input;
      input = undefined;
    }
    if (input != null && typeof input !== "object") throw invalidType("options", "of type object", input);
    const opts = options(input);
    if (opts.ALPNCallback && opts.ALPNProtocols) {
      throw coded(
        TypeError,
        "ERR_TLS_ALPN_CALLBACK_WITH_PROTOCOLS",
        "ALPNCallback and ALPNProtocols cannot be used together"
      );
    }
    if (opts.ALPNCallback) {
      const choose = opts.ALPNCallback;
      opts.ALPNCallback = function (hello) {
        const protocol = choose.call(this, hello);
        if (protocol !== undefined && !hello.protocols.includes(protocol)) {
          const error = coded(
            TypeError,
            "ERR_TLS_ALPN_CALLBACK_INVALID_RESULT",
            "ALPNCallback must return a protocol offered by the client"
          );
          process.nextTick(() => {
            throw error;
          });
          return;
        }
        return protocol;
      };
    }
    const config = new NativeServer(opts);
    if (opts.ticketKeys != null) config.setTicketKeys(opts.ticketKeys);
    const server = new NetServer({ ...opts, pauseOnConnect: false });
    Object.setPrototypeOf(server, (new.target || Server).prototype);
    server[configKey] = config;
    server.pauseOnConnect = !!opts.pauseOnConnect;
    server.ALPNProtocols = opts.ALPNProtocols;
    server.ALPNCallback = opts.ALPNCallback;
    server.requestCert = !!opts.requestCert;
    server.rejectUnauthorized = opts.rejectUnauthorized !== false;
    server.on("connection", (raw) => {
      const socket = new tls.TLSSocket(raw, {
        isServer: true,
        server,
        highWaterMark: raw.readableHighWaterMark,
        _tlsConfig: server[configKey],
        enableTrace: opts.enableTrace,
      });
      // A handed-off socket no longer drives the transport. An explicit
      // destroy on it should still close the secure owner on the next tick.
      raw._tlsTransferred = true;
      const closed = () => {
        if (!socket.destroyed) socket.destroy();
      };
      raw.once("close", closed);
      socket.once("close", () => raw.removeListener("close", closed));
      const failed = (error) => server.emit("tlsClientError", error, socket);
      socket.once("_tlsError", failed);
      socket.once("secure", () => {
        socket.removeListener("_tlsError", failed);
        if (server.pauseOnConnect) {
          socket.pause();
          // Keep reading up to the Duplex high-water mark so that an
          // empty stream can still reach EOF while delivery is paused.
          socket._handle?.resumeReading();
        }
        server.emit("secureConnection", socket);
      });
    });
    if (listener) server.on("secureConnection", listener);
    return server;
  }
  Object.setPrototypeOf(Server, NetServer);
  Object.setPrototypeOf(Server.prototype, NetServer.prototype);
  if (NativeServer._clusterPool) {
    const shared = Symbol.for("lexe.cluster.tls");
    Object.defineProperty(Server, shared, { value: NativeServer._clusterPool });
    Object.defineProperty(Server.prototype, shared, {
      value(fd) {
        this[configKey]._clusterSessions(fd);
      },
    });
  }
  tls.Server = Server;
  tls.createServer = (opts, listener) => new Server(opts, listener);
  Server.prototype.addContext = function (hostname, context) {
    this[configKey].addContext(hostname, context instanceof tls.SecureContext ? context : options(context));
  };
  Server.prototype.getTicketKeys = function () {
    return this[configKey].getTicketKeys();
  };
  Server.prototype.setTicketKeys = function (keys) {
    if (!ArrayBuffer.isView(keys)) {
      throw invalidType("keys", "an instance of Buffer, TypedArray, or DataView", keys);
    }
    if (keys.byteLength !== 48) {
      throw coded(RangeError, "ERR_OUT_OF_RANGE", "Session ticket keys must be a 48-byte buffer");
    }
    this[configKey].setTicketKeys(keys);
  };
  Server.prototype.setSecureContext = function (opts) {
    return this[configKey].setSecureContext(opts instanceof tls.SecureContext ? opts : options(opts));
  };
});
