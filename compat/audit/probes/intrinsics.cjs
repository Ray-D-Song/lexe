"use strict";
// Some Test262 cases change the iterator, which also affects host JS wrappers.
// Check the wrappers independently and write the result through a separate API.
const { writeSync } = require("node:fs");
const { api, remove } = JSON.parse(process.argv[2]);
const iterator = Object.getOwnPropertyDescriptor(Array.prototype, Symbol.iterator);
const log = console.log.bind(console);
const delivered = [];
let error = null;
if (api === "process") process.on("unhandledRejection", (e) => delivered.push(e.message));
setImmediate(() => {
  if (remove) Object.defineProperty(Array.prototype, Symbol.iterator, iterator);
  writeSync(1, "@@audit " + JSON.stringify({ error, delivered }) + "\n");
});
if (remove) delete Array.prototype[Symbol.iterator];
try {
  if (api === "console") log("test");
  else Promise.reject(new Error("probe"));
} catch (e) {
  error = e.name;
}
