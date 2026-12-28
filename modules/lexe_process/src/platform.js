(function install(proc, validators, parseSignal, debug, setId, openStdio, isTTY, environmentFlags, pendingDeprecation) {
  "use strict";
  const { coded, invalidType, outOfRange } = validators;
  // Preserve the native EventEmitter instance while giving process its own
  // prototype. Changes to process.constructor.prototype must stay local.
  function process() {
    throw new TypeError("Illegal constructor");
  }
  Object.setPrototypeOf(process.prototype, Object.getPrototypeOf(proc));
  Object.setPrototypeOf(proc, process.prototype);
  Object.defineProperty(proc, Symbol.toStringTag, {
    value: "process",
    writable: true,
    configurable: false,
  });

  // Avoid allocating three TTY handles in every isolate at startup. The
  // module's named exports and global getters share one stream per fd.
  for (const [fd, name] of ["stdin", "stdout", "stderr"].entries()) {
    let stream;
    Object.defineProperty(proc, name, {
      enumerable: true,
      configurable: true,
      get() {
        if (!stream) {
          if (isTTY(fd) && typeof proc.getBuiltinModule === "function") {
            stream = terminal(fd);
          } else {
            stream = openStdio(proc, fd);
          }
        }
        return stream;
      },
    });
  }

  // The named process exports are initialized during node:stream linking.
  // Keep their identity stable without resolving net.Socket on that stack.
  function terminal(fd) {
    const target = { fd, isTTY: true, _isStdio: true };
    const lazy = new Proxy({}, {
      get(_, key) { initialize(); return Reflect.get(target, key); },
      has(_, key) { initialize(); return Reflect.has(target, key); },
      getPrototypeOf() { initialize(); return Object.getPrototypeOf(target); },
    });
    Object.setPrototypeOf(target, lazy);
    function initialize() {
      if (Object.getPrototypeOf(target) !== lazy) return;
      const tty = proc.getBuiltinModule("tty");
      const Stream = fd === 0 ? tty.ReadStream : tty.WriteStream;
      Object.setPrototypeOf(target, Stream.prototype);
      Stream.call(target, fd, { writable: false });
    }
    return target;
  }

  const finalization = proc.finalization;
  for (const [key, init] of [
    ["allowedNodeEnvironmentFlags", environmentFlags],
    ["finalization", () => finalization],
  ]) {
    let value;
    Object.defineProperty(proc, key, {
      enumerable: true, configurable: true,
      get() { return value ??= init(); },
      set(next) {
        Object.defineProperty(proc, key, { value: next, writable: true, enumerable: true, configurable: true });
      },
    });
  }

  // Expose only bindings implemented by this runtime. Keep the distinction
  // between an unavailable private binding and a missing method.
  const bindings = new Map();
  const restricted = !!proc.permission;
  let bindingWarned = false;
  proc.binding = function binding(name) {
    if (restricted) {
      throw coded(Error, "ERR_ACCESS_DENIED", "process.binding() is unsupported in permission mode.");
    }
    if (pendingDeprecation && !bindingWarned) {
      bindingWarned = true;
      proc.emitWarning("process.binding() is deprecated. Please use public APIs instead.",
        "DeprecationWarning", "DEP0111");
    }
    if (!bindings.has(name)) {
      let value;
      if (name === "constants") {
        value = Object.create(null);
        for (const id of ["os", "fs", "crypto", "zlib"]) {
          const mod = proc.getBuiltinModule(id);
          if (mod) value[id] = mod.constants;
        }
      } else if (name === "util") {
        const { types } = proc.getBuiltinModule("util");
        value = {};
        for (const key of ["isAnyArrayBuffer", "isArrayBuffer", "isArrayBufferView", "isAsyncFunction",
          "isDataView", "isDate", "isExternal", "isMap", "isMapIterator", "isNativeError", "isPromise",
          "isRegExp", "isSet", "isSetIterator", "isTypedArray", "isUint8Array"]) value[key] = types[key];
      } else if (name === "uv") {
        const { getSystemErrorName, getSystemErrorMap, getSystemErrorMessage } = proc.getBuiltinModule("util");
        let warned = false;
        value = {
          errname(errno) {
            if (pendingDeprecation && !warned) {
              warned = true;
              proc.emitWarning("Directly calling process.binding('uv').errname(<val>) is being " +
                "deprecated. Please make sure to use util.getSystemErrorName() instead.",
                "DeprecationWarning", "DEP0119");
            }
            return getSystemErrorName(errno);
          },
          getErrorMap: getSystemErrorMap,
          getErrorMessage: getSystemErrorMessage,
        };
        for (const [errno, [code]] of getSystemErrorMap()) value["UV_" + code] = errno;
      } else if (name === "config") {
        value = { hasOpenSSL: false, hasIntl: Boolean(globalThis.Intl), hasInspector: proc.features.inspector };
      } else {
        throw new Error("No such module: " + String(name));
      }
      bindings.set(name, value);
      proc.moduleLoadList.push("Binding " + name);
    }
    return bindings.get(name);
  };

  const clock = proc.hrtime;
  proc.hrtime = function hrtime(time) {
    const now = clock();
    if (time !== undefined) {
      if (!Array.isArray(time)) throw invalidType("time", "an instance of Array", time);
      if (time.length !== 2) throw outOfRange("time", "2", time.length);
      now[0] -= time[0];
      now[1] -= time[1];
      if (now[1] < 0) {
        now[0]--;
        now[1] += 1e9;
      }
    }
    return now;
  };
  proc.hrtime.bigint = clock.bigint;

  proc._rawDebug = function _rawDebug(...args) {
    debug(require("node:util").format(...args));
  };

  proc.kill = function kill(pid, signal = "SIGTERM") {
    const number = Number(pid);
    if ((typeof pid !== "number" && typeof pid !== "string") || number !== (number | 0)) {
      throw invalidType("pid", "of type number", pid);
    }
    const code =
      typeof signal === "number" && signal === (signal | 0)
        ? signal
        : typeof signal === "string"
          ? parseSignal(signal)
          : undefined;
    if (code === undefined) throw coded(TypeError, "ERR_UNKNOWN_SIGNAL", "Unknown signal: " + String(signal));
    const result = proc._kill(number, code);
    if (result) {
      const name = require("node:util").getSystemErrorName(result);
      throw Object.assign(new Error("kill " + name), { errno: result, code: name, syscall: "kill" });
    }
    return true;
  };

  function credential(name, id) {
    if (typeof id === "string") return id;
    if (typeof id !== "number") throw invalidType(name, "one of type number or string", id);
    if (!Number.isInteger(id)) throw outOfRange(name, "an integer", id);
    if (id < 0 || id > 0xffffffff) throw outOfRange(name, ">= 0 && <= 4294967295", id);
    return id;
  }

  if (setId) {
    for (const operation of ["setuid", "setgid", "seteuid", "setegid"]) {
      proc[operation] = (id) => setId(operation, credential("id", id));
    }
    const set = proc.setgroups,
      init = proc.initgroups;
    proc.setgroups = function setgroups(groups) {
      if (!Array.isArray(groups)) throw invalidType("groups", "an instance of Array", groups);
      const ids = [];
      for (let i = 0; i < groups.length; i++) {
        ids.push(credential(`groups[${i}]`, groups[i]));
      }
      set(ids);
    };
    proc.initgroups = function initgroups(user, extraGroup) {
      init(credential("user", user), credential("extraGroup", extraGroup));
    };
  }
  const replace = proc.execve;
  if (!replace) return;
  function invalidValue(key, reason, input) {
    const text = require("node:util").inspect(input);
    return coded(TypeError, "ERR_INVALID_ARG_VALUE", `The argument '${key}' must be ${reason}. Received ${text}`);
  }
  proc.execve = function execve(execPath, args, env = proc.env) {
    if (typeof execPath !== "string") throw invalidType("execPath", "of type string", execPath);
    if (execPath.includes("\0")) throw invalidValue("execPath", "a string without null bytes", execPath);
    if (!Array.isArray(args)) throw invalidType("args", "an instance of Array", args);
    const argv = [];
    for (let i = 0; i < args.length; i++) {
      const value = args[i];
      if (typeof value !== "string" || value.includes("\0")) {
        throw invalidValue(`args[${i}]`, "a string without null bytes", value);
      }
      argv.push(value);
    }
    if (env === null || typeof env !== "object" || Array.isArray(env)) {
      throw invalidType("env", "of type object", env);
    }
    const envp = [];
    for (const [key, value] of Object.entries(env)) {
      if (typeof value !== "string" || key.includes("\0") || value.includes("\0")) {
        throw invalidValue("env", "an object with string keys and values without null bytes", env);
      }
      envp.push(key + "=" + value);
    }
    try {
      replace(execPath, argv, envp);
    } catch (error) {
      if (error.syscall !== "execve") throw error;
      debug("process.execve failed with error code " + error.code + "\n" + error.stack);
      proc.abort();
    }
  };
});
