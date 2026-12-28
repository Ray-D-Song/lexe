// SPDX-License-Identifier: Apache-2.0
((validators, resultNames, isPromise) => {
  "use strict";
  const custom = Symbol.for("nodejs.util.promisify.custom");
  const apply = Reflect.apply;

  function mark(fn) {
    Object.defineProperty(fn, custom, {
      __proto__: null, value: fn, configurable: true, writable: false, enumerable: false,
    });
    return fn;
  }

  function promisify(original) {
    validators.validateFunction(original, "original");
    const provided = original[custom];
    if (provided) {
      validators.validateFunction(provided, "util.promisify.custom");
      return mark(provided);
    }

    const names = original[resultNames];
    function wrapped(...args) {
      return new Promise((resolve, reject) => {
        args.push((error, ...values) => {
          if (error) return reject(error);
          if (!names || values.length < 2) return resolve(values[0]);
          const result = {};
          for (let i = 0; i < names.length; i++) result[names[i]] = values[i];
          resolve(result);
        });
        const result = apply(original, this, args);
        if (isPromise(result)) {
          process.emitWarning("Calling promisify on a function that returns a Promise is likely a mistake.",
            "DeprecationWarning", "DEP0174");
        }
      });
    }

    Object.setPrototypeOf(wrapped, Object.getPrototypeOf(original));
    const descriptors = Object.getOwnPropertyDescriptors(original);
    for (const key of Reflect.ownKeys(descriptors)) Object.setPrototypeOf(descriptors[key], null);
    delete descriptors[custom];
    Object.defineProperties(wrapped, descriptors);
    return mark(wrapped);
  }
  promisify.custom = custom;
  return promisify;
})
