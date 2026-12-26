// SPDX-License-Identifier: Apache-2.0
// Capture primordials before application code can replace array helpers or
// install inherited setters. Internal records never inherit from the caller.
const {
  create,
  defineProperty: define,
  getOwnPropertyDescriptor: descriptor,
  keys,
  hasOwn,
  getPrototypeOf,
} = Object;
const apply = Reflect.apply;
const uncurry = (fn) => Function.prototype.call.bind(fn);
const join = uncurry(Array.prototype.join);
const slice = uncurry(Array.prototype.slice);
const sort = uncurry(Array.prototype.sort);
const indexOf = uncurry(Array.prototype.indexOf);
const string = (value) => {
  if (typeof value === "symbol")
    throw new TypeError("Cannot convert a Symbol value to a string");
  return String(value);
};
const object = (value) =>
  value !== null && (typeof value === "object" || typeof value === "function");
function options(value, coerce = false) {
  if (value === undefined) return create(null);
  if (value === null || (!coerce && !object(value)))
    throw new TypeError("Options must be an object");
  return Object(value);
}
function option(opts, key, allowed, fallback) {
  const value = opts[key];
  if (value === undefined) return fallback;
  const result = string(value);
  if (allowed && !allowed.includes(result))
    throw new RangeError("Invalid " + key + ": " + result);
  return result;
}
function booleanOption(opts, key, fallback) {
  const value = opts[key];
  return value === undefined ? fallback : !!value;
}
function integer(value, min, max, fallback) {
  if (value === undefined) return fallback;
  const n = +value;
  if (!(n >= min && n <= max))
    throw new RangeError("Number option out of range");
  return Math.floor(n);
}
function unicodeOption(opts, key) {
  const result = option(opts, key);
  if (
    result !== undefined &&
    !/^[a-zA-Z0-9]{3,8}(-[a-zA-Z0-9]{3,8})*$/.test(result)
  )
    throw new RangeError("Invalid " + key);
  return result;
}
function add(array, value) {
  define(array, array.length, {
    value,
    writable: true,
    configurable: true,
    enumerable: true,
  });
}
function method(target, name, value, length) {
  if (length !== undefined) define(value, "length", { value: length });
  define(value, "name", { value: name });
  define(target, name, { value, configurable: true, writable: true });
}
function getter(target, name, fn) {
  const get = {
    get() {
      return fn(this);
    },
  }.get;
  define(get, "name", { value: "get " + name });
  define(target, name, { get, configurable: true });
}
function tag(target, value) {
  define(target, Symbol.toStringTag, { value, configurable: true });
}
const tables = create(null);
function table(name) {
  return (tables[name] ??= loadTable(name));
}
const intl = {};
tag(intl, "Intl");
const slots = new WeakMap();
const legacy = Symbol("IntlLegacyConstructedSymbol");
const ordinaryInstance = uncurry(Function.prototype[Symbol.hasInstance]);
function state(receiver, name, chain = false) {
  let data = slots.get(receiver);
  if (
    chain &&
    data?.name !== name &&
    ordinaryInstance(serviceConstructors[name], receiver)
  )
    data = slots.get(receiver[legacy]);
  if (data?.name !== name)
    throw new TypeError("Incompatible receiver for Intl." + name);
  return data;
}
function register(name, ctor, length) {
  method(intl, name, ctor, length);
  define(ctor, "prototype", { writable: false });
  tag(ctor.prototype, "Intl." + name);
}
