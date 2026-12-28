// One tracker per VM. Run rejection checks after ticks and microtasks and
// before the next timer. A settlement attempt never invokes user listeners
// synchronously inside the Promise resolver.
(function (enqueue, isUnsettledImport, inContext, traceRejections) {
  const arrayFrom = Array.from;
  const pending = new Map();
  const reported = new WeakMap();
  const proc = globalThis.process;
  const fatal = Symbol.for("lexe.fatalException");
  const domainError = Symbol.for("lexe.domain.error");
  const mode = proc?.execArgv?.findLast(arg => arg.startsWith("--unhandled-rejections="))?.split("=")[1] ?? "throw";
  let scheduled = false;
  let evaluating = 0;
  let warnedMultiple = false;
  let rejectionId = 0;
  let handledAfter = 0;

  function fail(error, origin) {
    if (proc?.[fatal]) return proc[fatal](error, origin);
    console.error(error);
    if (proc) proc.exitCode = 1;
  }
  function asError(reason) {
    if (Error.isError(reason)) return reason;
    let text;
    try { text = String(reason); } catch { text = "<unprintable>"; }
    const error = new Error("This error originated either by throwing inside of an async function without a catch block, or by rejecting a promise which was not handled with .catch(). The promise rejected with the reason \"" + text + "\".");
    Object.defineProperty(error, "name", {value:"UnhandledPromiseRejection", configurable:true, writable:true});
    error.code = "ERR_UNHANDLED_REJECTION";
    return error;
  }
  function emitUnhandledRejectionWarning(reason, id) {
    const warning = new Error("Unhandled promise rejection. This error originated either by throwing " +
      "inside of an async function without a catch block, or by rejecting a promise which was " +
      "not handled with .catch(). To terminate the node process on unhandled promise rejection, " +
      "use the CLI flag `--unhandled-rejections=strict` (see " +
      "https://nodejs.org/api/cli.html#cli_unhandled_rejections_mode). " +
      "(rejection id: " + id + ")");
    warning.name = "UnhandledPromiseRejectionWarning";
    let text;
    try {
      const stack = reason?.stack;
      if (typeof stack === "string") warning.stack = text = stack;
      else text = String(reason);
    } catch { text = "<unprintable>"; }
    proc?.emitWarning(text, warning.name);
    proc?.emitWarning(warning);
  }

  function handledRejection(promise, id) {
    // Capture while Promise.then/catch and the user's caller are still
    // present. Deliver asynchronously, after rejectionHandled listeners.
    const warning = new Error("Promise rejection was handled asynchronously (rejection id: " + id + ")");
    warning.name = "PromiseRejectionHandledWarning";
    if (typeof warning.stack === "string" && warning.stack.startsWith("Error: "))
      warning.stack = warning.name + warning.stack.slice(5);
    enqueue(() => {
      if (!proc?.emit("rejectionHandled", promise)) proc?.emitWarning(warning);
    });
  }

  function flush() {
    scheduled = false;
    processPromiseRejections(arrayFrom(pending));
  }
  function processPromiseRejections(batch) {
    for (let i = 0; i < batch.length; i++) {
      const promise = batch[i][0];
      const { reason, domain } = batch[i][1];
      if (!pending.delete(promise)) continue;
      inContext(promise, () => {
        const id = ++rejectionId;
        reported.set(promise, id);
        traceRejections(id, handledAfter);
        if (mode === "strict") fail(asError(reason), "unhandledRejection");
        let handled;
        try {
          handled = domain ? domain.emit("error", reason) : proc?.emit("unhandledRejection", reason, promise);
        } catch (error) {
          fail(error, "uncaughtException");
          return;
        }
        if (!handled && mode === "throw") {
          fail(asError(reason), "unhandledRejection");
        } else if (mode === "warn" || (!handled && (mode === "warn-with-error-code" || mode === "strict"))) {
          if (mode === "warn-with-error-code" && proc) proc.exitCode = 1;
          emitUnhandledRejectionWarning(reason, id);
        }
      });
    }
  }
  return {
    multiple(promise, value, reject) {
      if (!proc?.listenerCount("multipleResolves")) return;
      proc.nextTick(() => {
        if (proc.emit("multipleResolves", reject ? "reject" : "resolve", promise, value) && !warnedMultiple) {
          warnedMultiple = true;
          proc.emitWarning("The multipleResolves event has been deprecated.", "DeprecationWarning", "DEP0160");
        }
      });
    },
    track(promise, reason, handled) {
      if (handled) {
        pending.delete(promise);
        const id = reported.get(promise);
        if (reported.delete(promise)) {
          traceRejections(rejectionId, ++handledAfter);
          handledRejection(promise, id);
        }
        return;
      }
      // The rejecting callback has returned by the time the checkpoint runs.
      pending.set(promise, { reason, domain: proc?.[domainError] && proc.domain });
      if (!scheduled) {
        scheduled = true;
        enqueue(flush);
      }
    },
    entry(promise) {
      evaluating++;
      promise.then(
        () => { evaluating--; },
        error => {
          if (isUnsettledImport(error)) return;
          evaluating--;
          // The host uses an async wrapper even for synchronous CommonJS
          // entries. Their uncaught exceptions retain the synchronous origin.
          const moduleEntry = proc?.argv?.[1]?.endsWith(".mjs") || proc?.execArgv?.includes("--input-type=module");
          fail(error, moduleEntry ? "unhandledRejection" : "uncaughtException");
        }
      );
    },
    entryPending() { return evaluating > 0; },
  };
})
