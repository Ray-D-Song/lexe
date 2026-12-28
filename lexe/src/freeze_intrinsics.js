(() => {
  const seen = new Set();
  function freeze(root) {
    if (root == null || seen.has(root) || (typeof root !== "object" && typeof root !== "function")) return;
    seen.add(root);
    for (const key of Reflect.ownKeys(root)) {
      const descriptor = Object.getOwnPropertyDescriptor(root, key);
      freeze(descriptor.value);
      freeze(descriptor.get);
      freeze(descriptor.set);
    }
    Object.freeze(root);
  }
  const roots = [
    Object,
    Function,
    Array,
    Map,
    Set,
    WeakMap,
    WeakSet,
    String,
    Symbol,
    Number,
    Boolean,
    BigInt,
    RegExp,
    Date,
    Error,
    TypeError,
    RangeError,
    EvalError,
    URIError,
    SyntaxError,
    ReferenceError,
    AggregateError,
    ArrayBuffer,
    DataView,
    Int8Array,
    Uint8Array,
    Uint8ClampedArray,
    Int16Array,
    Uint16Array,
    Int32Array,
    Uint32Array,
    Float32Array,
    Float64Array,
    BigInt64Array,
    BigUint64Array,
    Math,
    JSON,
    Reflect,
    Promise,
    Object.getPrototypeOf(Uint8Array),
  ];
  // A non-writable inherited data property blocks assignment even on a
  // mutable child. Freeze the prototype, but permit an own override there.
  const inheritedValues = [];
  for (const ctor of roots) {
    const proto = ctor.prototype;
    if (proto == null) continue;
    for (const key of Reflect.ownKeys(proto)) {
      const descriptor = Object.getOwnPropertyDescriptor(proto, key);
      if (!descriptor.configurable || !descriptor.writable) continue;
      const inherited = descriptor.value;
      inheritedValues.push(inherited);
      Object.defineProperty(proto, key, {
        enumerable: descriptor.enumerable,
        configurable: true,
        get() { return inherited; },
        set(value) {
          if (this === proto) throw new TypeError("Cannot assign to read only property " + String(key));
          Object.defineProperty(this, key, { value, writable: true, enumerable: true, configurable: true });
        },
      });
    }
  }
  for (const root of roots) freeze(root);
  for (const value of inheritedValues) freeze(value);
  if (globalThis.console) Object.freeze(globalThis.console);
  Object.defineProperty(globalThis, "globalThis", { value: globalThis, configurable: false, writable: false });
})();
