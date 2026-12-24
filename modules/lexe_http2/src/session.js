(function (http2, client, server, { pack, unpack, invalid, fail }) {
  const init = Symbol.for("lexe.http2.session");
  const control = Symbol("session control");
  const clock = () => globalThis.performance?.now?.() ?? Date.now();
  const defaults = {
    ...http2.getDefaultSettings(),
    maxHeaderListSize: 0xffffffff, maxHeaderSize: 0xffffffff,
  };

  function encode(settings, isServer) {
    const data = pack(settings);
    if (settings?.initialWindowSize > 0x7fffffff) {
      fail(RangeError, "ERR_HTTP2_INVALID_SETTING_VALUE",
        'Invalid value for setting "initialWindowSize": ' + settings.initialWindowSize);
    }
    // SETTINGS_ENABLE_PUSH is a client-only setting.
    return isServer && settings?.enablePush !== undefined
      ? pack({ ...settings, enablePush: undefined }) : data;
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

  function initialize(options, isServer, send, snapshot) {
    const initial = encode(options?.settings ?? {}, isServer);
    const filter = options?.remoteCustomSettings && new Set(options.remoteCustomSettings);
    const pending = [{ data: initial, start: clock() }];
    const pings = [];
    const info = this[control] = {
      isServer, send, snapshot, pending, pings, connected: false,
      maxPings: options?.maxOutstandingPings ?? 10,
      local: merge(defaults, unpack(initial)),
      remote: { ...defaults, maxConcurrentStreams: options?.peerMaxConcurrentStreams ?? 100 },
    };
    // Native client connections are driven by h2, outside net.Socket.
    // Expose their lifetime without handing out a second transport reader.
    if (!isServer && typeof require === "function" && !options?.createConnection) {
      const socket = new (require("node:events").EventEmitter)();
      this.socket = socket;
      socket.encrypted = this.encrypted;
      socket.destroyed = false;
      socket.connecting = true;
      socket.address = () => socket.localAddress === undefined ? {} :
        { address: socket.localAddress, family: socket.localFamily, port: socket.localPort };
      for (const method of ["ref", "unref", "setTimeout"])
        socket[method] = (...args) => { this[method](...args); return socket; };
      for (const method of ["read", "write", "pause", "resume", "end", "destroy"])
        socket[method] = () => fail(Error, "ERR_HTTP2_NO_SOCKET_MANIPULATION",
          "HTTP/2 sockets should not be directly manipulated");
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
    let firstRemote = true;
    this.once("close", () => {
      for (const item of pings.splice(0)) finishPing(item);
      for (const item of pending.splice(0)) {
        if (item.callback) {
          item.callback(Object.assign(new Error("HTTP2 session is closed"),
            { code: "ERR_HTTP2_INVALID_SESSION" }));
        }
      }
    });

    function notify(type, data) {
      if (type === "connected") {
        info.connected = true;
      } else if (type === "settings") {
        info.remote = merge(firstRemote ? defaults : info.remote, unpack(data), filter);
        firstRemote = false;
        this.emit("remoteSettings", info.remote);
      } else if (type === "ack") {
        const item = pending.shift();
        if (!item) return;
        info.local = merge(info.local, unpack(item.data));
        if (pending.length) send("settings", pending[0].data);
        item.callback?.(null, info.local, clock() - item.start);
        this.emit("localSettings", info.local);
      } else if (type === "ping") {
        this.emit("ping", data);
      } else if (type === "pong") {
        const idx = pings.findIndex(item => item.data.equals(data));
        if (idx !== -1) finishPing(pings.splice(idx, 1)[0], data);
      } else if (type === "goaway") {
        this.emit("goaway", data.readUInt32BE(4), data.readUInt32BE(0) & 0x7fffffff,
          data.length > 8 ? data.subarray(8) : undefined);
      }
    }
    return { initial, notify: notify.bind(this) };
  }

  function setLocalWindowSize(size) {
    if (typeof size !== "number") invalid("windowSize", "of type number", size);
    if (!Number.isInteger(size) || size < 0 || size > 0x7fffffff) {
      fail(RangeError, "ERR_OUT_OF_RANGE", "windowSize must be an integer between 0 and 2147483647");
    }
    if (this.destroyed) fail(Error, "ERR_HTTP2_INVALID_SESSION", "The session has been destroyed");
    this[control].send("window", size);
  }

  function settings(settings, callback) {
    const info = this[control];
    if (this.destroyed) fail(Error, "ERR_HTTP2_INVALID_SESSION", "The session has been destroyed");
    const data = encode(settings, info.isServer);
    if (callback !== undefined && typeof callback !== "function") invalid("callback", "of type function", callback);
    if (info.pending.push({ data, callback, start: clock() }) === 1) info.send("settings", data);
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
    const data = payload === undefined ? Buffer.alloc(8)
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

  for (const proto of [client, server]) {
    Object.defineProperties(proto, {
      [init]: { value: initialize },
      setLocalWindowSize: { value: setLocalWindowSize, writable: true, configurable: true },
      settings: { value: settings, writable: true, configurable: true },
      ping: { value: ping, writable: true, configurable: true },
      connecting: { get() { return !this.destroyed && !this[control].connected; } },
      pendingSettingsAck: { get() { return this[control].connected && this[control].pending.length > 0; } },
      localSettings: { get() { return this.connecting || this.destroyed ? {} : this[control].local; } },
      remoteSettings: { get() { return this.connecting || this.destroyed ? {} : this[control].remote; } },
      state: { get() { return this.connecting || this.destroyed ? {} : this[control].snapshot(); } },
    });
  }
})
