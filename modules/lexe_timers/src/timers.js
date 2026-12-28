(function install(nativeTimeout, nativeInterval, nativeImmediate, clear, enqueue, getPromises, options) {
  "use strict";
  const { validators, timeoutProto, immediateProto } = options;
  const { validateFunction } = validators;
  const apply = Reflect.apply;
  const process = globalThis.process;
  const warned = new Set();
  function duration(delay) {
    const ms = delay === undefined ? 1 : +delay;
    if (ms >= 1 && ms <= 0x7fffffff) return ms;
    let type, message;
    if (ms > 0x7fffffff) {
      type = "TimeoutOverflowWarning";
      message = "does not fit into a 32-bit signed integer.";
    } else if (ms < 0) {
      type = "TimeoutNegativeWarning";
      message = "is a negative number.";
    } else if (Number.isNaN(ms)) {
      type = "TimeoutNaNWarning";
      message = "is not a number.";
    }
    if (type && !warned.has(type)) {
      if (type !== "TimeoutOverflowWarning") warned.add(type);
      (process ?? globalThis.process)?.emitWarning(`${ms} ${message}\nTimeout duration was set to 1.`, type);
    }
    return 1;
  }

  function queueMicrotask(callback) {
    validateFunction(callback);
    enqueue(callback);
  }

  function listOnTimeout(handle, args) {
    if (handle._onTimeout) apply(handle._onTimeout, handle, args);
  }
  function start(callback, delay, args, repeat) {
    validateFunction(callback);
    const ms = duration(delay);
    const schedule = repeat ? nativeInterval : nativeTimeout;
    const handle = schedule(function processTimers() {
      try {
        listOnTimeout(handle, args);
      } finally {
        if (!handle._onTimeout || handle._idleTimeout < 0 || (repeat && !handle._repeat)) {
          clearTimeout(handle);
        } else if (!repeat && handle._repeat) {
          handle.refresh();
        }
      }
    }.bind(process), ms);
    handle._idleTimeout = ms;
    handle._repeat = repeat ? ms : null;
    handle._onTimeout = callback;
    return handle;
  }

  function setTimeout(callback, delay, ...args) {
    return start(callback, delay, args, false);
  }

  function setInterval(callback, delay, ...args) {
    return start(callback, delay, args, true);
  }

  function setImmediate(callback, ...args) {
    validateFunction(callback);
    const handle = nativeImmediate(function processImmediate() {
      const fn = handle._onImmediate;
      handle._onImmediate = null;
      if (fn) apply(fn, handle, args);
    });
    handle._onImmediate = callback;
    return handle;
  }

  function clearTimeout(handle) {
    clear(handle, false);
    if (handle instanceof Timeout) handle._onTimeout = null;
  }

  function clearInterval(handle) {
    clearTimeout(handle);
  }

  function clearImmediate(handle) {
    clear(handle, true);
    if (handle instanceof Immediate) handle._onImmediate = null;
  }

  function Timeout() {
    throw new TypeError("Illegal constructor");
  }
  function Immediate() {
    throw new TypeError("Illegal constructor");
  }
  for (const [ctor, proto, dispose] of [
    [Timeout, timeoutProto, clearTimeout],
    [Immediate, immediateProto, clearImmediate],
  ]) {
    ctor.prototype = proto;
    Object.defineProperty(proto, "constructor", { value: ctor, configurable: true, writable: true });
    proto[Symbol.dispose] = function () {
      dispose(this);
    };
    for (const key of ["ref", "unref"]) {
      const native = proto[key];
      proto[key] = function () {
        if (this instanceof ctor) apply(native, this, []);
        return this;
      };
    }
  }
  timeoutProto[Symbol.toPrimitive] = function () {
    return this.valueOf();
  };
  for (const fn of [setTimeout, setImmediate]) {
    Object.defineProperty(fn, Symbol.for("nodejs.util.promisify.custom"), {
      configurable: true,
      enumerable: true,
      get() {
        return getPromises()[fn.name];
      },
    });
  }
  const api = { setTimeout, setInterval, setImmediate, clearTimeout, clearInterval, clearImmediate, queueMicrotask };
  Object.assign(globalThis, api);
  return api;
});
