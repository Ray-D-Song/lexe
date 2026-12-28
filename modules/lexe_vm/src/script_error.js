// Only decorate a native, writable stack. User accessors and frozen error
// objects must pass through vm.runIn* unchanged.
((host) => {
  const { getOwnPropertyDescriptor, defineProperty } = Object;
  const parse = JSON.parse;
  const capture = Error.captureStackTrace;
  const diagnostics = new WeakMap();
  host.vmDiagnostic = diagnostics.get.bind(diagnostics);
  const remember = diagnostics.set.bind(diagnostics);
  // QuickJS uses "value" for the operand of a failed for-of. Recover a
  // simple identifier or literal from the source without evaluating it or
  // inspecting the user's object (which may have custom iterators).
  function iterableOperand(text) {
    const match = /^\s*for\s*\([^()]*?\bof\s+([^()]+)\)/.exec(text);
    if (!match) return;
    const operand = match[1].trim();
    if (/^[a-zA-Z_$][\w$]*(?:\.[a-zA-Z_$][\w$]*)*$/.test(operand)) return operand;
    try {
      parse(operand);
      if (!operand.startsWith("{")) return operand.replace(/"(?:\\.|[^"\\])*"|\s+/g, (s) => (s[0] === '"' ? s : ""));
    } catch {}
  }

  return function formatScriptError(error, source, filename, firstLine, firstColumn, display, syntax) {
    const descriptor = getOwnPropertyDescriptor(error, "stack");
    if (!descriptor?.writable || typeof descriptor.value !== "string") return;
    const stack = descriptor.value;
    const marker = (syntax ? "    at " : "(") + filename + ":";
    const start = stack.indexOf(marker);
    if (start < 0) return;
    const at = start + marker.length;
    const location = /^(-?\d+):(\d+)(?:\)|$)/m.exec(stack.slice(at));
    if (!location) return;
    const line = Number(location[1]);
    const index = line - firstLine;
    const text = source.split(/\r\n?|\n|\u2028|\u2029/, index + 1)[index];
    if (text === undefined) return;
    let column = Number(location[2]);
    const message = getOwnPropertyDescriptor(error, "message");
    if (message?.writable && message.value === "value is not iterable") {
      const operand = iterableOperand(text.slice(column - 1));
      if (operand) {
        message.value = operand + " is not iterable";
        defineProperty(error, "message", message);
      }
    }
    if (syntax && message?.writable && message.value === "variable name expected") {
      const invalid = /\b(?:var|let|const)\s+(?=\d)/.exec(text);
      if (invalid) {
        message.value = "Unexpected number";
        column = invalid.index + invalid[0].length + 1;
        defineProperty(error, "message", message);
      }
    }
    if (typeof message?.value === "string" && message.value.endsWith(" is not defined")) {
      const id = message.value.slice(0, -" is not defined".length);
      if (text.startsWith(id, column)) column++;
    }
    const keyword = text.lastIndexOf("throw", column - 1);
    const caret = keyword >= 0 ? keyword : Math.max(0, column - 1);
    if (!index) column += firstColumn;
    const annotation = filename + ":" + line + "\n" + text + "\n" +
      text.slice(0, caret).replace(/[^\t]/g, " ") + "^\n\n";
    const head = display ? annotation : "";
    if (syntax) {
      capture(error, formatScriptError);
      const replacement = getOwnPropertyDescriptor(error, "stack");
      if (!replacement?.writable || typeof replacement.value !== "string") return;
      descriptor.value = head + replacement.value;
      defineProperty(error, "stack", descriptor);
      remember(error, { stack: descriptor.value, annotation: display ? "" : annotation });
      return;
    }
    // An anonymous top-level script has no function name in a Node stack.
    const prefix = stack.slice(0, start);
    const topLevel = prefix.endsWith("at <eval> ");
    const frame = topLevel
      ? prefix.slice(0, -"<eval> ".length) + filename + ":" + line + ":" + column
      : stack.slice(0, at) + line + ":" + column + ")";
    let title = "";
    if (stack.startsWith("    at ")) {
      const proto = Object.getPrototypeOf(error);
      const name = proto && getOwnPropertyDescriptor(proto, "name")?.value;
      if (typeof name === "string")
        title = name + (typeof message?.value === "string" && message.value ? ": " + message.value : "") + "\n";
    }
    descriptor.value = head + title + frame + stack.slice(at + location[0].length);
    defineProperty(error, "stack", descriptor);
    remember(error, { stack: descriptor.value, annotation: display ? "" : annotation });
  };
});
