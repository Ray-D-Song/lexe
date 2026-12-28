// SPDX-License-Identifier: Apache-2.0
((Frame, AsyncResource, validators) => {
  "use strict";
  const { invalidType, validateFunction } = validators;
  return class AsyncLocalStorage {
    #defaultValue;
    #name;
    constructor(options = {}) {
      if (!options || typeof options !== "object" || Array.isArray(options))
        throw invalidType("options", "of type object", options);
      this.#defaultValue = options.defaultValue;
      this.#name = options.name === undefined ? "" : `${options.name}`;
    }

    get name() { return this.#name; }
    static bind(fn) { return AsyncResource.bind(fn); }
    static snapshot() { return AsyncResource.bind((fn, ...args) => fn(...args)); }
    disable() { Frame.disable(this); }
    enterWith(store) { Frame.set(new Frame(this, store)); }

    getStore() {
      const frame = Frame.current();
      return frame?.has(this) ? frame.get(this) : this.#defaultValue;
    }

    run(store, callback, ...args) {
      validateFunction(callback, "callback");
      const prior = this.getStore();
      if (Object.is(store, prior)) return Reflect.apply(callback, null, args);
      const scope = new Frame(this, store);
      const previous = Frame.exchange(scope);
      try {
        return Reflect.apply(callback, null, args);
      } finally {
        // Preserve other stores changed inside the callback. Restoring
        // the old frame by reference would let a later disable() mutate
        // snapshots that were captured before this run.
        if (!previous && Frame.current() === scope) {
          Frame.set(undefined);
        } else {
          const restored = new Frame();
          if (previous?.has(this)) restored.set(this, prior);
          else restored.delete(this);
          Frame.set(restored.size ? restored : undefined);
        }
      }
    }

    exit(fn, ...args) { return this.run(undefined, fn, ...args); }
  };
})
