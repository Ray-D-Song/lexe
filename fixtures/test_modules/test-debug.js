const assert = require("assert");

const debug = require("elem-debug");

assert.ok(debug.cat() == "cat");
assert.ok(debug.length() == 0);
// The caller invokes this after module evaluation, from another directory.
module.exports = () => require.resolve("elem-debug");
