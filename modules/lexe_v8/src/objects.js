(query => {
  let warned = false;
  return function queryObjects(ctor, options = {}) {
    if (!warned) {
      warned = true;
      process.emitWarning("v8.queryObjects() is an experimental feature and might change at any time", "ExperimentalWarning");
    }
    if (typeof ctor !== "function" || !options || typeof options !== "object")
      throw Object.assign(new TypeError("Expected a constructor function and an options object"), { code: "ERR_INVALID_ARG_TYPE" });
    const { format = "count" } = options;
    if (format !== "count" && format !== "summary")
      throw Object.assign(new TypeError('The property "options.format" must be "count" or "summary"'), {
        code: "ERR_INVALID_ARG_VALUE",
      });
    const proto = ctor.prototype;
    if (!proto || (typeof proto !== "object" && typeof proto !== "function"))
      throw Object.assign(new TypeError("Constructor must have a prototype"), { code: "ERR_INVALID_ARG_TYPE" });
    return query(proto, format === "summary");
  };
})
