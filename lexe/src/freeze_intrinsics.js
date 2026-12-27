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
  for (const root of [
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
  ])
    freeze(root);
})();
