const a = {};
module.exports = a;
require("./b.js");
a.done = true;
