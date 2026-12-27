(function install(proc, enqueue, init, fatalExit, savedErrorStack) {
  const apply = Reflect.apply;
  const globals = globalThis;
  const capture = Symbol.for("lexe.invokeUncaughtCapture");
  const domainError = Symbol.for("lexe.domain.error");
  const abortUncaught = proc.execArgv?.includes("--abort-on-uncaught-exception");
  let handlingException = false;
  proc._fatalException = function fatalException(error, fromPromise) {
    const origin = fromPromise ? "unhandledRejection" : "uncaughtException";
    // With the abort flag, only an active capture callback (including
    // a domain handler) takes priority over the fatal exit path.
    if (abortUncaught && !proc.hasUncaughtExceptionCaptureCallback()) return false;
    proc.emit("uncaughtExceptionMonitor", error, origin);
    return proc[domainError]?.(error) || proc[capture]?.(error) || proc.emit("uncaughtException", error, origin);
  };

  const descriptor = Object.getOwnPropertyDescriptor;
  function stackString(error) {
    if (!Error.isError(error)) return;
    const d = descriptor(error, "stack");
    const stack = d && ("value" in d ? d.value : savedErrorStack(error));
    if (typeof stack === "string") return stack;
  }

  function fatal(error, origin) {
    let status = 1;
    // QuickJS supplies only frames. Add a header when the stack is native.
    try {
      const d = Error.isError(error) && descriptor(error, "stack");
      if (d?.writable && typeof d.value === "string" && d.value.startsWith("    at ")) {
        error.stack = String(error) + "\n" + d.value.trimEnd();
      }
    } catch {}
    try {
      handlingException = true;
      if (typeof proc._fatalException !== "function") status = 6;
      else if (proc._fatalException(error, origin === "unhandledRejection")) return;
    } catch (handlerError) {
      error = handlerError;
      status = 7;
    } finally {
      handlingException = false;
    }
    let message;
    try {
      const structured = error != null && (typeof error === "object" || typeof error === "function");
      message = structured && !Error.isError(error) ? require("node:util").inspect(error) : String(error);
      if (Error.isError(error) && error.constructor === Error && error.name !== "Error" && !error.code) {
        message = error.name + " [Error]: " + error.message;
      }
      const stack = stackString(error);
      const typedDiagnostic = error?.name === "SyntaxError" && error?.code &&
        stack?.includes("\n\nSyntaxError [" + error.code + "]:");
      if (stack && !typedDiagnostic && !stack.startsWith(message)) message += "\n" + stack;
      else if (stack) message = stack;
      if (proc.sourceMapsEnabled && stack) {
        const { findSourceMap } = require("node:module");
        const { fileURLToPath } = require("node:url");
        message = message.replace(/((?:file:\/\/|\/|[A-Za-z]:[\\/])[^()\n]+?):(\d+):(\d+)\)?$/gm,
          (match, file, line, col) => {
            try {
              const origin = findSourceMap(file)?.findOrigin(+line, +col);
              if (origin?.fileName && origin.lineNumber != null) {
                const src = origin.fileName.startsWith("file:") ? fileURLToPath(origin.fileName) : origin.fileName;
                return src + ":" + origin.lineNumber + ":" + origin.columnNumber + (match.endsWith(")") ? ")" : "");
              }
            } catch {}
            return match;
          });
      }
      const location = message.match(/^\s*at (?:.*?\()?(.+:(\d+)):(\d+)\)?$/m);
      if (location) {
        let header = location[1] + "\n";
        if (/^\[(?:eval|stdin)\]:\d+$/.test(location[1])) {
          const source = Object.getOwnPropertyDescriptor(proc, "_eval")?.value;
          const line = typeof source === "string" && source.split(/\r\n?|\n/)[Number(location[2]) - 1];
          if (line) {
            const before = line.slice(0, Number(location[3]) - 1).replace(/\bthrow\s+$/, "");
            header += line + "\n" + before.replace(/[^\t]/g, " ") + "^\n\n";
          }
          message = message.replace(/^( +at )<eval> \((\[(?:eval|stdin)\]:\d+:\d+)\)$/gm, "$1$2");
        }
        message = header + message;
      }
      else if (!Error.isError(error)) message = "Uncaught exception\n" + message;
      if (Error.isError(error)) {
        const keys = Object.keys(error).filter(key => key !== "name" && !(typedDiagnostic && key === "code"));
        if (keys.length) {
          const props = Object.create(null);
          for (const key of keys) {
            const d = Object.getOwnPropertyDescriptor(error,key);
            if (d && "value" in d) props[key] = d.value;
          }
          message += " " + require("node:util").inspect(props);
        }
      }
    } catch {
      message = "Uncaught exception";
    }
    fatalExit(message, error, status);
  }
  Object.defineProperty(proc, Symbol.for("lexe.fatalException"), { value: fatal });
  Object.defineProperty(proc, Symbol.for("lexe.fatalAsyncHook"), {
    value(error) {
      let message = "Uncaught exception in async hook";
      try {
        message = Error.isError(error) ? String(error) : "Error: " + String(error);
        const stack = stackString(error);
        if (stack) message = stack.startsWith(message) ? stack : message + "\n" + stack;
      } catch {}
      fatalExit(message, error, 1);
    }
  });
  proc.nextTick = function nextTick(callback, ...args) {
    if (typeof callback !== "function") {
      const error = new TypeError('The "callback" argument must be of type function');
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (proc._exiting) return;
    const uid = init({ callback, args: args.length ? args : undefined });
    const tick = () => {
      if (proc._exiting) return;
      const hook = uid && globals.invokeAsyncHook;
      if (hook) hook("before", "", uid);
      try {
        // User scripts may replace Array.prototype[Symbol.iterator].
        apply(callback, undefined, args);
      } catch (error) {
        fatal(error, "uncaughtException");
      } finally {
        if (hook) {
          hook("after", "", uid);
          hook("destroy", "TickObject", uid);
        }
      }
    };
    // A recovered uncaught exception ends the current tick drain. Resume
    // next turn so a throwing recovery loop cannot starve I/O and immediates.
    if (handlingException) setImmediate(() => enqueue(tick));
    else enqueue(tick);
  };
})
