(Module, nativeStat, pendingDeprecation) => {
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
  let wrapper;
  let wrap = (script) => wrapper[0] + script + wrapper[1];
  Object.defineProperties(Module, {
    wrap: {
      get() { return wrap; },
      set(value) { wrap = value; },
    },
    wrapper: {
      get() { return wrapper; },
      set(value) { wrapper = value; },
    },
  });
  const parents = new WeakMap();
  const getParent = parents.get.bind(parents);
  const setParent = parents.set.bind(parents);
  function warnParent() {
    if (!pendingDeprecation) return;
    pendingDeprecation = false;
    process.emitWarning("module.parent is deprecated due to accuracy issues. Please use " +
      "require.main to find program entry point instead.", "DeprecationWarning", "DEP0144");
  }
  Object.defineProperty(Module.prototype, "parent", {
    get() { warnParent(); return getParent(this); },
    set(value) { warnParent(); setParent(this, value); },
  });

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
  function circularExports(exports, begin) {
    if (begin) {
      if (getPrototypeOf(exports) !== objectPrototype || exports.__esModule || !isExtensible(exports)) return;
      setPrototypeOf(exports, prototype);
      add(exports);
    } else if (remove(exports) && getPrototypeOf(exports) === prototype) {
      setPrototypeOf(exports, objectPrototype);
    }
  }
  return { circularExports, getParent, setParent };
};
