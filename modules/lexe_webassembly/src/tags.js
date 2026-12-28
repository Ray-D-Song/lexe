// SPDX-License-Identifier: Apache-2.0
((wasm, isExportedFunction) => {
  "use strict";
  const tags = new WeakMap();
  const exceptions = new WeakMap();
  const getSignature = tags.get.bind(tags);
  const setSignature = tags.set.bind(tags);
  const getException = exceptions.get.bind(exceptions);
  const setException = exceptions.set.bind(exceptions);
  const { isInteger, isFinite } = Number;
  const { trunc, fround } = Math;
  const { asIntN } = BigInt;
  const allowed = new Set([
    "i32", "i64", "f32", "f64", "v128", "externref", "anyfunc", "anyref",
    "eqref", "i31ref", "structref", "arrayref",
  ]);
  const isType = allowed.has.bind(allowed);
  const object = value => value !== null && (typeof value === "object" || typeof value === "function");

  class Tag {
    constructor(descriptor) {
      const parameters = object(descriptor) && descriptor.parameters;
      if (!object(parameters))
        throw new TypeError("WebAssembly.Tag(): Argument 0 must be a tag type with 'parameters'");
      const length = +parameters.length;
      if (!isInteger(length) || length < 0 || length > 1000)
        throw new TypeError("WebAssembly.Tag(): Invalid parameter count");
      // These stores are private slots. Numeric setters on Array.prototype
      // must not see either the signature or the exception payload.
      const signature = { __proto__: null, length };
      for (let i = 0; i < length; i++) {
        const type = `${parameters[i]}`;
        if (!isType(type))
          throw new TypeError(`WebAssembly.Tag(): Argument 0 parameter type at index #${i} must be a value type`);
        signature[i] = type;
      }
      setSignature(this, signature);
    }
  }

  const JSTag = new Tag({ parameters: ["externref"] });

  function convert(type, value) {
    switch (type) {
      case "i32": return +value | 0;
      case "i64": return value === undefined ? 0n : asIntN(64, value);
      case "f32": return fround(value);
      case "f64": return +value;
      case "anyref":
      case "externref": return value;
      case "v128": throw new TypeError("WebAssembly.Exception(): Invalid type v128");
      case "anyfunc":
        if (isExportedFunction(value)) return value;
        break;
      case "i31ref":
      case "eqref":
        if (isInteger(value) && value >= -0x40000000 && value < 0x40000000) return value;
        break;
    }
    if (value === null) return null;
    throw new TypeError(`WebAssembly.Exception(): Invalid value for ${type}`);
  }

  class Exception {
    constructor(tag, values = undefined, options = undefined) {
      const types = getSignature(tag);
      if (!types || tag === JSTag) throw new TypeError("WebAssembly.Exception(): Invalid tag");
      if (!object(values) || +values.length !== types.length)
        throw new TypeError("WebAssembly.Exception(): Number of exception values does not match signature length");
      const args = { __proto__: null, length: types.length };
      for (let i = 0; i < types.length; i++) args[i] = convert(types[i], values[i]);
      if (options != null && !object(options))
        throw new TypeError("WebAssembly.Exception(): Argument 2 is not an object");
      setException(this, { tag, args });
      if (options?.traceStack) Error.captureStackTrace(this, Exception);
    }

    getArg(tag, index) {
      const value = getException(this);
      if (!value || value.tag !== tag)
        throw new TypeError("WebAssembly.Exception.getArg(): First argument does not match the exception tag");
      index = +index;
      if (!isFinite(index) || index < 0 || index >= 0x100000000)
        throw new TypeError("WebAssembly.Exception.getArg(): Invalid index");
      index = trunc(index);
      if (index >= value.args.length) throw new RangeError("WebAssembly.Exception.getArg(): Index out of range");
      return value.args[index];
    }

    is(tag) {
      const value = getException(this);
      if (!value || !getSignature(tag)) throw new TypeError("WebAssembly.Exception.is(): Invalid tag");
      return value.tag === tag;
    }
  }

  for (const ctor of [Tag, Exception]) {
    Object.defineProperty(ctor.prototype, Symbol.toStringTag, { value: "WebAssembly." + ctor.name, configurable: true });
    Object.defineProperty(wasm, ctor.name, { value: ctor, writable: true, configurable: true });
  }
  for (const name of ["is", "getArg"]) Object.defineProperty(Exception.prototype, name, { enumerable: true });
  Object.defineProperty(wasm, "JSTag", { value: JSTag, configurable: true });

  // The linker needs the original tag constructor and private signature,
  // even if the application has replaced the public WebAssembly namespace.
  return function resolveTag(parameters, imported) {
    if (arguments.length === 1) return new Tag({ parameters });
    const signature = getSignature(imported);
    if (!signature || signature.length !== parameters.length) return false;
    for (let i = 0; i < signature.length; i++) if (signature[i] !== parameters[i]) return false;
    return true;
  };
});
