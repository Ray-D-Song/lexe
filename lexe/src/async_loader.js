// Runs only in the internal module worker. Keep next() calls, mutable
// context and intermediate results in the same realm as the user hooks.
(function createLoader(defaultResolve, defaultLoad) {
  const registry = [];
  let warned = false;
  let warnedPreload = false;
  function warnAssertions() {
    if (warned) return;
    warned = true;
    process.emitWarning("Use `importAttributes` instead of `importAssertions`", "ExperimentalWarning");
  }
  function attributes(obj) {
    if (
      obj != null &&
      Object.hasOwn(obj, "importAssertions") &&
      Object.getOwnPropertyDescriptor(obj, "importAssertions").enumerable
    ) {
      warnAssertions();
      return obj.importAttributes ?? obj.importAssertions;
    }
    return obj?.importAttributes;
  }
  function fail(code, message) {
    throw Object.assign(new TypeError(message), { code });
  }
  async function run(kind, input, data, chain = registry) {
    if (kind === "register") {
      const mod = await import(input);
      const initialize = mod.initialize;
      if (typeof initialize === "function") await initialize(data);
      else if (typeof mod.globalPreload === "function" && !warnedPreload) {
        warnedPreload = true;
        process.emitWarning("`globalPreload` has been removed; use `initialize` instead", "UnsupportedWarning");
      }
      registry.unshift({ url: input, resolve: mod.resolve, load: mod.load });
      return {
        resolve: registry.some((h) => typeof h.resolve === "function"),
        load: registry.some((h) => typeof h.load === "function"),
      };
    }
    const resolving = kind === "resolve";
    const hooks = chain.filter((h) => typeof h[kind] === "function");
    const initial = resolving
      ? { conditions: data.conditions, importAttributes: data.importAttributes, parentURL: data.parentURL }
      : { format: data.format, importAttributes: data.importAttributes };
    async function dispatch(index, specifier, context) {
      if (index === hooks.length) {
        if (resolving) return defaultResolve(specifier, context.parentURL, context.conditions);
        const result = defaultLoad(specifier, context.format);
        // A null CommonJS source delegates to the normal CJS loader. A hook
        // may replace it with code to opt into the ESM require translator.
        if (result.format === "commonjs") result.source = null;
        else if (typeof result.source === "string") result.source = Buffer.from(result.source);
        return result;
      }
      Object.defineProperty(context, "importAssertions", {
        configurable: true,
        get() {
          warnAssertions();
          return this.importAttributes;
        },
        set(value) {
          warnAssertions();
          this.importAttributes = value;
        },
      });
      const hook = hooks[index];
      const label = hook.url + " '" + kind + "' hook's " + (resolving ? "nextResolve()" : "nextLoad()");
      let called = false;
      async function invoke(value, changes) {
        const field = resolving ? " specifier" : " url";
        if (typeof value !== "string") fail("ERR_INVALID_ARG_TYPE", label + field + " must be a string");
        if (!resolving && !URL.canParse(value)) fail("ERR_INVALID_ARG_VALUE", label + field + " is not a valid URL");
        if (changes !== undefined && (changes === null || typeof changes !== "object" || Array.isArray(changes)))
          fail("ERR_INVALID_ARG_TYPE", label + " context must be an object");
        called = true;
        const nextContext = { ...context, ...changes };
        const attrs = attributes(changes);
        if (attrs !== undefined) nextContext.importAttributes = attrs;
        return dispatch(index + 1, value, nextContext);
      }
      const next = resolving
        ? async function nextResolve(value, changes) {
            return invoke(value, changes);
          }
        : async function nextLoad(value, changes) {
            return invoke(value, changes);
          };
      const fn = hook[kind];
      const result = await fn(specifier, context, next);
      if (!result || typeof result !== "object")
        fail("ERR_INVALID_RETURN_VALUE", label + " must return an object, got " + String(result));
      if (!called && result.shortCircuit !== true)
        fail(
          "ERR_LOADER_CHAIN_INCOMPLETE",
          hook.url + " '" + kind + "' did not call the next hook and did not explicitly signal a short circuit."
        );
      if (result.format != null && typeof result.format !== "string")
        fail("ERR_INVALID_RETURN_PROPERTY_VALUE", label + " must return a string for format");
      if (resolving) {
        if (typeof result.url !== "string" || !URL.canParse(result.url))
          fail("ERR_INVALID_RETURN_PROPERTY_VALUE", label + " must return a URL string");
      } else {
        if (
          result.source != null &&
          typeof result.source !== "string" &&
          !ArrayBuffer.isView(result.source) &&
          !(result.source instanceof ArrayBuffer) &&
          !(typeof SharedArrayBuffer === "function" && result.source instanceof SharedArrayBuffer)
        )
          fail("ERR_INVALID_RETURN_PROPERTY_VALUE",
            'Expected a string, an ArrayBuffer, or a TypedArray to be returned for the "source" from the ' +
            hook.url + " 'load' function but got type " + typeof result.source + ".");
        if (result.responseURL != null && (typeof result.responseURL !== "string" || !URL.canParse(result.responseURL)))
          fail("ERR_INVALID_RETURN_PROPERTY_VALUE", label + " must return a URL string for responseURL");
      }
      return result;
    }
    const result = await dispatch(0, input, initial);
    // The outer sync hook chain sees one completed asynchronous operation.
    if (resolving)
      return {
        url: result.url,
        format: result.format,
        importAttributes: attributes(result),
        shortCircuit: true,
      };
    let source = result.source;
    if (typeof SharedArrayBuffer === "function" && source instanceof SharedArrayBuffer)
      source = new Uint8Array(source);
    if (ArrayBuffer.isView(source)) source = new Uint8Array(source.buffer, source.byteOffset, source.byteLength);
    return { source, format: result.format, responseURL: result.responseURL, shortCircuit: true };
  }
  function dispatch(kind, input, data, complete) {
    run(kind, input, data).then(
      (value) => complete(true, value),
      (error) => complete(false, error, typeof error?.code === "string" ? error.code : undefined)
    );
  }
  dispatch.run = run;
  dispatch.resolveNested = (specifier, context) => {
    const owner = registry.findIndex((h) => h.url === context.parentURL);
    if (owner < 0 || owner + 1 >= registry.length) return;
    return run("resolve", specifier, context, registry.slice(owner + 1));
  };
  return dispatch;
});
