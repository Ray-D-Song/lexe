((start, stop, url, wait, publish, host) => {
  function failure(code, message) {
    return Object.assign(new Error(message), { code });
  }

  function waitForDebugger() {
    if (!wait()) throw failure("ERR_INSPECTOR_NOT_ACTIVE", "Inspector is not active");
  }

  let warnedDomain = false;
  function open(port = process.debugPort, host = "127.0.0.1", shouldWait = false) {
    if (url()) throw failure("ERR_INSPECTOR_ALREADY_ACTIVATED", "Inspector is already activated");
    if (!Number.isInteger(port) || port < 0 || port > 65535) {
      throw Object.assign(new RangeError('The value of "port" is out of range. It must be >= 0 && <= 65535. Received ' + String(port)), {
        code: "ERR_OUT_OF_RANGE",
      });
    }
    if (host !== "127.0.0.1" && host !== "localhost") {
      throw Object.assign(new TypeError("Lexe's inspector accepts only IPv4 loopback addresses"), {
        code: "ERR_INVALID_ARG_VALUE",
      });
    }
    start(port);
    if (!warnedDomain && process.domain) {
      warnedDomain = true;
      process.emitWarning("Using a domain property in MakeCallback is deprecated. Use the async_context variant of MakeCallback or the AsyncResource class instead. (Triggered by calling emit on process.)", "DeprecationWarning", "DEP0097");
    }
    if (shouldWait) waitForDebugger();
    return { __proto__: null, [Symbol.dispose]: close };
  }

  function close() { stop(); }

  // An abandoned Session must not keep its listeners alive. Iterate a
  // snapshot so a listener can disconnect or enable another domain.
  const subscribers = { Runtime: new Set(), Network: new Set(), Debugger: new Set() };
  function mainContext() {
    const worker = require("node:worker_threads");
    const name = worker.isMainThread ? process.argv0 + "[" + process.pid + "]" : "Worker[" + worker.threadId + "]";
    return { id: 1, name, origin: "", auxData: { isDefault: true } };
  }
  function notify(session, method, params) {
    const event = { method, params };
    session.emit(method, event);
    session.emit("inspectorNotification", event);
  }
  function broadcast(domain, method, params) {
    const name = domain + "." + method;
    if (domain !== "Debugger" && url()) publish(domain === "Runtime", JSON.stringify({ method: name, params }));
    const set = subscribers[domain];
    for (const ref of [...set]) {
      const session = ref.deref();
      if (session && set.has(ref)) notify(session, name, params);
      else set.delete(ref);
    }
  }
  // Only in-process subscribers see debugger statements. There is no
  // remote evaluation or execution control. Resume after synchronous
  // observers have returned, including on reentrant debugger statements.
  host.vmEvent = (method, params) => broadcast("Runtime", method, params);
  let paused = false;
  host.debuggerStatement = (url, line, column, name, id = 1) => {
    if (paused || !subscribers.Debugger.size) return;
    paused = true;
    const location = { scriptId: String(id), lineNumber: Math.max(line - 1, 0), columnNumber: Math.max(column - 1, 0) };
    try {
      broadcast("Debugger", "paused", {
        reason: "other",
        callFrames: [{ callFrameId: String(id), functionName: name, url, location,
          scopeChain: [], this: { type: "undefined" } }],
      });
    } finally {
      paused = false;
      broadcast("Debugger", "resumed", {});
    }
  };
  const Network = {};
  for (const name of [
    "requestWillBeSent", "responseReceived", "loadingFinished",
    "loadingFailed", "dataSent", "dataReceived",
  ]) {
    Network[name] = (params = {}) => {
      if (params === null || typeof params !== "object" || Array.isArray(params)) {
        throw Object.assign(new TypeError('The "params" argument must be of type object'), {
          code: "ERR_INVALID_ARG_TYPE",
        });
      }
      broadcast("Network", name, params);
    };
  }

  function remoteValue(value) {
    const type = typeof value;
    if (value === null) return { type: "object", subtype: "null", value };
    if (type === "bigint") return { type, unserializableValue: String(value) + "n" };
    if (type === "number" && (!Number.isFinite(value) || Object.is(value, -0))) {
      return { type, unserializableValue: Object.is(value, -0) ? "-0" : String(value) };
    }
    if (type === "symbol") return { type, description: String(value) };
    // Do not walk arbitrary application objects or expose object handles.
    if (type === "object" || type === "function") return { type };
    return { type, value };
  }
  function makeConsole(context) {
    const api = {};
    const counts = new Map(), timers = new Map();
    function log(type, args) {
      broadcast("Runtime", "consoleAPICalled", {
        type, args: args.map(remoteValue), executionContextId: 1, timestamp: Date.now(), context,
      });
    }
    for (const name of ["log", "debug", "error", "info", "warn", "dir", "dirxml", "table",
      "trace", "group", "groupCollapsed", "groupEnd", "clear"]) {
      const type = ({ warn: "warning", group: "startGroup", groupCollapsed: "startGroupCollapsed",
        groupEnd: "endGroup" })[name] ?? name;
      api[name] = (...args) => log(type, args);
    }
    api.assert = (condition, ...args) => { if (!condition) log("assert", args); };
    api.count = (name = "default") => {
      const key = String(name);
      const count = (counts.get(key) ?? 0) + 1;
      counts.set(key, count);
      log("count", [key + ": " + count]);
    };
    api.countReset = (name = "default") => { counts.delete(String(name)); };
    api.time = (name = "default") => { timers.set(String(name), Date.now()); };
    api.timeLog = (name = "default", ...args) => {
      const key = String(name);
      if (timers.has(key)) log("log", [key + ": " + (Date.now() - timers.get(key)) + "ms", ...args]);
    };
    api.timeEnd = (name = "default") => { api.timeLog(name); timers.delete(String(name)); };
    api.context = (name) => makeConsole(String(name));
    return api;
  }

  let Base = class {};
  try {
    const events = require("node:events");
    if (events && typeof events.EventEmitter === "function") {
      Base = events.EventEmitter;
    }
  } catch {}
  class Session extends Base {
    #connected = false;
    #ref;
    #sampling = false;

    connect() {
      if (this.#connected) throw failure("ERR_INSPECTOR_ALREADY_CONNECTED", "The inspector session is already connected");
      this.#connected = true;
      this.#ref = new WeakRef(this);
    }

    connectToMainThread() {
      const error = new Error("Cross-thread Inspector sessions are not available");
      error.code = "ERR_INSPECTOR_NOT_AVAILABLE";
      throw error;
    }

    disconnect() {
      if (this.#sampling) {
        try { require("lexe:diagnostics").stopHeapSampling(); } catch {}
        this.#sampling = false;
      }
      for (const set of Object.values(subscribers)) set.delete(this.#ref);
      this.#ref = undefined;
      this.#connected = false;
    }

    post(method, params, callback) {
      if (typeof params === "function") { callback = params; params = undefined; }
      if (typeof method !== "string" || (params != null && (typeof params !== "object" || Array.isArray(params))) ||
          (callback !== undefined && typeof callback !== "function")) {
        throw Object.assign(new TypeError("Invalid inspector command arguments"), { code: "ERR_INVALID_ARG_TYPE" });
      }
      const run = async () => {
        if (!this.#connected) {
          const error = new Error("Session is not connected");
          error.code = "ERR_INSPECTOR_NOT_CONNECTED";
          throw error;
        }
        const [domain, op, extra] = method.split(".");
        if (extra === undefined && Object.hasOwn(subscribers, domain)) {
          const set = subscribers[domain];
          if (op === "enable") {
            const first = !set.has(this.#ref);
            set.add(this.#ref);
            if (domain === "Runtime" && first) {
              notify(this, "Runtime.executionContextCreated", { context: mainContext() });
              for (const context of host.vmContexts?.values() ?? [])
                notify(this, "Runtime.executionContextCreated", { context });
            }
            return {};
          }
          if (op === "disable") { set.delete(this.#ref); return {}; }
        }
        if (method === "Debugger.resume" && paused) return {};
        if (method === "Runtime.getHeapUsage") {
          const stats = require("node:v8").getHeapStatistics();
          return { usedSize: stats.used_heap_size, totalSize: stats.total_heap_size,
            embedderHeapUsedSize: 0, backingStorageSize: stats.external_memory };
        }
        const supported = ["HeapProfiler.enable", "HeapProfiler.disable", "HeapProfiler.collectGarbage", "HeapProfiler.startSampling", "HeapProfiler.getSamplingProfile", "HeapProfiler.stopSampling", "HeapProfiler.takeHeapSnapshot"];
        if (!supported.includes(method)) {
          const error = new Error(`Inspector protocol is not available in Lexe (method: ${method})`);
          error.code = "ERR_INSPECTOR_NOT_AVAILABLE";
          throw error;
        }
        const diagnostics = require("lexe:diagnostics");
        switch (method) {
          case "HeapProfiler.enable": return {};
          case "HeapProfiler.disable":
            if (this.#sampling) { diagnostics.stopHeapSampling(); this.#sampling = false; }
            return {};
          case "HeapProfiler.collectGarbage": diagnostics.collectGarbage(); return {};
          case "HeapProfiler.startSampling": diagnostics.startHeapSampling(params); this.#sampling = true; return {};
          case "HeapProfiler.getSamplingProfile":
            if (!this.#sampling) throw new Error("This session has no active heap sampling");
            return { profile: diagnostics.getHeapSamplingProfile() };
          case "HeapProfiler.stopSampling": {
            if (!this.#sampling) throw new Error("This session has no active heap sampling");
            const profile = diagnostics.stopHeapSampling(); this.#sampling = false;
            return { profile };
          }
          case "HeapProfiler.takeHeapSnapshot": {
            const stream = diagnostics.getHeapSnapshot();
            stream.setEncoding("utf8");
            await new Promise((resolve, reject) => {
              stream.on("data", chunk => {
                const message = { method: "HeapProfiler.addHeapSnapshotChunk", params: { chunk: chunk.toString("utf8") } };
                this.emit("HeapProfiler.addHeapSnapshotChunk", message);
                this.emit("inspectorNotification", message);
              });
              stream.once("end", resolve);
              stream.once("error", reject);
            });
            return {};
          }
          default: {
            const error = new Error(`Inspector protocol is not available in Lexe (method: ${method})`);
            error.code = "ERR_INSPECTOR_NOT_AVAILABLE";
            throw error;
          }
        }
      };
      const result = run();
      if (typeof callback === "function") {
        result.then(value => callback(null, value), error => callback(error));
        return;
      }
      return result;
    }
  }
  return { open, close, url, waitForDebugger, console: makeConsole(), Session, Network };
})
