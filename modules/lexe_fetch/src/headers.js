// SPDX-License-Identifier: Apache-2.0
(function (proto, read) {
  "use strict";
  const { apply } = Reflect;
  const { create, defineProperty, getPrototypeOf } = Object;
  const states = new WeakMap();
  const iterator = create(
    getPrototypeOf(getPrototypeOf([][Symbol.iterator]()))
  );
  defineProperty(iterator, Symbol.toStringTag, {
    value: "Headers Iterator",
    configurable: true,
  });
  iterator.next = function next() {
    const state = states.get(this);
    if (!state) throw new TypeError("Invalid Headers iterator");
    const pair = state.owner && read(state.owner, state.index++);
    if (!pair) {
      state.owner = null;
      return { value: undefined, done: true };
    }
    return { value: state.kind === 2 ? pair : pair[state.kind], done: false };
  };
  function make(owner, kind) {
    read(owner); // Validate the brand, including when empty.
    const result = create(iterator);
    states.set(result, { owner, kind, index: 0 });
    return result;
  }
  const methods = {
    keys() {
      return make(this, 0);
    },
    values() {
      return make(this, 1);
    },
    entries() {
      return make(this, 2);
    },
    forEach(callback, thisArg = undefined) {
      const it = make(this, 2);
      if (typeof callback !== "function")
        throw new TypeError("Expected a function");
      for (const [key, value] of it)
        apply(callback, thisArg, [value, key, this]);
    },
  };
  for (const name of Object.keys(methods)) {
    defineProperty(proto, name, {
      value: methods[name],
      configurable: true,
      enumerable: true,
      writable: true,
    });
  }
  defineProperty(proto, Symbol.iterator, {
    value: methods.entries,
    configurable: true,
    writable: true,
  });
});
