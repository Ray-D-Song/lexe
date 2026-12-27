// Each CommonJS module closes over its parent, including delayed requires.
(resolve, lookup, cache, extensions) =>
  function makeRequire(module, filename, imported) {
    function require(request) {
      const trace = globalThis.__diagnosticsChannelState?.requireTrace;
      if (!trace) return module.require(request);
      return trace.traceSync(module.require, { parentFilename: filename, id: request }, module, request);
    }
    require.resolve = function resolveRequest(request, options) {
      return resolve(module, request, options ?? {});
    };
    if (!imported) {
      require.resolve.paths = (request) => lookup(module, request);
      require.cache = cache;
      require.extensions = extensions;
    }
    Object.defineProperty(require, "main", {
      value: globalThis.process?.mainModule,
      writable: true,
      enumerable: true,
      configurable: true,
    });
    return require;
  };
