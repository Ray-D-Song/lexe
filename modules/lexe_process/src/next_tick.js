(function install(proc, enqueue, init, fatalExit) {
  const capture = Symbol.for("lexe.invokeUncaughtCapture");
  function fatal(error, origin) {
    try {
      // QuickJS supplies only the frames. Preserve user-defined stacks,
      // and give uncaught-exception listeners the standard Error header.
      try {
        if (Error.isError(error) && typeof error.stack === "string" && error.stack.startsWith("    at ")) {
          error.stack = String(error) + "\n" + error.stack.trimEnd();
        }
      } catch {}
      proc.emit("uncaughtExceptionMonitor", error, origin);
      if (proc[capture]?.(error) || proc.emit("uncaughtException", error, origin)) return;
    } catch (handlerError) {
      error = handlerError;
    }
    let message;
    try {
      message = String(error);
      if (error?.stack && !error.stack.startsWith(message)) message += "\n" + error.stack;
      else if (error?.stack) message = error.stack;
      const location = error?.stack?.match(/^\s*at .*?\((.+:\d+):\d+\)/m);
      if (location) message = location[1] + "\n" + message;
    } catch {
      message = "Uncaught exception";
    }
    fatalExit(message, error);
  }
  Object.defineProperty(proc, Symbol.for("lexe.fatalException"), { value: fatal });
  proc.nextTick = function nextTick(callback, ...args) {
    if (typeof callback !== "function") {
      const error = new TypeError('The "callback" argument must be of type function');
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (proc._exiting) return;
    const uid = init();
    enqueue(() => {
      if (proc._exiting) return;
      const hook = uid && globalThis.invokeAsyncHook;
      if (hook) hook("before", "", uid);
      try {
        callback(...args);
      } catch (error) {
        fatal(error, "uncaughtException");
      } finally {
        if (hook) {
          hook("after", "", uid);
          hook("destroy", "TickObject", uid);
        }
      }
    });
  };
})
