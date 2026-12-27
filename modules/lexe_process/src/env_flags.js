(function makeFlags(spec) {
  "use strict";
  let flags;
  function get() {
    if (flags) return flags;
    flags = new Set();
    for (const name of spec.trim().split(/\s+/)) {
      if (name.startsWith("--[no-]")) {
        flags.add("--" + name.slice(7));
        flags.add("--no-" + name.slice(7));
      } else flags.add(name);
    }
    return flags;
  }
  // Hold the actual members separately so Set.prototype methods cannot
  // mutate the allowlist, even when called with an explicit receiver.
  class NodeEnvironmentFlagsSet extends Set {
    get size() {
      return get().size;
    }
    has(value) {
      if (typeof value !== "string") return false;
      const name = value.replaceAll("_", "-").split("=", 1)[0];
      return name.startsWith("-") ? get().has(name) : get().has("--" + name) || get().has("-" + name);
    }
    keys() {
      return get().keys();
    }
    values() {
      return get().values();
    }
    entries() {
      return get().entries();
    }
    [Symbol.iterator]() {
      return this.values();
    }
    forEach(fn, thisArg) {
      get().forEach((name) => Reflect.apply(fn, thisArg, [name, name, this]));
    }
    add() {
      return this;
    }
    delete() {
      return false;
    }
    clear() {}
  }
  return Object.freeze(new NodeEnvironmentFlagsSet());
});
