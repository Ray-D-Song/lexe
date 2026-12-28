// SPDX-License-Identifier: Apache-2.0
// Web IDL checks the receiver before coercing arguments. Keep the Rust
// classes as the source of truth, including across realms and subclasses.
(function (isUrl, isParams, remaining, isIterator) {
  "use strict";
  const {
    defineProperty: define,
    getOwnPropertyDescriptor: descriptor,
    getPrototypeOf,
  } = Object;
  const { apply } = Reflect;
  const inspect = Symbol.for("nodejs.util.inspect.custom");
  function fail(code, message) {
    const error = new TypeError(message);
    if (code) error.code = code;
    throw error;
  }
  function check(receiver, params, method) {
    if (params) {
      if (!isParams(receiver))
        fail(
          "ERR_INVALID_THIS",
          'Value of "this" must be of type URLSearchParams'
        );
    } else if (!isUrl(receiver)) {
      fail(
        null,
        method
          ? "Receiver must be an instance of class URL"
          : "Cannot read private member #context from an object whose class did not declare it"
      );
    }
  }
  for (const name of ["parse", "canParse"]) define(URL, name, { enumerable: true });
  for (const [ctor, params] of [
    [URL, false],
    [URLSearchParams, true],
  ]) {
    const proto = ctor.prototype;
    define(globalThis, ctor.name, { enumerable: false });
    define(proto, Symbol.toStringTag, { value: ctor.name, configurable: true });
    // Register in Web IDL order independently of the native class's
    // method and accessor tables. Redefining a property keeps its position.
    const members = params
      ? ["size", "append", "delete", "get", "getAll", "has", "set", "sort",
         "entries", "forEach", "keys", "values", "toString"]
      : ["toString", "href", "origin", "protocol", "username", "password",
         "host", "hostname", "port", "pathname", "search", "searchParams", "hash", "toJSON"];
    for (const name of members) {
      const { value, get, set } = descriptor(proto, name);
      delete proto[name];
      if (get) {
        const accessor = descriptor(
          {
            get [name]() {
              check(this, params, name === "href" || name === "search");
              return apply(get, this, []);
            },
            set [name](v) {
              check(this, params, false);
              apply(set, this, [v]);
            },
          },
          name
        );
        if (!set) accessor.set = undefined;
        define(proto, name, accessor);
        continue;
      }
      const arity = !params
        ? 0
        : name === "append" || name === "set"
          ? 2
          : ["has", "get", "getAll", "delete", "forEach"].includes(name)
            ? 1
            : 0;
      const wrapper = {
        [name](...args) {
          check(this, params, true);
          if (name === "forEach" && typeof args[0] !== "function")
            fail(
              "ERR_INVALID_ARG_TYPE",
              'The "callback" argument must be of type function'
            );
          if (args.length < arity)
            fail(
              "ERR_MISSING_ARGS",
              arity === 2
                ? 'The "name" and "value" arguments must be specified'
                : 'The "name" argument must be specified'
            );
          return apply(value, this, args);
        },
      }[name];
      define(wrapper, "length", { value: arity });
      define(proto, name, { value: wrapper, enumerable: true, writable: true, configurable: true });
    }
  }
  const proto = URLSearchParams.prototype;
  define(proto, Symbol.iterator, { value: proto.entries });
  const iterator = getPrototypeOf(new URLSearchParams().entries());
  const { next } = iterator;
  define(iterator, "next", {
    enumerable: true,
    value: {
      next() {
        if (!isIterator(this))
          fail(
            "ERR_INVALID_THIS",
            'Value of "this" must be of type URLSearchParamsIterator'
          );
        return apply(next, this, []);
      },
    }.next,
  });
  define(iterator, Symbol.toStringTag, {
    value: "URLSearchParams Iterator",
    configurable: true,
  });
  define(iterator, inspect, {
    configurable: true,
    writable: true,
    value: {
      [inspect](depth, options) {
        const print = arguments[2];
        const parts = remaining(this).map((item) => print(item, options));
        const text = "URLSearchParams Iterator { " + parts.join(", ") + " }";
        return parts.length && text.length > options?.breakLength
          ? "URLSearchParams Iterator {\n  " + parts.join(",\n  ") + " }"
          : text;
      },
    }[inspect],
  });
});
