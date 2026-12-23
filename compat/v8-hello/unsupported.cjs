"use strict";

// Run in a default (N-API only) Lexe process. A failed dlopen must leave
// the VM usable and must not cache a partially initialized native module.
const assert = require("node:assert/strict");
const path = require("node:path");
const files = process.argv.slice(2);
assert.ok(files.length > 0, "expected at least one V8 addon path");
for (const file of files) {
  const filename = path.resolve(file);
  const check = (load) => {
    let error;
    try {
      load();
    } catch (e) {
      error = e;
    }
    assert.equal(error?.code, "ERR_DLOPEN_FAILED");
    assert.match(error.message, /v8-compat/);
  };
  check(() => process.dlopen({ exports: {} }, filename));
  check(() => require(filename));
  check(() => require(filename));
}
console.log("Unsupported V8 addons rejected without terminating the process");
