(function install(proc, enqueue, init, fatalExit, savedErrorStack, takeThrowTrace, traceUncaught, bin, failedModule, throwSite, host) {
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
  // Use the engine's fast stack builder until a custom formatter is set.
  // A saved default can also be called directly with an array of CallSites.
  function prepareStackTrace(error, frames) {
    let text = String(error);
    if (host.mapStack) return host.mapStack(text, frames);
    for (const frame of frames) text += "\n    at " + frame;
    return text;
  }
  Object.defineProperty(Error, "prepareStackTrace", {
    configurable: true, enumerable: false, writable: true, value: prepareStackTrace,
  });
  // Keep just the failing line. A generated script can be much larger
  // than the exception, and an eval may rethrow another module's error.
  const evalLines = new WeakMap();
  host.evalFailure = function evalFailure(error, source) {
    if (evalLines.has(error)) return;
    const site = throwSite(error);
    const match = site && /:(\d+):\d+$/.exec(site);
    if (!match) return;
    const line = source.split(/\r\n?|\n|\u2028|\u2029/, +match[1])[+match[1] - 1];
    if (line && line.length <= 1024) evalLines.set(error, { site, line });
  };
  function stackString(error) {
    if (!Error.isError(error)) return;
    const d = descriptor(error, "stack");
    const stack = d && ("value" in d ? d.value : savedErrorStack(error));
    if (typeof stack === "string") return stack;
  }

  // Ambiguous eval/stdin is parsed as JS first, then as strip-only TS.
  // If both fail, report the JS exception plus a separate source annotation
  // for a known TS diagnostic. Do not rewrite user-thrown syntax errors.
  function inputDiagnostic(error, line, column) {
    const msg = descriptor(error, "message")?.value;
    if (typeof msg !== "string") return;
    if (error.name === "ReferenceError" && msg.endsWith(" is not defined")) {
      const id = msg.slice(0, -" is not defined".length);
      const token = line.indexOf(id, Math.max(column - 1, 0));
      if (token >= 0 && token <= column + 1) {
        const assign = /^\s*=(?!=|>)/.exec(line.slice(token + id.length));
        return { column: assign ? token + id.length + assign[0].length - 1 : token };
      }
    }
    if (error.name !== "SyntaxError" || /\bthrow\s+(?:new\s+)?SyntaxError\b/.test(line)) return;
    const strip = !proc.execArgv.some(arg => /--no[-_]experimental[-_]strip[-_]types/.test(arg));
    let token, reason, replacement;
    if (msg === "invalid keyword: with") {
      token = /\bwith(?=\s*\()/.exec(line);
      reason = "The 'with' statement is not supported. All symbols in a 'with' block will have type 'any'.";
      replacement = "Strict mode code may not include a with statement";
    } else if (msg === "unsupported keyword: enum") {
      token = /\benum\b/.exec(line);
      reason = "TypeScript enum is not supported in strip-only mode";
      replacement = "Unexpected reserved word";
    } else if (msg.startsWith("await is only valid")) {
      token = /\bawait\b/.exec(line);
      reason = "await isn't allowed in non-async function";
    } else {
      const decl = /\bconst\s+([$_\p{ID_Start}][$_\p{ID_Continue}]*)\s*(?:;|$)/u.exec(line);
      if (decl) reason = "'const' declarations must be initialized";
      if (decl && msg === "Missing initializer in const declaration") {
        const at = decl.index + decl[0].lastIndexOf(decl[1]);
        return { column: at, width: decl[1].length, reason: strip && reason };
      }
      const head = /\binterface\s+([\w$]+)/.exec(line);
      if (head && (msg === "expecting ';'" || msg.includes("'interface'"))) {
        if (msg.includes("'interface'")) {
          token = /\binterface\b/.exec(line);
          replacement = "Unexpected strict mode reserved word";
        } else {
          return { column: head.index + head[0].lastIndexOf(head[1]), width: head[1].length,
            reason: strip && reason, replacement: "Unexpected identifier '" + head[1] + "'" };
        }
      }
    }
    if (token) return { column: token.index, width: token[0].length, reason: strip && reason, replacement };
  }

  function fatal(error, origin) {
    let status = 1;
    const thrown = takeThrowTrace();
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
      const unsafeStack = structured && !Error.isError(error) && descriptor(error, "stack")?.get;
      message = unsafeStack ? Object.prototype.toString.call(error)
        : structured && !Error.isError(error) ? require("node:util").inspect(error)
        : typeof error === "symbol" ? "" : String(error);
      if (Error.isError(error) && error.constructor === Error && error.name !== "Error" && !error.code) {
        message = error.name + " [Error]: " + error.message;
      }
      const stack = stackString(error);
      const vm = host.vmDiagnostic?.(error);
      const scriptDiagnostic = vm && stack === vm.stack;
      const typedDiagnostic = Error.isError(error) && error.name === "SyntaxError" && error?.code &&
        stack?.includes("\n\nSyntaxError [" + error.code + "]:");
      if (scriptDiagnostic) message = vm.annotation + stack;
      else if (stack && !typedDiagnostic && !stack.startsWith(message)) message += "\n" + stack;
      else if (stack) message = stack;
      let trace = typeof thrown === "string" && thrown.trim()
        ? thrown.replace(/^( +at )<eval> \((\[(?:eval|stdin)\]:\d+:\d+)\)$/gm, "$1$2").trimEnd()
        : "";
      const site = throwSite(error);
      const position = site ? "    at " + site : Error.isError(error) ? message : trace;
      let location = position.match(/^\s*at (?:.*?\()?(.+:(\d+)):(\d+)\)?$/m);
      if (location && !scriptDiagnostic) {
        let original;
        if (site && proc.sourceMapsEnabled) {
          try {
            original = host.originalSource?.(location[1].slice(0, -location[2].length - 1), +location[2], +location[3]);
          } catch {}
        }
        if (original)
          location = [null, original.name + ":" + original.line, String(original.line), String(original.column)];
        let header = location[1] + "\n";
        let file = location[1].slice(0, -location[2].length - 1);
        const number = Number(location[2]);
        const evaluated = evalLines.get(error);
        let line;
        if (original) {
          line = original.content.split(/\r\n?|\n/, number)[number - 1];
        } else if (evaluated && evaluated.site === site) {
          line = evaluated.line;
        } else if (file.startsWith("node:")) {
          line = host[file]?.(number);
        } else {
          let source;
          if (file === "[eval]" || file === "[stdin]") {
            source = descriptor(proc, "_eval")?.value;
            message = message.replace(/^( +at )<eval> \((\[(?:eval|stdin)\]:\d+:\d+)\)$/gm, "$1$2");
          } else {
            // A user can replace the stack. Only read an entry or loaded
            // module, subject to the normal file access policy.
            try {
              const entry = proc.argv?.[1];
              if (file.startsWith("file:")) file = require("node:url").fileURLToPath(file);
              if (file === entry || (typeof entry === "string" && file === require("node:path").resolve(entry)) ||
                  Object.hasOwn(require.cache, file) || failedModule(error) === file) {
                const fs = require("node:fs");
                const stat = fs.statSync(file);
                if (stat.isFile() && stat.size <= 4 * 1024 * 1024)
                  source = fs.readFileSync(file, "utf8");
              }
            } catch {}
          }
          if (typeof source === "string") line = source.split(/\r\n?|\n/, number)[number - 1];
        }
        if (line && line.length <= 1024) {
          const column = Number(location[3]) - 1;
          if (Error.isError(error) && Error.stackTraceLimit === 0 && !message.includes("\n"))
            message = "[" + message + "]";
          const input = /^\[(?:eval|stdin)\]:\d+$/.test(location[1]);
          const problem = input && Error.isError(error) ? inputDiagnostic(error, line, column) : null;
          if (problem?.replacement && message.startsWith("SyntaxError: ")) {
            message = "SyntaxError: " + problem.replacement + message.slice(String(error).length);
          }
          let before = line.slice(0, problem?.column ?? column);
          // QuickJS associates the bytecode with the end of the throw
          // keyword. Diagnostics point to the start of the statement.
          if (!original && origin !== "unhandledRejection" && /\bthrow\s*$/.test(before)) {
            before = before.replace(/\bthrow\s*$/, "");
            if (trace) trace = trace.replace(location[1] + ":" + location[3],
              location[1] + ":" + (before.length + 1));
          }
          header += line + "\n" + before.replace(/[^\t]/g, " ") + "^".repeat(problem?.width || 1) + "\n";
          if (original) header += "\n";
          if (problem?.reason) header += problem.reason + "\n";
          if (Error.isError(error) || (input && structured)) header += "\n";
          else header = "\n" + header;
        }
        if ((!structured || unsafeStack) && !traceUncaught) {
          message += "\n(Use `" + bin + " --trace-uncaught ...` to show where the exception was thrown)";
        }
        message = header + message;
      }
      else if (!Error.isError(error)) message = "Uncaught exception\n" + message;
      if (traceUncaught) {
        const frames = trace || stack?.split("\n").filter(line => line.startsWith("    at ")).join("\n");
        if (frames) message += "\nThrown at:\n" + frames;
      }
      if (Error.isError(error)) {
        const keys = Object.keys(error).filter(key => key !== "name" && !(typedDiagnostic && key === "code"));
        if (keys.length) {
          const props = Object.create(null);
          for (const key of keys) {
            const d = Object.getOwnPropertyDescriptor(error,key);
            if (d && "value" in d) props[key] = d.value;
          }
          const inspect = require("node:util").inspect;
          const indent = (text, n) => text.replace(/\n/g, "\n" + " ".repeat(n));
          const fields = [];
          for (const [key, value] of Object.entries(props)) {
            fields.push("  " + key + ": " + indent(inspect(value), 2));
          }
          const errors = descriptor(error, "errors")?.value;
          if (Array.isArray(errors)) {
            const items = errors.map(item => "    " + indent(inspect(item, { compact: false }), 4));
            fields.push("  [errors]: [\n" + items.join(",\n") + "\n  ]");
          }
          message += " {\n" + fields.join(",\n") + "\n}";
        }
      }
    } catch {
      message = "Uncaught exception";
    }
    try {
      const extra = host.errorEmission?.(error);
      if (typeof extra === "string") message += extra;
    } catch {}
    if (proc.env.FORCE_COLOR && proc.env.FORCE_COLOR !== "0" && proc.env.FORCE_COLOR !== "false") {
      const dim = text => "\x1b[90m" + text + "\x1b[39m";
      const base = "(" + proc.cwd() + require("node:path").sep;
      message = message.replace(/^    at .+$/gm, line => {
        if (line.includes("node:")) return dim(line);
        return line.replace(base, dim(base)).replace(/\)$/, dim);
      });
    }
    // Match the Node diagnostic footer with the advertised API version.
    const footer = proc.execArgv?.includes("--no-extra-info-on-fatal-exception") ? "" : "\n\nNode.js " + proc.version;
    fatalExit(message.trimEnd() + footer, error, status);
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
  const bind = Function.prototype.call.bind(Function.prototype.bind);
  // Shared, named dispatcher gives asynchronous errors a stable call site.
  function runTick(uid, callback, args) {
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
  }
  Object.defineProperty(runTick, "name", { value: "process.processTicksAndRejections" });
  proc.nextTick = function nextTick(callback, ...args) {
    if (typeof callback !== "function") {
      const error = new TypeError('The "callback" argument must be of type function');
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (proc._exiting) return;
    const uid = init({ callback, args: args.length ? args : undefined });
    const tick = bind(runTick, undefined, uid, callback, args);
    // A recovered uncaught exception ends the current tick drain. Resume
    // next turn so a throwing recovery loop cannot starve I/O and immediates.
    if (handlingException) setImmediate(() => enqueue(tick));
    else enqueue(tick);
  };
  return prepareStackTrace;
})
