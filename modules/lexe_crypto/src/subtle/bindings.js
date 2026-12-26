// SPDX-License-Identifier: Apache-2.0
(function (crypto, subtle) {
  "use strict";
  const { apply } = Reflect;
  function check(actual, expected, name) {
    if (actual !== expected) {
      const err = new TypeError('Value of "this" must be of type ' + name);
      err.code = "ERR_INVALID_THIS";
      throw err;
    }
  }
  const install = (target, name, value, length) => {
    Object.defineProperty(value, "length", { value: length });
    Object.defineProperty(target, name, {
      value,
      writable: true,
      enumerable: true,
      configurable: true,
    });
  };
  const cryptoProto = Object.getPrototypeOf(crypto);
  const subtleProto = Object.getPrototypeOf(subtle);
  Object.defineProperty(cryptoProto, "subtle", {
    enumerable: true,
    configurable: true,
    get() {
      check(this, crypto, "Crypto");
      return subtle;
    },
  });
  for (const name of ["getRandomValues", "randomUUID"]) {
    const native = crypto[name];
    delete crypto[name];
    install(
      cryptoProto,
      name,
      {
        [name](...args) {
          check(this, crypto, "Crypto");
          return apply(native, this, args);
        },
      }[name],
      name === "getRandomValues" ? 1 : 0
    );
  }
  // Web IDL conversion happens synchronously so native code can snapshot
  // BufferSources, but conversion failures must reject the returned promise.
  for (const [name, arity] of Object.entries({
    encrypt: 3,
    decrypt: 3,
    sign: 3,
    verify: 4,
    digest: 2,
    generateKey: 3,
    deriveKey: 5,
    deriveBits: 2,
    importKey: 5,
    exportKey: 2,
    wrapKey: 4,
    unwrapKey: 7,
  })) {
    const native = subtle[name];
    delete subtle[name];
    install(
      subtleProto,
      name,
      {
        async [name](...args) {
          check(this, subtle, "SubtleCrypto");
          if (args.length < arity) {
            const err = new TypeError(
              arity +
                " arguments required, but only " +
                args.length +
                " present."
            );
            err.code = "ERR_MISSING_ARGS";
            throw err;
          }
          return apply(native, this, args);
        },
      }[name],
      arity
    );
  }
});
