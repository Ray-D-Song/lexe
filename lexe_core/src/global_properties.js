// Run once at bootstrap, before preloads. Node's constructors, module
// helpers and process are non-enumerable. Leave properties installed by
// embedders alone, including accessors (do not read their values).
(() => {
  const hidden = new Set([
    "require",
    "exports",
    "process",
    "self",
    "Buffer",
    "WebAssembly",
    "Temporal",
    "invokeAsyncHook",
    "asyncFinalizationRegistry",
    "AbortController",
    "AbortSignal",
    "EventTarget",
    "Event",
    "CustomEvent",
    "ProgressEvent",
    "MessageEvent",
    "ErrorEvent",
    "CloseEvent",
    "BroadcastChannel",
    "Blob",
    "File",
    "FileList",
    "FileReader",
    "FileReaderSync",
    "Crypto",
    "SubtleCrypto",
    "CryptoKey",
    "Cache",
    "CacheStorage",
    "caches",
    "FormData",
    "Request",
    "Response",
    "Headers",
    "ByteLengthQueuingStrategy",
    "CountQueuingStrategy",
    "ReadableByteStreamController",
    "ReadableStream",
    "ReadableStreamBYOBReader",
    "ReadableStreamBYOBRequest",
    "ReadableStreamDefaultController",
    "ReadableStreamDefaultReader",
    "WritableStream",
    "WritableStreamDefaultController",
    "WritableStreamDefaultWriter",
    "TransformStream",
    "TransformStreamDefaultController",
    "TextEncoder",
    "TextDecoder",
    "TextEncoderStream",
    "TextDecoderStream",
    "CompressionStream",
    "DecompressionStream",
    "__require_hook",
    "__gc",
  ]);
  for (const key of Object.keys(globalThis)) {
    if (hidden.has(key) || key.startsWith("__lexe")) Object.defineProperty(globalThis, key, { enumerable: false });
  }
  // Reassignment updates each binding without replacing its accessor.
  for (const key of ["process", "Buffer"]) {
    const descriptor = Object.getOwnPropertyDescriptor(globalThis, key);
    if (!descriptor?.configurable || !("value" in descriptor)) continue;
    let value = descriptor.value;
    const holder = {
      get [key]() {
        return value;
      },
      set [key](next) {
        value = next;
      },
    };
    const { get, set } = Object.getOwnPropertyDescriptor(holder, key);
    Object.defineProperty(globalThis, key, { get, set, configurable: true, enumerable: false });
  }
  const clone = globalThis.structuredClone;
  globalThis.structuredClone = function structuredClone(value, options = undefined) {
    if (!arguments.length)
      throw Object.assign(new TypeError('The "value" argument must be specified'), { code: "ERR_MISSING_ARGS" });
    if (options != null && typeof options !== "object" && typeof options !== "function")
      throw Object.assign(
        new TypeError("Failed to execute 'structuredClone': Options cannot be converted to a dictionary"),
        { code: "ERR_INVALID_ARG_TYPE" }
      );
    return options == null ? clone(value) : clone(value, options);
  };
  for (const key of ["queueMicrotask", "atob", "btoa", "fetch"]) {
    const descriptor = Object.getOwnPropertyDescriptor(globalThis, key);
    if (descriptor?.configurable) Object.defineProperty(globalThis, key, { enumerable: true });
    if (typeof descriptor?.value === "function" && !descriptor.value.name)
      Object.defineProperty(descriptor.value, "name", { configurable: true, value: key });
  }
})();
