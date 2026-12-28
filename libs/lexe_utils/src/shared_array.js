(create, has, access) => {
  "use strict";
  const { defineProperty, defineProperties } = Object;
  const { trunc } = Math;
  const apply = Reflect.apply;
  function SharedArray(length = 0) {
    const n = trunc(+length) || 0;
    if (n < 0 || n > 2 ** 26) throw new RangeError("SharedArray length out of range");
    return create(n);
  }
  defineProperties(SharedArray, {
    prototype: { value: null, writable: false },
    isSharedArray: {
      value: function isSharedArray(value) { return has(value); },
      configurable: true, writable: true,
    },
    [Symbol.hasInstance]: { value: (value) => has(value) },
  });
  defineProperty(globalThis, "SharedArray", { value: SharedArray, writable: true, configurable: true });

  // SharedArray uses property keys. Preserve the intrinsic typed-array
  // operations (and their conversion/error order) for every other receiver.
  for (const op of ["load", "store", "exchange", "compareExchange"]) {
    const original = Atomics[op];
    const fn = { [op](target, key) {
      if (!has(target)) return apply(original, this, arguments);
      if (op === "load") return target[key];
      const name = String(key);
      const index = name >>> 0;
      if (String(index) !== name || index >= target.length)
        throw new TypeError("Cannot write " + name + " on an object with fixed layout");
      if (op === "store") return target[index] = arguments[2];
      if (op === "exchange") return access(target, index, arguments[2], undefined);
      return access(target, index, arguments[3], undefined, arguments[2]);
    } }[op];
    defineProperty(fn, "length", { value: original.length });
    Atomics[op] = fn;
  }
}
