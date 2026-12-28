// SPDX-License-Identifier: Apache-2.0
(function (getFn, setFn, hasFn, delFn, keysFn, { log, savedStack, pendingDeprecation }) {
  function assign(key, value) {
    if (pendingDeprecation && typeof value !== "string" && typeof value !== "number" && typeof value !== "boolean") {
      pendingDeprecation = false;
      process.emitWarning("Assigning any value other than a string, number, or boolean to a " +
        "process.env property is deprecated. Please make sure to convert the value " +
        "to a string before setting process.env with it.", "DeprecationWarning", "DEP0104");
    }
    setFn(key, `${value}`);
  }
  const { getOwnPropertyDescriptor, defineProperty } = Reflect;
  const { hasOwn } = Object;
  const NativeError = Error;
  let tracing = false;
  function trace(op, key) {
    // A custom stack formatter can itself read process.env.
    if (tracing) return;
    tracing = true;
    try {
      let stack;
      if (savedStack) {
        try {
          const err = new NativeError();
          stack = savedStack(err) || err.stack;
        } catch {}
      }
      log(op, key, typeof stack === "string" ? stack : undefined);
    } finally {
      tracing = false;
    }
  }
  return new Proxy({}, {
    get(t, p) {
      if (typeof p !== "string") return t[p];
      if (log) trace("get", p);
      return getFn(p) ?? t[p];
    },
    set(_t, p, v) {
      if (typeof p === "symbol") throw new TypeError("Cannot convert a Symbol value to a string");
      if (log) trace("set", p);
      assign(p, v);
      return true;
    },
    has(t, p) {
      if (typeof p !== "string") return p in t;
      if (log) trace("query", p);
      return hasFn(p) || p in t;
    },
    deleteProperty(t, p) {
      if (typeof p !== "string") return delete t[p];
      if (log) trace("delete", p);
      delFn(p);
      return true;
    },
    ownKeys() {
      if (log) trace("enumerate environment variables");
      return keysFn();
    },
    getOwnPropertyDescriptor(t, p) {
      if (typeof p !== "string") return getOwnPropertyDescriptor(t, p);
      if (log) trace("query", p);
      const v = getFn(p);
      return v === undefined ? undefined : { value: v, writable: true, enumerable: true, configurable: true };
    },
    defineProperty(t, p, desc) {
      if (typeof p !== "string") return defineProperty(t, p, desc);
      if (!hasOwn(desc, "value") || !desc.configurable || !desc.enumerable || !desc.writable) {
        const reason = hasOwn(desc, "get") || hasOwn(desc, "set")
          ? "does not accept an accessor(getter/setter) descriptor"
          : "only accepts a configurable, writable, and enumerable data descriptor";
        throw Object.assign(new TypeError("'process.env' " + reason), {
          code: "ERR_INVALID_OBJECT_DEFINE_PROPERTY"
        });
      }
      if (log) trace("set", p);
      assign(p, desc.value);
      return true;
    },
  });
})
