(create) => {
  "use strict";
  // Capture intrinsics in both realms before executing application code.
  const { apply, defineProperty } = Reflect;
  const { hasOwn } = Object;
  const { trunc } = Math;
  const { TypeError, String, Promise, eval: evaluate } = globalThis;
  function message(error) {
    try {
      return String(error);
    } catch {
      return "ShadowRealm evaluation failed";
    }
  }
  function wrap(target, otherWrap) {
    if (target == null || (typeof target !== "object" && typeof target !== "function")) return target;
    if (typeof target !== "function") throw new TypeError("Cannot pass an object across a ShadowRealm boundary");
    // Method functions, like wrapped functions, are not constructors.
    const callback = {
      wrapped(...args) {
        try {
          const converted = { __proto__: null, length: args.length };
          for (let i = 0; i < args.length; i++) converted[i] = otherWrap(args[i], wrap);
          return wrap(apply(target, otherWrap(this, wrap), converted), otherWrap);
        } catch (error) {
          throw new TypeError(message(error));
        }
      },
    }.wrapped;
    try {
      const length = hasOwn(target, "length") ? target.length : 0;
      const name = target.name;
      defineProperty(callback, "length", { value: typeof length === "number" && length > 0 ? trunc(length) : 0 });
      defineProperty(callback, "name", { value: typeof name === "string" ? name : "" });
    } catch (error) {
      throw new TypeError(message(error));
    }
    return callback;
  }

  // Never return the namespace or forward a child Promise to the caller.
  async function load(specifier, name, success, failure) {
    try {
      const module = await import(specifier);
      if (!hasOwn(module, name)) throw new TypeError("Module has no export named " + name);
      success(module[name]);
    } catch (error) {
      failure(message(error));
    }
  }
  class ShadowRealm {
    #bridge = create();

    evaluate(sourceText) {
      if (typeof sourceText !== "string") throw new TypeError("sourceText must be a string");
      const bridge = this.#bridge;
      try {
        return wrap(bridge.evaluate(sourceText), bridge.wrap);
      } catch (error) {
        throw new TypeError(message(error));
      }
    }

    importValue(specifier, exportName) {
      const text = String(specifier);
      if (typeof exportName !== "string") throw new TypeError("exportName must be a string");
      const bridge = this.#bridge;
      return new Promise((resolve, reject) => {
        bridge.load(
          text,
          exportName,
          (value) => {
            try {
              resolve(wrap(value, bridge.wrap));
            } catch (error) {
              reject(new TypeError(message(error)));
            }
          },
          (reason) => reject(new TypeError(reason))
        );
      });
    }
  }
  defineProperty(ShadowRealm.prototype, Symbol.toStringTag, { value: "ShadowRealm", configurable: true });
  defineProperty(globalThis, "ShadowRealm", { value: ShadowRealm, configurable: true, writable: true });
  return { __proto__: null, evaluate, load, wrap };
};
