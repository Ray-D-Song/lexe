(() => {
  const load = globalThis.require;
  if (typeof load !== "function") return;
  for (const name of load("node:module").builtinModules) {
    if (!/^[a-z][a-z0-9_]*$/.test(name) || name in globalThis) continue;
    const set = value => Object.defineProperty(globalThis, name, {
      value, writable: true, configurable: true,
    });
    Object.defineProperty(globalThis, name, {
      configurable: true,
      get() {
        const value = load("node:" + name);
        set(value);
        return value;
      },
      set,
    });
  }
})();
