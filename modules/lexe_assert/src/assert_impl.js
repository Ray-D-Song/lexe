"use strict";
(function (plainTypedArray, equalBytes, failAssertion = function (AssertionError, obj) {
  throw new AssertionError(obj);
}) {
  const SINGLETON_KEY = Symbol.for("lexe.assert.singleton");
  if (Object.prototype.hasOwnProperty.call(globalThis, SINGLETON_KEY) && globalThis[SINGLETON_KEY]) {
    return globalThis[SINGLETON_KEY];
  }

  const objectToString = Object.prototype.toString;
  const hasOwn = (o, k) => Object.prototype.hasOwnProperty.call(o, k);
  const isObjectLike = (v) => typeof v === "object" && v !== null;
  // The native accessor checks the RegExp brand across realms without
  // trusting Symbol.toStringTag or running a user-provided method.
  const regexpSource = Object.getOwnPropertyDescriptor(RegExp.prototype, "source").get;
  function isRegExp(value) {
    if (!isObjectLike(value) || value === RegExp.prototype) return false;
    try {
      regexpSource.call(value);
      return true;
    } catch {
      return false;
    }
  }
  const tagOf = (v) => objectToString.call(v).slice(8, -1);

  const sameValueZero = (a, b) => a === b || (a !== a && b !== b);
  // eslint-disable-next-line eqeqeq
  const loosePrimitiveEqual = (a, b) => sameValueZero(a, b) || a == b;

  function ownEnumerableKeys(obj, includeSymbols) {
    const keys = Object.keys(obj);
    if (!includeSymbols) return keys;
    for (const sym of Object.getOwnPropertySymbols(obj)) {
      if (Object.getOwnPropertyDescriptor(obj, sym).enumerable) keys.push(sym);
    }
    return keys;
  }

  const bytesOf = (view) => new Uint8Array(view.buffer, view.byteOffset, view.byteLength);

  function bipartiteMatch(lenA, lenB, canMatch) {
    // Match each index in 0..lenB to a distinct index in 0..lenA.
    const matchToB = new Array(lenA).fill(-1);
    function dfs(bi, visited) {
      for (let ai = 0; ai < lenA; ai++) {
        if (visited[ai]) continue;
        if (!canMatch(ai, bi)) continue;
        visited[ai] = true;
        if (matchToB[ai] === -1 || dfs(matchToB[ai], visited)) {
          matchToB[ai] = bi;
          return true;
        }
      }
      return false;
    }
    for (let bi = 0; bi < lenB; bi++) {
      const visited = new Array(lenA).fill(false);
      if (!dfs(bi, visited)) return false;
    }
    return true;
  }

  const typedArrayName = Object.getOwnPropertyDescriptor(
    Object.getPrototypeOf(Uint8Array.prototype), Symbol.toStringTag
  ).get;
  const boxed = {
    __proto__: null,
    Number: Number.prototype.valueOf,
    Boolean: Boolean.prototype.valueOf,
    String: String.prototype.valueOf,
    Symbol: Symbol.prototype.valueOf,
    BigInt: BigInt.prototype.valueOf,
  };
  const isIndex = k =>
    typeof k === "string" && Number(k) < 0xffffffff && String(Number(k) >>> 0) === k;

  // The recursion path, rather than a cache of every comparison, is needed
  // both for cycles and for backtracking when matching Maps and Sets.
  function compare(a, b, mode, path) {
    if (Object.is(a, b)) return true;
    if (!isObjectLike(a) || !isObjectLike(b)) {
      return mode === "loose" && !isObjectLike(a) && !isObjectLike(b) &&
        typeof a !== "function" && typeof b !== "function" && loosePrimitiveEqual(a, b);
    }
    if (mode === "strict" && Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
    for (const [left, right] of path) {
      if (left === a || right === b) return left === a && right === b;
    }
    if (a === globalThis || b === globalThis || a === globalThis.process || b === globalThis.process) {
      return false;
    }
    const tag = tagOf(a);
    if (tag !== tagOf(b) || Array.isArray(a) !== Array.isArray(b) ||
        ArrayBuffer.isView(a) !== ArrayBuffer.isView(b)) return false;
    path.push([a, b]);
    try {
      return compareObjects(a, b, tag, mode, path);
    } finally {
      path.pop();
    }
  }

  function compareSequence(a, b, partial, equal) {
    if (a.length < b.length || (!partial && a.length !== b.length)) return false;
    let j = 0;
    for (let i = 0; i < a.length && j < b.length; i++) {
      if (equal(a[i], b[j])) j++;
      else if (!partial) return false;
    }
    return j === b.length;
  }

  function compareCollection(a, b, map, partial, equal) {
    if (a.size < b.size || (!partial && a.size !== b.size)) return false;
    // Ordinary Maps and Sets with primitive keys take the linear path.
    let exact = true;
    for (const k of b.keys()) {
      if (!a.has(k) || (map && !equal(a.get(k), b.get(k)))) {
        exact = false;
        break;
      }
    }
    if (exact) return true;
    const left = Array.from(a);
    const right = Array.from(b);
    return bipartiteMatch(left.length, right.length, (i, j) => map
      ? equal(left[i][0], right[j][0]) && equal(left[i][1], right[j][1])
      : equal(left[i], right[j]));
  }

  function compareObjects(a, b, tag, mode, path) {
    const partial = mode === "partial";
    const strict = mode !== "loose";
    const equal = (x, y) => compare(x, y, mode, path);
    let skipIndices = false;
    if (Array.isArray(a)) {
      if (a.length < b.length || (!partial && a.length !== b.length)) return false;
      if (partial) {
        // Sparse slots are not values. Avoid walking the length of sparse arrays.
        const values = arr => Object.keys(arr).filter(isIndex).map(k => arr[k]);
        if (!compareSequence(values(a), values(b), true, equal)) return false;
        skipIndices = true;
      }
    } else if (ArrayBuffer.isView(a)) {
      const kind = typedArrayName.call(a);
      if (kind !== typedArrayName.call(b)) return false;
      if (!strict && /^Float/.test(kind)) {
        if (!compareSequence(a, b, false, (x, y) => x === y)) return false;
      } else if (partial) {
        if (!compareSequence(bytesOf(a), bytesOf(b), true, (x, y) => x === y)) return false;
      } else if (!equalBytes(bytesOf(a), bytesOf(b))) return false;
      // Preserve comparisons of custom enumerable string and symbol keys.
      if (plainTypedArray(a) && plainTypedArray(b)) return true;
      skipIndices = true;
    } else if (Error.isError(a) || Error.isError(b) || a instanceof Error || b instanceof Error) {
      if (Error.isError(a) !== Error.isError(b) || a.name !== b.name ||
          ((!partial || hasOwn(b, "message")) && a.message !== b.message)) {
        return false;
      }
      for (const k of ["cause", "errors"]) {
        if (hasOwn(b, k) ? !hasOwn(a, k) || !equal(a[k], b[k]) : !partial && hasOwn(a, k)) {
          return false;
        }
      }
    } else if (tag === "Map" || tag === "Set") {
      if (!compareCollection(a, b, tag === "Map", partial, equal)) return false;
    } else if (tag === "WeakMap" || tag === "WeakSet") {
      return false;
    } else if (tag === "URL") {
      if (a.href !== b.href) return false;
    } else if (tag === "CryptoKey" && globalThis.__lexeIsCryptoKey) {
      if (!__lexeIsCryptoKey(a) || !__lexeIsCryptoKey(b) || a.type !== b.type ||
          a.extractable !== b.extractable || !deepStrictEqual(a.algorithm, b.algorithm) ||
          !deepStrictEqual(a.usages, b.usages) || !__lexeSameKeyData(a, b)) return false;
    } else if (tag === "KeyObject" && globalThis.__lexeIsKeyObject) {
      if (!__lexeIsKeyObject(a) || !__lexeIsKeyObject(b) || !a.equals(b)) return false;
    } else if (tag === "ArrayBuffer" || tag === "SharedArrayBuffer") {
      const proto = tag === "ArrayBuffer" ? ArrayBuffer.prototype : SharedArrayBuffer.prototype;
      const length = Object.getOwnPropertyDescriptor(proto, "byteLength").get;
      try {
        length.call(a);
        length.call(b);
      } catch {
        return false;
      }
      if (!compareSequence(new Uint8Array(a), new Uint8Array(b), partial, (x, y) => x === y)) {
        return false;
      }
    } else if (tag === "Date" || tag === "RegExp" || boxed[tag]) {
      // A forged @@toStringTag does not grant the corresponding internal slots.
      try {
        if (tag === "Date") {
          if (Date.prototype.getTime.call(a) !== Date.prototype.getTime.call(b)) return false;
        } else if (tag === "RegExp") {
          const source = Object.getOwnPropertyDescriptor(RegExp.prototype, "source").get;
          if (source.call(a) !== source.call(b) || a.flags !== b.flags || a.lastIndex !== b.lastIndex) {
            return false;
          }
        } else if (!Object.is(boxed[tag].call(a), boxed[tag].call(b))) return false;
      } catch {
        return false;
      }
    }

    const keys = obj => {
      const names = ownEnumerableKeys(obj, strict);
      return skipIndices ? names.filter(k => !isIndex(k)) : names;
    };
    const expectedKeys = keys(b);
    if (!partial && keys(a).length !== expectedKeys.length) return false;
    for (const k of expectedKeys) {
      if (!Object.prototype.propertyIsEnumerable.call(a, k) || !equal(a[k], b[k])) return false;
    }
    return true;
  }

  const deepEqual = (a, b) => compare(a, b, "loose", []);
  const deepStrictEqual = (a, b) => compare(a, b, "strict", []);
  const partialDeepStrictEqual = (a, b) => compare(a, b, "partial", []);

  // --- AssertionError -----------------------------------------------------

  const inspectOptions = {
    compact: false, depth: 1000, customInspect: false, maxArrayLength: Infinity,
    breakLength: Infinity, sorted: true, getters: true,
  };

  function inspect(value, options = inspectOptions) {
    try {
      return require("node:util").inspect(value, options);
    } catch {
      return objectToString.call(value);
    }
  }

  function quote(value) {
    const delimiter = value.includes("'") && !value.includes('"') ? '"' : "'";
    const escaped = JSON.stringify(value).slice(1, -1);
    if (delimiter === '"') return '"' + escaped + '"';
    return "'" + escaped.replace(/\\"/g, '"').replace(/'/g, "\\'") + "'";
  }

  // Assertion diffs use a line per entry, even for short arrays. Ignore
  // custom inspectors and never enumerate an object's inherited properties.
  function render(value, indent = "", path = new Map()) {
    if (typeof value === "string") {
      if (value.length > 80 && value.includes("\n")) {
        return value.match(/[^\n]*\n|[^\n]+$/g).map(quote).join(" +\n" + indent + "  ");
      }
      return quote(value);
    }
    if (typeof value === "function") return value.name ? "[Function: " + value.name + "]" : "[Function (anonymous)]";
    if (typeof value === "symbol") return String(value);
    if (!isObjectLike(value)) return inspect(value);
    if (path.has(value)) {
      if (!path.get(value)) {
        path.next = (path.next || 0) + 1;
        path.set(value, path.next);
      }
      return "[Circular *" + path.get(value) + "]";
    }
    if (path.size >= 64) return "...";
    if (value === globalThis || value === globalThis.process) return "[object " + tagOf(value) + "]";
    path.set(value, 0);
    try {
      const next = indent + "  ";
      const item = v => render(v, next, path);
      const tag = tagOf(value);
      const proto = Object.getPrototypeOf(value);
      const name = proto?.constructor?.name;
      const array = Array.isArray(value);
      const typed = ArrayBuffer.isView(value) && !(value instanceof DataView);
      const lines = [];
      let label = !proto ? "[Object: null prototype]" : name && name !== "Object" ? name : "";
      if (tag === "Arguments") label = "[Arguments]";
      let keys = ownEnumerableKeys(value, true);
      if (array || typed) {
        label = typed ? name + "(" + value.length + ")" + (name === "Buffer" ? " [Uint8Array]" : "") : "";
        let index = 0;
        for (const k of keys) {
          if (!isIndex(k)) continue;
          if (lines.length >= 2048) {
            lines.push("...");
            break;
          }
          if (+k > index) lines.push("<" + (+k - index) + " empty items>");
          lines.push(item(value[k]));
          index = +k + 1;
        }
        keys = keys.filter(k => !isIndex(k));
      } else if (Error.isError(value)) {
        label = "[" + Error.prototype.toString.call(value) + "]";
        for (const key of ["cause", "errors"]) {
          if (hasOwn(value, key) && !keys.includes(key)) lines.push("[" + key + "]: " + item(value[key]));
        }
        if (!keys.length && !lines.length) return label;
      } else if (tag === "Date" || tag === "RegExp") {
        const repr = tag === "RegExp" ? RegExp.prototype.toString.call(value)
          : Number.isNaN(Date.prototype.getTime.call(value)) ? "Invalid Date" : Date.prototype.toISOString.call(value);
        label = name === tag ? repr : name + " " + repr;
        if (!keys.length) return label;
      } else if (tag === "URL") {
        lines.push("href: " + item(value.href));
      } else if (tag === "Map" || tag === "Set") {
        label += "(" + value.size + ")";
        for (const entry of value) {
          lines.push(tag === "Map" ? item(entry[0]) + " => " + item(entry[1]) : item(entry));
          if (lines.length >= 2048) { lines.push("..."); break; }
        }
        lines.sort();
      }
      for (const k of keys.sort((x, y) => String(x) < String(y) ? -1 : String(x) === String(y) ? 0 : 1)) {
        if (lines.length >= 2048) { lines.push("..."); break; }
        const key = typeof k === "symbol" ? String(k) : /^[\w$]+$/.test(k) && !/^\d/.test(k) ? k : quote(k);
        const getter = Object.getOwnPropertyDescriptor(value, k)?.get;
        const repr = item(value[k]);
        lines.push(key + ": " + (getter ? "[Getter: " + repr + "]" : repr));
      }
      const body = lines.length ? "\n" + next + lines.join(",\n" + next) + "\n" + indent : "";
      const ref = path.get(value) ? "<ref *" + path.get(value) + "> " : "";
      return ref + (label ? label + " " : "") + (array || typed ? "[" + body + "]" : "{" + body + "}");
    } catch {
      return inspect(value);
    } finally {
      path.delete(value);
    }
  }

  // Match unchanged lines, treating an optional trailing comma as context.
  // Bound the table for unrelated large values so a failing test cannot
  // exhaust memory just by constructing the AssertionError.
  function diffLines(a, b) {
    const left = a.split("\n"), right = b.split("\n");
    const x = left.map(l => l.replace(/,$/, "")), y = right.map(l => l.replace(/,$/, ""));
    const rows = [];
    let i = 0, j = 0, m = x.length, n = y.length;
    function context() {
      const l = left[i++], r = right[j++];
      rows.push("  " + (l.length >= r.length ? l : r));
    }
    while (i < m && j < n && x[i] === y[j]) context();
    if ((m - i + 1) * (n - j + 1) > 262144) {
      while (m > i && n > j && x[m - 1] === y[n - 1]) { m--; n--; }
    }
    const width = n - j + 1, cells = (m - i + 1) * width;
    if (cells <= 262144 && i < m && j < n) {
      const lcs = new Uint32Array(cells);
      const offset = i * width + j;
      for (let u = m - 1; u >= i; u--) {
        for (let v = n - 1; v >= j; v--) {
          const pos = u * width + v - offset;
          lcs[pos] = x[u] === y[v] ? 1 + lcs[pos + width + 1] : Math.max(lcs[pos + width], lcs[pos + 1]);
        }
      }
      while (i < m && j < n) {
        const pos = i * width + j - offset;
        if (x[i] === y[j]) context();
        else if (lcs[pos + width] > lcs[pos + 1] ||
                 (lcs[pos + width] === lcs[pos + 1] && m - i > n - j)) rows.push("+ " + left[i++]);
        else rows.push("- " + right[j++]);
      }
    }
    while (i < m) rows.push("+ " + left[i++]);
    while (j < n) rows.push("- " + right[j++]);
    while (i < x.length) context();

    const output = [];
    for (let k = 0; k < rows.length;) {
      if (!rows[k].startsWith("  ")) {
        const removed = [];
        do {
          const row = rows[k++];
          (row[0] === "+" ? output : removed).push(row);
        } while (k < rows.length && !rows[k].startsWith("  "));
        output.push(...removed);
        continue;
      }
      const start = k;
      while (k < rows.length && rows[k].startsWith("  ")) k++;
      if (k - start > 7) output.push(...rows.slice(start, start + 5), "...", rows[k - 1]);
      else output.push(...rows.slice(start, k));
    }
    const skipped = output.includes("...") || output.length > 50;
    return "+ actual - expected\n" + (skipped ? "... Skipped lines\n" : "") + "\n" +
      output.slice(0, 50).join("\n") + (output.length > 50 ? "\n..." : "") + "\n";
  }

  function received(value) {
    if (value == null) return String(value);
    if (isObjectLike(value)) return "an instance of " + (value.constructor?.name || "Object");
    if (typeof value === "function") return "function " + value.name;
    return "type " + typeof value + " (" + render(value) + ")";
  }

  function invalidType(name, type, value) {
    const error = new TypeError('The "' + name + '" argument must be ' + type + ". Received " + received(value));
    error.code = "ERR_INVALID_ARG_TYPE";
    throw error;
  }

  function comparisonMessage(a, b, operator, custom) {
    if (custom != null && !["strictEqual", "deepStrictEqual", "partialDeepStrictEqual"].includes(operator)) {
      return String(custom);
    }
    if (operator === "fail") return "Failed";
    if (operator === "deepEqual") {
      return "Expected values to be loosely deep-equal:\n\n" + inspect(a) +
        "\n\nshould loosely deep-equal\n\n" + inspect(b);
    }
    if (operator === "notDeepEqual") {
      const actual = inspect(a);
      const expected = inspect(b);
      return actual === expected ? 'Expected "actual" not to be loosely deep-equal to:\n\n' + actual
        : "Expected values not to be loosely deep-equal:\n\n" + actual +
          "\n\nshould not loosely deep-equal\n\n" + expected;
    }
    const left = render(a);
    const refs = (isObjectLike(a) || typeof a === "function") && (isObjectLike(b) || typeof b === "function");
    if (operator === "notDeepStrictEqual" || operator === "notStrictEqual") {
      const header = operator === "notDeepStrictEqual" ? 'Expected "actual" not to be strictly deep-equal to:'
        : refs ? 'Expected "actual" not to be reference-equal to "expected":'
        : 'Expected "actual" to be strictly unequal to:';
      const lines = left.split("\n");
      const body = lines.length > 50 ? lines.slice(0, 46).join("\n") + "\n..." : left;
      return header + (left.length > 5 ? "\n\n" : " ") + body + (lines.length > 1 ? "\n" : "");
    }
    const right = render(b);
    const header = custom != null ? String(custom)
      : operator === "strictEqual" ? (refs ? 'Expected "actual" to be reference-equal to "expected":' : "Expected values to be strictly equal:")
      : operator === "deepStrictEqual" ? "Expected values to be strictly deep-equal:"
      : operator === "partialDeepStrictEqual" ? "Expected values to be partially and strictly deep-equal:" : "";
    if (!header) return left + " " + operator + " " + right;
    if (left === right && isObjectLike(a)) {
      const lines = left.split("\n");
      return (custom ?? "Values have same structure but are not reference-equal:") + "\n\n" +
        lines.slice(0, 50).join("\n") + (lines.length > 50 ? "\n..." : "") + "\n";
    }
    if (!refs && left !== right && left.length + right.length <= 13 &&
        !(a === 0 && b === 0)) return header + "\n\n" + left + " !== " + right + "\n";
    let diff = diffLines(left, right);
    if (!refs && !left.includes("\n") && !right.includes("\n") && Math.max(left.length,right.length) < 80) {
      let pos = 0;
      while (pos < left.length && left[pos] === right[pos]) pos++;
      if (pos > 2) diff += " ".repeat(pos + 2) + "^\n";
    }
    return header + "\n" + diff;
  }

  function inspectField(value) {
    if (typeof value === "string") {
      let text = value.length > 512 ? value.slice(0, 488) + "..." : value;
      const lines = text.match(/[^\n]*\n|[^\n]+$/g);
      if (lines && lines.length > 10) text = lines.slice(0, 10).join("") + "...";
      return render(text, "  ");
    }
    return inspect(value, { depth: -1, customInspect: false });
  }

  class AssertionError extends Error {
    constructor(options) {
      if (!isObjectLike(options)) invalidType("options", "of type object", options);
      const {message, actual, expected, operator = "fail", generatedMessage = message == null,
        stackStartFn = options.stackStartFunction} = options;
      super(comparisonMessage(actual, expected, operator, message));
      this.name = "AssertionError";
      this.generatedMessage = generatedMessage;
      this.code = "ERR_ASSERTION";
      this.actual = actual;
      this.expected = expected;
      this.operator = operator;
      // QuickJS records the Error heading during super(), before the
      // subclass has its name and code. The message can span many lines.
      // Apply the limit after omitting the assertion implementation.
      const filtered = typeof stackStartFn === "function" && typeof Error.captureStackTrace === "function";
      if (filtered) Error.captureStackTrace(this, stackStartFn);
      const stack = String(this.stack);
      const title = filtered ? this.name : "Error";
      const heading = this.message ? title + ": " + this.message : title;
      const frames = (stack === heading ? "" : stack.startsWith(heading + "\n")
        ? stack.slice(heading.length + 1) : stack).split("\n");
      // Strip our synchronous helper calls. An awaiting outer assertion
      // belongs to the caller and is part of the asynchronous stack.
      while (frames.length && !/^\s*at async /.test(frames[0]) &&
             (frames[0].includes("(node:assert:") || /^\s*at (?:call|apply) \(native\)/.test(frames[0]))) {
        frames.shift();
      }
      if (!filtered && stackStartFn?.name) {
        const start = frames.findIndex(frame => frame.includes("at " + stackStartFn.name + " ("));
        if (start >= 0) frames.splice(0, start + 1);
      }
      this.stack = [this.toString(), ...frames.filter(Boolean)].join("\n");
    }
    [Symbol.for("nodejs.util.inspect.custom")]() {
      return this.stack + " {\n  generatedMessage: " + this.generatedMessage +
        ",\n  code: " + quote(this.code) + ",\n  actual: " + inspectField(this.actual) +
        ",\n  expected: " + inspectField(this.expected) + ",\n  operator: " + inspectField(this.operator) + "\n}";
    }
    toString() {
      return this.name + " [" + this.code + "]: " + this.message;
    }
  }

  let warnedFail = false;
  function fail(actual, expected, message, operator, stackStartFn) {
    if (arguments.length < 2) {
      message = actual;
      actual = undefined;
    } else {
      if (arguments.length === 2) operator = "!=";
      if (!warnedFail) {
        warnedFail = true;
        process.emitWarning("assert.fail() with more than one argument is deprecated. " +
          "Please use assert.strictEqual() instead or only pass a message.", "DeprecationWarning", "DEP0094");
      }
    }
    if (Error.isError(message)) throw message;
    throw new AssertionError({message, actual, expected, operator: operator || "fail", stackStartFn});
  }

  // QuickJS gives the column of the call, including the CommonJS wrapper
  // on the first line. Only inspect regular source files on assertion failure.
  function extractCall(file, line, column) {
    const fs = require("node:fs");
    const stat = fs.statSync(file);
    if (!stat.isFile() || stat.size > 8 * 1024 * 1024) return;
    const lines = fs.readFileSync(file, "utf8").split(/\r?\n/, line + 32);
    // On non-literal arguments the bytecode can point into an expression
    // inside the call, even on the next line. Walk back to its opening call.
    const names = /[\p{ID_Start}_$][\p{ID_Continue}.$]*(?:\[['"][\w$]+['"]\])*\s*\(/gu;
    let call, start;
    for (let n = 0; n < 8 && line > 0; n++, line--) {
      start = lines[line - 1];
      if (!start) return;
      for (const m of start.matchAll(names)) {
        if (!n && m.index >= column) break;
        if (n && !start.endsWith("(")) continue;
        // Advance to the next statement or callback body. Parentheses
        // still open at this position belong to the outer expression.
        if (call) {
          const before = start.slice(call.index + call[0].length, m.index);
          let depth = 0;
          for (const c of before) {
            if (c === "(") depth++;
            else if (c === ")") depth--;
          }
          if (depth > 0 || (depth === 0 && !/(?:=>|[;{])\s*$/.test(before))) continue;
        }
        call = m;
      }
      if (call) break;
    }
    if (!call) return;
    const text = lines.slice(line - 1).join("\n").slice(call.index, call.index + 4096);
    let level = 0, delimiter = "";
    for (let i = call[0].length - 1; i < text.length; i++) {
      const ch = text[i];
      if (delimiter) {
        if (ch === "\\") i++;
        else if (ch === delimiter) delimiter = "";
      } else if (ch === "'" || ch === '"' || ch === "`") delimiter = ch;
      else if (ch === "(") level++;
      else if (ch === ")" && --level === 0) {
        const indent = start.match(/^\s*/)[0];
        return text.slice(0, i + 1).split("\n").map(l =>
          "  " + (l.startsWith(indent) ? l.slice(indent.length) : l)
        ).join("\n").replace(/[\x00-\x08\x0b-\x1f]/g, c => "\\u" + c.charCodeAt(0).toString(16).padStart(4, "0"));
      }
    }
  }

  function expressionMessage(value) {
    try {
      let stack;
      const limit = Error.stackTraceLimit;
      try {
        if (limit < 5) Error.stackTraceLimit = 5;
        stack = new Error().stack;
      } finally {
        if (limit < 5) Error.stackTraceLimit = limit;
      }
      // Only the direct caller can supply the assertion's expression.
      // Builtins and dynamic code (which can inherit their caller's file
      // name) don't have a file to read. Ignore transparent test wrappers.
      const caller = String(stack).split("\n").find(line =>
        /^\s+at /.test(line) && !/\((?:node:assert|test):\d+:\d+\)$/.test(line));
      const frame = caller && !/^\s+at (?:<eval>|eval) /.test(caller) &&
        /^\s+at (?:.*? \()?((?:file:\/\/|\/|[A-Za-z]:[\\/]).+):(\d+):(\d+)\)?$/.exec(caller);
      if (frame) {
        const file = frame[1].startsWith("file:") ? require("node:url").fileURLToPath(frame[1]) : frame[1];
        const call = extractCall(file, Number(frame[2]), Number(frame[3]));
        if (call) return "The expression evaluated to a falsy value:\n\n" + call + "\n";
      }
    } catch {}
    return comparisonMessage(value, true, "==");
  }

  function ok(value, message) {
    if (value) return;
    if (Error.isError(message)) throw message;
    throw new AssertionError({
      message: message ?? (arguments.length ? expressionMessage(value) : "No value argument passed to `assert.ok()`"),
      actual: value, expected: true, operator: "==", generatedMessage: message == null,
    });
  }

  function check(operator, matches) {
    return function compare(actual, expected, message) {
      if (arguments.length < 2) {
        const err = new TypeError('The "actual" and "expected" arguments must be specified');
        err.code = "ERR_MISSING_ARGS";
        throw err;
      }
      if (matches(actual, expected)) return;
      if (Error.isError(message)) throw message;
      failAssertion(AssertionError, { actual, expected, operator, message, stackStartFn: compare });
    };
  }

  const equal = check("==", loosePrimitiveEqual);
  const notEqual = check("!=", (a, b) => !loosePrimitiveEqual(a, b));
  const strictEqual = check("strictEqual", Object.is);
  const notStrictEqual = check("notStrictEqual", (a, b) => !Object.is(a, b));
  const deepEqualAssert = check("deepEqual", deepEqual);
  const deepStrictEqualAssert = check("deepStrictEqual", deepStrictEqual);
  const notDeepEqualAssert = check("notDeepEqual", (a, b) => !deepEqual(a, b));
  const notDeepStrictEqualAssert = check("notDeepStrictEqual", (a, b) => !deepStrictEqual(a, b));
  const partialDeepStrictEqualAssert = check("partialDeepStrictEqual", partialDeepStrictEqual);

  // --- throws / rejects ---------------------------------------------------
  //
  const noError = Symbol("no error");

  function regexpFailure(value, regexp, negative) {
    const kind = negative ? "was expected to not match" : "did not match";
    return "The input " + kind + " the regular expression " + regexp + ". Input:\n\n" + render(value) + "\n";
  }

  function matchError(thrown, expected, custom) {
    if (expected == null) return null;
    if (isRegExp(expected)) {
      const input = String(thrown);
      return expected.test(input) ? null : regexpFailure(input, expected, false);
    }
    if (typeof expected === "function") {
      if (expected.prototype && thrown instanceof expected) return null;
      if (expected === Error || Error.isPrototypeOf(expected)) {
        const name = thrown?.constructor?.name;
        const description = Error.isError(thrown) ? name : inspect(thrown, { depth: -1 });
        const reason = Error.isError(thrown) && name === expected.name
          ? "an error with identical name but a different prototype." : '"' + description + '"';
        return 'The error is expected to be an instance of "' + expected.name + '". Received ' +
          reason + (thrown?.message ? "\n\nError message:\n\n" + thrown.message : "");
      }
      const result = expected.call({}, thrown);
      if (result === true) return null;
      const name = expected.name ? ' "' + expected.name + '"' : "";
      return "The" + name + ' validation function is expected to return "true". Received ' +
        inspect(result, {}) + (Error.isError(thrown) ? "\n\nCaught error:\n\n" + thrown : "");
    }

    // Error.name and Error.message can be inherited or non-enumerable.
    const keys = new Set(Object.keys(expected));
    if (Error.isError(expected)) {
      keys.add("name");
      keys.add("message");
    }
    if (!keys.size) {
      const err = new TypeError("The argument 'error' may not be an empty object. Received " + inspect(expected, {}));
      err.code = "ERR_INVALID_ARG_VALUE";
      throw err;
    }
    if (!isObjectLike(thrown)) return comparisonMessage(thrown, expected, "deepStrictEqual", custom);
    class Comparison {}
    const left = new Comparison(), right = new Comparison();
    let mismatch = false;
    for (const key of keys) {
      const actual = thrown[key], pattern = expected[key];
      const matches = typeof actual === "string" && isRegExp(pattern) && pattern.test(actual);
      if (key in thrown) Object.defineProperty(left, key, {__proto__: null, value: actual, enumerable: true});
      Object.defineProperty(right, key, {__proto__: null, value: matches ? actual : pattern, enumerable: true});
      if (!hasOwn(left, key) || !(matches || deepStrictEqual(actual, pattern))) mismatch = true;
    }
    return mismatch ? comparisonMessage(left, right, "deepStrictEqual") : null;
  }

  function expectError(operator, actual, expected, message) {
    if (typeof expected === "string" && message === undefined) {
      const sameMessage = actual?.message === expected;
      if (actual === expected || sameMessage) {
        const err = new TypeError('The "error/message" argument is ambiguous. The error ' +
          (sameMessage ? "message " : "") + '"' + expected + '" is identical to the message.');
        err.code = "ERR_AMBIGUOUS_ARGUMENT";
        throw err;
      }
      message = expected;
      expected = undefined;
    } else if (expected != null && typeof expected !== "function" && !isObjectLike(expected)) {
      invalidType("error", "of type function or an instance of Error, RegExp, or Object", expected);
    }
    if (actual === noError) {
      const kind = operator === "throws" ? "exception" : "rejection";
      const label = expected?.name ? " (" + expected.name + ")" : "";
      throw new AssertionError({
        message: "Missing expected " + kind + label + (message ? ": " + message : "."),
        operator, expected,
      });
    }
    const problem = matchError(actual, expected, message);
    if (problem == null) return;
    const diff = isObjectLike(expected) && !isRegExp(expected) && !isObjectLike(actual);
    throw new AssertionError({
      message: diff ? problem : message ?? problem, actual, expected, operator, generatedMessage: message == null,
    });
  }

  function expectNoError(operator, actual, expected, message) {
    if (typeof expected === "string") {
      message = expected;
      expected = undefined;
    }
    if (expected != null && typeof expected !== "function" && !isRegExp(expected)) {
      invalidType("expected", "of type function or an instance of RegExp", expected);
    }
    if (matchError(actual, expected) !== null) throw actual;
    const kind = operator === "doesNotThrow" ? "exception" : "rejection";
    throw new AssertionError({
      message: "Got unwanted " + kind + (message ? ": " + message : ".") +
        '\nActual message: "' + actual?.message + '"',
      actual, expected, operator,
    });
  }

  function throws(fn, expected, message) {
    if (typeof fn !== "function") invalidType("fn", "of type function", fn);
    let actual = noError;
    try { fn(); } catch (e) { actual = e; }
    expectError("throws", actual, expected, message);
  }

  function doesNotThrow(fn, expected, message) {
    if (typeof fn !== "function") invalidType("fn", "of type function", fn);
    try { fn(); } catch (e) { expectNoError("doesNotThrow", e, expected, message); }
  }

  function getPromise(input) {
    const fromFn = typeof input === "function";
    const value = fromFn ? input() : input;
    if (isObjectLike(value) && typeof value.then === "function" && typeof value.catch === "function") {
      return value;
    }
    const description = received(value);
    const error = new TypeError(fromFn
      ? 'Expected instance of Promise to be returned from the "promiseFn" function but got ' + description + "."
      : 'The "promiseFn" argument must be of type function or an instance of Promise. Received ' + description);
    error.code = fromFn ? "ERR_INVALID_RETURN_VALUE" : "ERR_INVALID_ARG_TYPE";
    throw error;
  }

  async function rejects(promiseOrFn, expected, message) {
    // Synchronous throws from the function are usage errors, not a rejection
    // of its returned promise. Keep them outside of the matcher.
    const promise = getPromise(promiseOrFn);
    let actual = noError;
    try { await promise; } catch (e) { actual = e; }
    expectError("rejects", actual, expected, message);
  }

  async function doesNotReject(promiseOrFn, expected, message) {
    const promise = getPromise(promiseOrFn);
    try { await promise; } catch (e) { expectNoError("doesNotReject", e, expected, message); }
  }

  function checkMatch(value, regexp, message, negative) {
    if (!isRegExp(regexp)) invalidType("regexp", "an instance of RegExp", regexp);
    if (typeof value === "string" && regexp.test(value) !== negative) return;
    if (Error.isError(message)) throw message;
    const problem = typeof value === "string" ? regexpFailure(value, regexp, negative)
      : 'The "string" argument must be of type string. Received type ' + typeof value + " (" + inspect(value, {}) + ")";
    throw new AssertionError({
      message: message ?? problem, actual: value, expected: regexp,
      operator: negative ? "doesNotMatch" : "match", generatedMessage: message == null,
    });
  }

  function match(value, regexp, message) { checkMatch(value, regexp, message, false); }
  function doesNotMatch(value, regexp, message) { checkMatch(value, regexp, message, true); }

  function ifError(value) {
    if (value === null || value === undefined) return;
    const newErr = new AssertionError({
      message: "ifError got unwanted exception: " + (typeof value?.message === "string"
        ? value.message || value.constructor?.name || "" : inspect(value, {})),
      actual: value,
      expected: null,
      operator: "ifError",
      stackStartFn: ifError,
    });
    const stack = Object.getOwnPropertyDescriptor(Object(value), "stack")?.value;
    if (typeof stack === "string" && typeof newErr.stack === "string") {
      const original = stack.split("\n").filter(line => /^    at /.test(line));
      const frames = newErr.stack.split("\n");
      const common = frames.findIndex(line => original.includes(line));
      if (common >= 0) frames.length = common;
      newErr.stack = [...frames, ...original].join("\n");
    }
    throw newErr;
  }

  class CallTracker {
    #calls = new Map();

    calls(fn, exact) {
      if (globalThis.process?._exiting) {
        const error = new Error("Cannot call assert.CallTracker.calls during process exit");
        error.code = "ERR_UNAVAILABLE_DURING_EXIT";
        throw error;
      }
      if (typeof fn === "number") {
        exact = fn;
        fn = function noop() {};
      } else if (fn === undefined) {
        fn = function noop() {};
        if (exact === undefined) exact = 1;
      } else if (typeof fn !== "function") {
        const err = new TypeError(
          'The "fn" argument must be of type function. Received type ' + typeof fn
        );
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }

      if (exact === undefined) exact = 1;
      if (typeof exact !== "number") {
        const err = new TypeError(
          'The "exact" argument must be of type number. Received type ' + typeof exact
        );
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
      if (!Number.isInteger(exact) || exact < 1 || exact > 0xffffffff) {
        const err = new RangeError(
          'The value of "exact" is out of range. It must be >= 1 && <= 4294967295. Received ' + exact
        );
        err.code = "ERR_OUT_OF_RANGE";
        throw err;
      }

      const name = fn.name || "calls";
      const entry = {
        exact,
        fn,
        name,
        calls: [],
        stack: new Error(),
      };
      const trackerFn = new Proxy(fn, {
        __proto__: null,
        apply(target, thisArg, args) {
          entry.calls.push(Object.freeze({thisArg, arguments: Object.freeze(args)}));
          return Reflect.apply(target, thisArg, args);
        },
      });
      this.#calls.set(trackerFn, entry);
      return trackerFn;
    }

    getCalls(fn) {
      const entry = this.#calls.get(fn);
      if (!entry) {
        const err = new TypeError("The 'fn' argument must be a tracked function");
        err.code = "ERR_INVALID_ARG_VALUE";
        throw err;
      }
      return Object.freeze(entry.calls.slice());
    }

    report() {
      const errors = [];
      for (const [, entry] of this.#calls) {
        const actual = entry.calls.length;
        if (actual !== entry.exact) {
          errors.push({
            message:
              "Expected the " +
              entry.name +
              " function to be executed " +
              entry.exact +
              " time(s) but was executed " +
              actual +
              " time(s).",
            actual,
            expected: entry.exact,
            operator: entry.name,
            stack: entry.stack,
          });
        }
      }
      return errors;
    }

    verify() {
      const errors = this.report();
      if (errors.length > 0) {
        throw new AssertionError({
          message: errors.length === 1 ? errors[0].message :
            "Functions were not called the expected number of times",
          operator: undefined,
        });
      }
    }

    reset(fn) {
      if (fn !== undefined) {
        const entry = this.#calls.get(fn);
        if (!entry) {
          const err = new TypeError("The 'fn' argument must be a tracked function");
          err.code = "ERR_INVALID_ARG_VALUE";
          throw err;
        }
        entry.calls = [];
        return;
      }
      for (const [, entry] of this.#calls) {
        entry.calls = [];
      }
    }
  }

  // --- assemble -----------------------------------------------------------

  const assert = ok;
  assert.ok = ok;
  assert.fail = fail;
  assert.equal = equal;
  assert.notEqual = notEqual;
  assert.strictEqual = strictEqual;
  assert.notStrictEqual = notStrictEqual;
  assert.deepEqual = deepEqualAssert;
  assert.notDeepEqual = notDeepEqualAssert;
  assert.deepStrictEqual = deepStrictEqualAssert;
  assert.notDeepStrictEqual = notDeepStrictEqualAssert;
  assert.partialDeepStrictEqual = partialDeepStrictEqualAssert;
  assert.throws = throws;
  assert.doesNotThrow = doesNotThrow;
  assert.rejects = rejects;
  assert.doesNotReject = doesNotReject;
  assert.match = match;
  assert.doesNotMatch = doesNotMatch;
  assert.ifError = ifError;
  assert.AssertionError = AssertionError;
  assert.CallTracker = CallTracker;

  // `assert.strict` is the same surface with the strict variants as the
  // defaults, matching `node:assert/strict`.
  const strict = function strict(...args) {
    ok(...args);
  };
  for (const key of Object.keys(assert)) strict[key] = assert[key];
  strict.ok = ok;
  strict.equal = strictEqual;
  strict.notEqual = notStrictEqual;
  strict.deepEqual = deepStrictEqualAssert;
  strict.notDeepEqual = notDeepStrictEqualAssert;
  strict.strictEqual = strictEqual;
  strict.notStrictEqual = notStrictEqual;
  strict.deepStrictEqual = deepStrictEqualAssert;
  strict.notDeepStrictEqual = notDeepStrictEqualAssert;
  strict.partialDeepStrictEqual = partialDeepStrictEqualAssert;
  strict.strict = strict;
  assert.strict = strict;

  Object.defineProperty(globalThis, SINGLETON_KEY, {
    value: assert,
    enumerable: false,
    configurable: true,
    writable: true,
  });

  return assert;
})
