// A fresh chain snapshots registration order. A hook may deregister itself,
// call next more than once or retain next for a later request.
(function runHooks(kind, hooks, request, context, fallback) {
  const resolve = kind === "resolve";
  const fail = (field, expected) => {
    const error = new TypeError(
      "Expected " + expected + ' to be returned for the "' + field + '" from the "' + kind + '" hook.'
    );
    error.code = "ERR_INVALID_RETURN_PROPERTY_VALUE";
    throw error;
  };
  function dispatch(i, name, ctx) {
    if (i === hooks.length) return fallback(name, ctx);
    let called = false;
    function next(specifier, changes) {
      called = true;
      // Changes only apply to the rest of this invocation. In particular
      // next(url) must preserve the additions of every previous hook.
      return dispatch(
        i + 1,
        specifier,
        changes == null || changes === ctx ? ctx : { __proto__: null, ...ctx, ...changes }
      );
    }
    const hook = hooks[i];
    const result = hook(name, ctx, next);
    if (!result || typeof result !== "object") {
      const error = new TypeError('Expected an object from the "' + kind + '" hook.');
      error.code = "ERR_INVALID_RETURN_VALUE";
      throw error;
    }
    if (!called && result.shortCircuit !== true) fail("shortCircuit", "true");
    if (resolve) {
      if (typeof result.url !== "string") fail("url", "a string");
    } else if (
      result.format !== "builtin" &&
      !(result.format === "commonjs" && result.source == null && name.startsWith("file:"))
    ) {
      const source = result.source;
      if (typeof source !== "string" && !ArrayBuffer.isView(source) && !(source instanceof ArrayBuffer) &&
          !(typeof SharedArrayBuffer === "function" && source instanceof SharedArrayBuffer))
        fail("source", "a string, ArrayBuffer or ArrayBufferView");
    }
    return result;
  }
  return dispatch(0, request, context);
});
