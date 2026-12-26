// SPDX-License-Identifier: Apache-2.0
(function () {
  "use strict";

  const define = Object.defineProperty;
  const DateCtor = Date, round = Math.round, number = Number;
  const fields = [
    "dev", "mode", "nlink", "uid", "gid", "rdev", "blksize", "ino", "size", "blocks",
    "atimeMs", "mtimeMs", "ctimeMs", "birthtimeMs",
  ];
  function Stats(...args) {
    for (let i = 0; i < fields.length; i++) this[fields[i]] = args[i];
  }
  function BigIntStats(...args) {
    for (let i = 0; i < 10; i++) this[fields[i]] = args[i];
    for (let i = 10; i < fields.length; i++) this[fields[i]] = args[i] / 1000000n;
    for (let i = 10; i < fields.length; i++) this[fields[i].slice(0, -2) + "Ns"] = args[i];
  }

  // Use the public mode so copying or modifying a Stats object also updates
  // the type predicates. Retain the two older Lexe aliases.
  const base = {};
  for (const [method, type] of [
    ["isFile", 0o100000], ["isDirectory", 0o040000], ["isSymbolicLink", 0o120000],
    ["isCharacterDevice", 0o020000], ["isBlockDevice", 0o060000],
    ["isFIFO", 0o010000], ["isSocket", 0o140000],
  ]) {
    base[method] = function () { return (number(this.mode) & 0o170000) === type; };
  }
  base.isDir = base.isDirectory;
  base.isSymlink = base.isSymbolicLink;
  for (const prototype of [Stats.prototype, BigIntStats.prototype]) {
    Object.setPrototypeOf(prototype, base);
    // First read or assignment creates a writable, non-enumerable own value.
    for (const name of ["atime", "mtime", "ctime", "birthtime"]) {
      const ms = name + "Ms";
      define(prototype, name, {
        __proto__: null, enumerable: true, configurable: true,
        get() { return this[name] = new DateCtor(round(number(this[ms]))); },
        set(value) { define(this, name, { __proto__: null, value, writable: true }); },
      });
    }
  }

  // Only the exported constructor warns. Normal stat calls allocate an object
  // with the same prototype and fill its fields directly from metadata.
  let warned = false;
  function deprecated(...args) {
    if (!warned) {
      warned = true;
      process.emitWarning("fs.Stats constructor is deprecated.", "DeprecationWarning", "DEP0180");
    }
    if (new.target) return Reflect.construct(Stats, args, new.target);
    return Reflect.apply(Stats, this, args);
  }
  deprecated.prototype = Stats.prototype;
  for (const ctor of [Stats, BigIntStats, deprecated]) {
    define(ctor, "length", { value: fields.length, configurable: true });
  }
  return { Stats: deprecated, BigIntStats };
})()
