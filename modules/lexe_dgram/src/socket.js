// Node handles overload resolution and type errors synchronously, even
// when binding or resolving the destination will finish asynchronously.
(function (proto, state, fd, clusterOptions, receiving, stopReceiving, validators) {
  "use strict";
  const { coded, invalidType } = validators;
  const { bind, send, close, setMulticastLoopback } = proto;
  const bufferType = "of type string or an instance of Buffer, TypedArray, or DataView";
  const isBuffer = (x) => typeof x === "string" || ArrayBuffer.isView(x);
  function check(socket) {
    if (state(socket) < 0) throw coded(Error, "ERR_SOCKET_DGRAM_NOT_RUNNING", "Not running");
  }
  function checkType(value, type, name) {
    if (typeof value !== type) throw invalidType(name, "of type " + type, value);
  }
  proto[Symbol.for("lexe.ipc.handle")] = function () {
    return [this.type, fd(this)];
  };
  proto[Symbol.for("lexe.cluster.options")] = function () {
    return clusterOptions(this);
  };
  proto.bind = function (...args) {
    if (typeof args.at(-1) !== "function") return bind.apply(this, args);
    const callback = args.pop();
    const cleanup = () => {
      this.removeListener("error", cleanup);
      this.removeListener("listening", listening);
    };
    const listening = () => {
      cleanup();
      callback.call(this);
    };
    this.on("error", cleanup);
    this.on("listening", listening);
    try {
      return bind.apply(this, args);
    } catch (error) {
      cleanup();
      throw error;
    }
  };
  proto.send = function (msg, ...args) {
    if (Array.isArray(msg)) {
      if (!msg.every(isBuffer)) throw invalidType("buffer list arguments", bufferType, msg);
    } else if (!isBuffer(msg)) {
      throw invalidType("buffer", bufferType, msg);
    }
    const sliced = args[3] != null || (args[2] != null && typeof args[2] !== "function");
    const index = sliced ? 2 : 0;
    const address = args[index + 1];
    if (
      address != null &&
      typeof address !== "function" &&
      typeof address !== "string" &&
      !(index === 0 && typeof address === "number" && state(this) === 3)
    ) {
      throw invalidType("address", "of type string", address);
    }
    return send.call(this, msg, ...args);
  };
  proto.sendto = function (msg, offset, length, port, address, callback) {
    checkType(offset, "number", "offset");
    checkType(length, "number", "length");
    checkType(port, "number", "port");
    checkType(address, "string", "address");
    return this.send(msg, offset, length, port, address, callback);
  };
  proto.close = function (callback) {
    return typeof callback === "function" ? close.call(this, callback) : close.call(this);
  };
  proto[Symbol.asyncDispose] = function () {
    if (state(this) < 0) return Promise.resolve();
    return new Promise((resolve) => this.close(resolve));
  };
  for (const name of ["setTTL", "setMulticastTTL"]) {
    const set = proto[name];
    proto[name] = function (ttl) {
      checkType(ttl, "number", "ttl");
      return set.call(this, ttl);
    };
  }
  proto.setMulticastLoopback = function (value) {
    setMulticastLoopback.call(this, Boolean(value));
    return value;
  };
  for (const name of [
    "addMembership",
    "dropMembership",
    "setMulticastInterface",
    "addSourceSpecificMembership",
    "dropSourceSpecificMembership",
  ]) {
    const update = proto[name];
    proto[name] = function (...args) {
      check(this);
      if (name.includes("SourceSpecific")) {
        checkType(args[0], "string", "sourceAddress");
        checkType(args[1], "string", "groupAddress");
      } else if (name === "setMulticastInterface") {
        checkType(args[0], "string", "interfaceAddress");
      } else if (!args[0]) {
        throw coded(TypeError, "ERR_MISSING_ARGS", 'The "multicastAddress" argument must be specified');
      }
      return update.apply(this, args);
    };
  }

  // The legacy properties issue a warning once per accessor. Accessing
  // them should not change the live socket's native ownership.
  function deprecated(name) {
    let warned = false;
    return () => {
      if (!warned) {
        warned = true;
        process.emitWarning("Socket.prototype." + name + " is deprecated", "DeprecationWarning", "DEP0112");
      }
    };
  }
  for (const name of ["_handle", "_receiving", "_bindState", "_queue", "_reuseAddr"]) {
    const warnGet = deprecated(name),
      warnSet = deprecated(name);
    const key = Symbol(name);
    Object.defineProperty(proto, name, {
      configurable: true,
      get() {
        warnGet();
        if (key in this) return this[key];
        const phase = state(this);
        if (name === "_handle") return phase < 0 ? null : this;
        if (name === "_receiving") return receiving(this);
        if (name === "_bindState") return Math.min(2, Math.max(phase, 0));
      },
      set(value) {
        warnSet();
        this[key] = value;
      },
    });
  }
  for (const name of ["_healthCheck", "_stopReceiving"]) {
    const warn = deprecated(name + "()");
    proto[name] = function () {
      warn();
      if (name === "_stopReceiving") stopReceiving(this);
      else check(this);
    };
  }
});
