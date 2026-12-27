const b = {};
module.exports = b;
require("./a.js");
b.done = true;
