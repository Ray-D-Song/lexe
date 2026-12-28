(function (http2, client, server, { pack, unpack, invalid, fail }, { invalidType, outOfRange }) {
  const init = Symbol.for("lexe.http2.session");
  const control = Symbol("session control");
  const detach = Symbol.for("lexe.http2.detach");
  const active = Symbol.for("lexe.http2.active");
  const clock = () => globalThis.performance?.now?.() ?? Date.now();
  const defaults = {
    ...http2.getDefaultSettings(),
    maxHeaderListSize: 0xffffffff,
    maxHeaderSize: 0xffffffff,
  };

  function encode(settings, isServer) {
    const data = pack(settings);
    if (settings?.initialWindowSize > 0x7fffffff) {
      fail(
        RangeError,
        "ERR_HTTP2_INVALID_SETTING_VALUE",
        'Invalid value for setting "initialWindowSize": ' + settings.initialWindowSize
      );
    }
    // SETTINGS_ENABLE_PUSH is a client-only setting.
    return isServer && settings?.enablePush !== undefined ? pack({ ...settings, enablePush: undefined }) : data;
  }

  function merge(previous, delta, filter) {
    const result = { ...previous, ...delta };
    if (filter || previous.customSettings || delta.customSettings) {
      const custom = { ...previous.customSettings };
      for (const [key, val] of Object.entries(delta.customSettings ?? {})) {
        if (!filter || filter.has(Number(key))) custom[key] = val;
      }
      result.customSettings = custom;
    }
    return result;
  }

  function cancelled() {
    return Object.assign(new Error("HTTP2 ping cancelled"), { code: "ERR_HTTP2_PING_CANCEL" });
  }

  function finishPing(ping, data) {
    try {
      if (data) ping.resource.runInAsyncScope(ping.callback, undefined, null, clock() - ping.start, data);
      else ping.resource.runInAsyncScope(ping.callback, undefined, cancelled());
    } finally {
      ping.resource.emitDestroy();
    }
  }

  const bound = new WeakSet();
  function bindSocket(session, socket, synthetic) {
    if (bound.has(socket)) fail(Error, "ERR_HTTP2_SOCKET_BOUND", "The socket is already bound to an Http2Session");
    bound.add(socket);
    let attached = true;
    const transport = () => {
      if (!attached) fail(Error, "ERR_HTTP2_SOCKET_UNBOUND", "The socket has been disconnected from the Http2Session");
      return socket;
    };
    const owner = (key) => {
      const target = transport();
      switch (key) {
        case "setTimeout":
        case "ref":
        case "unref":
          return session;
        case "destroy":
        case "end":
        case "emit":
        case "setEncoding":
        case "setKeepAlive":
        case "setNoDelay":
        case "read":
        case "write":
        case "pause":
        case "resume":
          fail(
            Error,
            "ERR_HTTP2_NO_SOCKET_MANIPULATION",
            "HTTP/2 sockets should not be directly manipulated (e.g. read and written)"
          );
        default:
          return target;
      }
    };
    const proxy = new Proxy(
      {},
      {
        getPrototypeOf() {
          const value = transport();
          if (!synthetic) return Object.getPrototypeOf(value);
          return session.encrypted ? require("node:tls").TLSSocket.prototype : require("node:net").Socket.prototype;
        },
        get(_, key) {
          const target = owner(key);
          if (key === "bytesRead" || key === "bytesWritten") return session[control].snapshot()[key];
          const value = target[key];
          return typeof value === "function" ? value.bind(target) : value;
        },
        set(_, key, value) {
          owner(key)[key] = value;
          return true;
        },
        has(_, key) {
          return key in transport();
        },
      }
    );
    Object.defineProperty(session, "socket", { get: () => attached ? proxy : undefined, configurable: true });
    // A handed-off net.Socket can still be destroyed via its prototype.
    // Its original close must stop h2 and release active file transfers.
    const detached = () => {
      // Before a successful handoff the connect task still owns the
      // socket and must propagate the original lookup or TLS error.
      if (!session[control].connected || session.destroyed) return;
      // This listener is installed before the application's connection
      // listeners. Finish dispatching socket close before session close.
      if (session[control].isServer) process.nextTick(() => session.destroy());
      else session.destroy();
    };
    const track = !synthetic && socket._handle && typeof socket.once === "function";
    if (track) socket.once("close", detached);
    // Retire the public proxy on idle client close. Keep the real socket
    // bound until h2 has finished writing and draining peer control frames.
    if (!session[control].isServer) {
      session[detach] = () => {
        if (!session[control].connected || !session.closed || session[active]?.size) return;
        session[detach] = undefined;
        setImmediate(() => { attached = false; });
      };
    }
    session.once("close", () => {
      attached = false;
      if (track) socket.removeListener("close", detached);
      bound.delete(socket);
      if (!synthetic && !socket.destroyed) {
        if (session[control].isServer && socket.writableEnded && !socket.writableFinished &&
            typeof socket.destroySoon === "function") socket.destroySoon();
        else socket.destroy?.();
      }
      socket = undefined;
    });
  }

  function initialize(options, isServer, send, snapshot) {
    this[Symbol.for("lexe.http2.strict")] = options?.strictFieldWhitespaceValidation !== false;
    const initial = encode(options?.settings ?? {}, isServer);
    const filter = options?.remoteCustomSettings && new Set(options.remoteCustomSettings);
    const pending = [{ data: initial, start: clock() }];
    const pings = [];
    const info = (this[control] = {
      isServer,
      send,
      snapshot,
      pending,
      pings,
      connected: false,
      maxPings: options?.maxOutstandingPings ?? 10,
      maxOutstandingSettings: options?.maxOutstandingSettings ?? 10,
      local: merge(defaults, unpack(initial)),
      remote: { ...defaults, maxConcurrentStreams: options?.peerMaxConcurrentStreams ?? 100 },
    });
    // Native client connections are driven by h2, outside net.Socket.
    // Expose their lifetime without handing out a second transport reader.
    if (!isServer && typeof require === "function" && !options?.createConnection) {
      const socket = new (require("node:events").EventEmitter)();
      this.socket = socket;
      socket.encrypted = this.encrypted;
      socket.destroyed = false;
      socket.connecting = true;
      socket.address = () =>
        socket.localAddress === undefined
          ? {}
          : { address: socket.localAddress, family: socket.localFamily, port: socket.localPort };
      this.once("connect", () => {
        socket.connecting = false;
        socket.emit("connect");
      });
      this.once("close", () => {
        socket.connecting = false;
        socket.destroyed = true;
        socket.emit("close");
      });
    }
    if (this.socket) bindSocket(this, this.socket, !isServer && !options?.createConnection);
    let firstRemote = true;
    const maxSettings = Math.max(1, options?.maxSettings ?? 32);
    const maxInvalidFrames = options?.maxSessionInvalidFrames ?? 1000;
    let invalidFrames = 0;
    this.once("close", () => {
      for (const item of pings.splice(0)) finishPing(item);
      // SETTINGS callbacks belong to the peer acknowledgement. Closing a
      // session cancels pending pings but never synthesizes a SETTINGS ack.
      pending.length = 0;
    });

    function notify(type, data) {
      if (this.destroyed) return;
      const protocolError = (message = "Protocol error", code = "ERR_HTTP2_ERROR") => {
        this.destroy(Object.assign(new Error(message), { code }));
      };
      if (type === "flood") {
        protocolError("Flooding was detected in this HTTP/2 session");
      } else if (type === "emptyData") {
        if (invalidFrames++ > maxInvalidFrames)
          protocolError("Too many invalid HTTP/2 frames", "ERR_HTTP2_TOO_MANY_INVALID_FRAMES");
      } else if (type === "connected") {
        info.connected = true;
      } else if (type === "settings") {
        if (data.length > 6 * maxSettings) return protocolError();
        const next = unpack(data);
        if (info.remote.enableConnectProtocol && next.enableConnectProtocol === false) {
          return protocolError();
        }
        info.remote = merge(firstRemote ? defaults : info.remote, next, filter);
        firstRemote = false;
        this.emit("remoteSettings", info.remote);
      } else if (type === "ack") {
        const item = pending.shift();
        if (!item) return;
        info.local = merge(info.local, unpack(item.data));
        item.callback?.(null, info.local, clock() - item.start);
        this.emit("localSettings", info.local);
      } else if (type === "ping") {
        this.emit("ping", data);
      } else if (type === "pong") {
        const idx = pings.findIndex((item) => item.data.equals(data));
        if (idx === -1) return protocolError();
        finishPing(pings.splice(idx, 1)[0], data);
      } else if (type === "altsvc" && !isServer && data.length >= 6) {
        const id = data.readUInt32BE(0);
        const n = data.readUInt16BE(4);
        if (6 + n > data.length || (id === 0) !== n > 0) return;
        this.emit("altsvc", data.toString("latin1", 6 + n), data.toString("ascii", 6, 6 + n), id);
      } else if (type === "origin" && !isServer && this.encrypted) {
        const origins = [];
        for (let pos = 0; pos < data.length; ) {
          if (pos + 2 > data.length) return;
          const length = data.readUInt16BE(pos);
          pos += 2;
          if (!length || pos + length > data.length) return;
          const value = data.toString("latin1", pos, pos + length);
          try {
            if (new URL(value).origin !== value || value === "null") return;
          } catch {
            return;
          }
          origins.push(value);
          pos += length;
        }
        // Origin information is advisory. It must not change the TLS
        // verification target or authorize an unrelated connection.
        this.originSet = [...new Set([...(this.originSet ?? []), ...origins])];
        this.emit("origin", origins);
      } else if (type === "goaway") {
        this.emit(
          "goaway",
          data.readUInt32BE(4),
          data.readUInt32BE(0) & 0x7fffffff,
          data.length > 8 ? data.subarray(8) : undefined
        );
      }
    }
    return { initial, notify: notify.bind(this) };
  }

  const shutdown = Symbol.for("lexe.http2.shutdown");
  function goaway(code = 0, lastStreamID = 0, opaqueData) {
    if (this.destroyed) fail(Error, "ERR_HTTP2_INVALID_SESSION", "The session has been destroyed");
    for (const [name, value] of [
      ["code", code],
      ["lastStreamID", lastStreamID],
    ]) {
      if (typeof value !== "number") throw invalidType(name, "of type number", value);
    }
    if (opaqueData !== undefined && !ArrayBuffer.isView(opaqueData))
      throw invalidType("opaqueData", "an instance of Buffer, TypedArray, or DataView", opaqueData);
    if (opaqueData?.byteLength > 16376) throw outOfRange("opaqueData.length", "<= 16376", opaqueData.byteLength);
    const info = this[control];
    if (info.errorGoaway) return;
    info.errorGoaway = code !== 0;
    const data = Buffer.alloc(8 + (opaqueData?.byteLength ?? 0));
    data.writeUInt32BE(lastStreamID || info.snapshot().lastProcStreamID, 0);
    data.writeUInt32BE(code, 4);
    if (opaqueData) data.set(new Uint8Array(opaqueData.buffer, opaqueData.byteOffset, opaqueData.byteLength), 8);
    info.send("goaway", data);
  }

  function originName(input, altsvc) {
    let value;
    if (typeof input === "string") value = new URL(input).origin;
    else if (typeof input?.origin === "string") value = input.origin;
    else throw invalidType(altsvc ? "originOrStream" : "origin", "of type string or an instance of URL", input);
    if (!value || value === "null" || /[^\x21-\x7e]/.test(value)) {
      if (altsvc) fail(TypeError, "ERR_HTTP2_ALTSVC_INVALID_ORIGIN", "HTTP/2 ALTSVC frames require a valid origin");
      fail(TypeError, "ERR_HTTP2_INVALID_ORIGIN", "HTTP/2 ORIGIN frames require a valid origin");
    }
    return value;
  }

  server.altsvc = function altsvc(alt, originOrStream) {
    if (this.destroyed) fail(Error, "ERR_HTTP2_INVALID_SESSION", "The session has been destroyed");
    if (typeof alt !== "string") throw invalidType("alt", "of type string", alt);
    if (/[^\t\x20-\x7e\x80-\xff]/.test(alt)) fail(TypeError, "ERR_INVALID_CHAR", "Invalid character in alt");
    let id = 0,
      origin = "";
    if (typeof originOrStream === "number") {
      id = originOrStream;
      if (!Number.isInteger(id) || id < 1 || id > 0xffffffff)
        throw outOfRange("originOrStream", "> 0 && < 4294967296", id);
      if (!this[active]?.has(id)) return;
    } else {
      origin = originName(originOrStream, true);
    }
    if (alt.length + origin.length > 16382)
      fail(TypeError, "ERR_HTTP2_ALTSVC_LENGTH", "HTTP/2 ALTSVC frames are limited to 16382 bytes");
    const payload = Buffer.alloc(6 + origin.length + alt.length);
    payload.writeUInt32BE(id, 0);
    payload.writeUInt16BE(origin.length, 4);
    payload.write(origin + alt, 6, "latin1");
    this[control].send("altsvc", payload);
  };
  server.origin = function origin(...inputs) {
    if (this.destroyed) fail(Error, "ERR_HTTP2_INVALID_SESSION", "The session has been destroyed");
    if (!inputs.length) return;
    const names = inputs.map((value) => originName(value, false));
    const length = names.reduce((total, name) => total + 2 + name.length, 0);
    if (length > 16384) fail(TypeError, "ERR_HTTP2_ORIGIN_LENGTH", "HTTP/2 ORIGIN frames are limited to 16384 bytes");
    const payload = Buffer.alloc(length);
    let pos = 0;
    for (const name of names) {
      payload.writeUInt16BE(name.length, pos);
      payload.write(name, pos + 2, "ascii");
      pos += 2 + name.length;
    }
    this[control].send("origin", payload);
  };

  client.setNextStreamID = function setNextStreamID(id) {
    if (typeof id !== "number") throw invalidType("id", "of type number", id);
    if (!Number.isInteger(id) || id <= 0 || id > 0xffffffff) throw outOfRange("id", "> 0 and <= 4294967295", id);
    if (this.destroyed) fail(Error, "ERR_HTTP2_INVALID_SESSION", "The session has been destroyed");
    this[control].send("nextStreamID", id);
  };

  function setLocalWindowSize(size) {
    if (typeof size !== "number") throw invalidType("windowSize", "of type number", size);
    if (!Number.isInteger(size) || size < 0 || size > 0x7fffffff) {
      throw outOfRange("windowSize", ">= 0 && <= 2147483647", size);
    }
    if (this.destroyed) fail(Error, "ERR_HTTP2_INVALID_SESSION", "The session has been destroyed");
    this[control].send("window", size);
  }

  function settings(settings, callback) {
    const info = this[control];
    if (this.destroyed) fail(Error, "ERR_HTTP2_INVALID_SESSION", "The session has been destroyed");
    const data = encode(settings, info.isServer);
    if (callback !== undefined && typeof callback !== "function") invalid("callback", "of type function", callback);
    if (info.pending.length >= info.maxOutstandingSettings) {
      const error = Object.assign(new Error("Maximum number of pending settings acknowledgements"), {
        code: "ERR_HTTP2_MAX_PENDING_SETTINGS_ACK",
      });
      return this.destroy(error);
    }
    info.pending.push({ data, callback, start: clock() });
    info.send("settings", data);
  }

  function ping(payload, callback) {
    if (typeof payload === "function") {
      callback = payload;
      payload = undefined;
    }
    if (payload !== undefined && !ArrayBuffer.isView(payload)) {
      invalid("payload", "an instance of Buffer, TypedArray, or DataView", payload);
    }
    if (payload !== undefined && payload.byteLength !== 8) {
      fail(RangeError, "ERR_HTTP2_PING_LENGTH", "HTTP2 ping payload must be 8 bytes");
    }
    if (typeof callback !== "function") invalid("callback", "of type function", callback);
    if (this.destroyed) fail(Error, "ERR_HTTP2_INVALID_SESSION", "The session has been destroyed");
    const info = this[control];
    const data =
      payload === undefined
        ? Buffer.alloc(8)
        : Buffer.from(new Uint8Array(payload.buffer, payload.byteOffset, payload.byteLength));
    if (payload === undefined) data.writeDoubleBE(clock(), 0);
    const { AsyncResource } = require("node:async_hooks");
    const item = { resource: new AsyncResource("HTTP2PING"), callback, data, start: clock() };
    if (!info.connected || this.closed || info.pings.length >= info.maxPings) {
      process.nextTick(() => finishPing(item));
      return false;
    }
    info.pings.push(item);
    info.send("ping", data);
    return true;
  }

  const close = client.close;
  client.close = function (callback) {
    const result = Reflect.apply(close, this, arguments);
    this[detach]?.();
    return result;
  };

  for (const proto of [client, server]) {
    proto[Symbol.for("nodejs.rejection")] = function (error, event, stream) {
      if (event === "stream") stream.destroy(error);
      else this.destroy(error);
    };
    const destroy = proto.destroy;
    proto.destroy = function (error, code) {
      if (this.destroyed) return this;
      if (typeof error === "number") {
        code = error;
        error = undefined;
      }
      code ??= error ? 2 : 0;
      if (code && !error) {
        error = Object.assign(new Error("Session closed with error code " + code), { code: "ERR_HTTP2_SESSION_ERROR" });
      }
      this[shutdown] = { code, error };
      if ((code || this[control].isServer) && this[control].connected) this.goaway(code);
      return destroy.call(this, error);
    };
    Object.defineProperties(proto, {
      goaway: { value: goaway, writable: true, configurable: true },
      [init]: { value: initialize },
      setLocalWindowSize: { value: setLocalWindowSize, writable: true, configurable: true },
      settings: { value: settings, writable: true, configurable: true },
      ping: { value: ping, writable: true, configurable: true },
      connecting: {
        get() {
          return !this.destroyed && !this[control].connected;
        },
      },
      pendingSettingsAck: {
        get() {
          return this[control].connected && this[control].pending.length > 0;
        },
      },
      localSettings: {
        get() {
          return this.connecting || this.destroyed ? {} : this[control].local;
        },
      },
      remoteSettings: {
        get() {
          return this.connecting || this.destroyed ? {} : this[control].remote;
        },
      },
      bufferSize: {
        get() {
          let size = 0;
          const streams = this[active];
          if (streams) for (const stream of streams.values()) size += stream.bufferSize;
          return size;
        },
      },
      state: {
        get() {
          if (this.connecting || this.destroyed) return {};
          const { bytesWritten, bytesRead, ...state } = this[control].snapshot();
          return state;
        },
      },
    });
  }
});
