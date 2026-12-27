(Module, nativeStat) => {
  let stat = nativeStat;
  Object.defineProperty(Module, "_stat", {
    configurable: true,
    enumerable: true,
    get() {
      return stat;
    },
    set(value) {
      stat = value;
      process.emitWarning(
        "Module._stat is an experimental feature and might change at any time",
        "ExperimentalWarning"
      );
    },
  });
  Module.wrap = (script) => Module.wrapper[0] + script + Module.wrapper[1];

  // During a cycle the initially exported object is shared by identity.
  // Temporarily intercept only reads that would fall through its prototype.
  const warn = (key) =>
    process.emitWarning(
      `Accessing non-existent property '${String(key)}' of module exports inside circular dependency`
    );
  const { has, get, getOwnPropertyDescriptor, setPrototypeOf } = Reflect;
  const { getPrototypeOf, isExtensible, prototype: objectPrototype } = Object;
  const prototype = new Proxy(
    {},
    {
      get(target, key, receiver) {
        if (key !== "__esModule" && !has(target, key)) warn(key);
        return get(target, key, receiver);
      },
      getOwnPropertyDescriptor(target, key) {
        if (key !== "__esModule" && !has(target, key)) warn(key);
        return getOwnPropertyDescriptor(target, key);
      },
    }
  );
  const active = new WeakSet();
  const add = active.add.bind(active);
  const remove = active.delete.bind(active);
  return function circularExports(exports, begin) {
    if (begin) {
      if (getPrototypeOf(exports) !== objectPrototype || exports.__esModule || !isExtensible(exports)) return;
      setPrototypeOf(exports, prototype);
      add(exports);
    } else if (remove(exports) && getPrototypeOf(exports) === prototype) {
      setPrototypeOf(exports, objectPrototype);
    }
  };
};
