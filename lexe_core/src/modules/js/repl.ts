// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
import { createRegExpScope, failedModuleFilename } from "lexe:qjs";
import fs from "node:fs";
import { create as createDomain } from "node:domain";
import path from "node:path";
import os from "node:os";
import { Console } from "node:console";
import Module from "node:module";
import { Interface } from "node:readline";
import util from "node:util";
import vm from "node:vm";

let builtinModules: string[] = Module.builtinModules.filter(
  (m: string) => !m.startsWith("node:") && !m.startsWith("_")
);
const pendingDeprecation = process.execArgv.includes("--pending-deprecation") ||
  process.env.NODE_PENDING_DEPRECATION === "1" || /(?:^|\s)--pending-deprecation(?:\s|$)/.test(process.env.NODE_OPTIONS ?? "");
function deprecatedAlias(get: () => any, set: (value: any) => void, message: string, code: string) {
  return {
    configurable: true,
    get: pendingDeprecation ? util.deprecate(get, message, code) : get,
    set: pendingDeprecation ? util.deprecate(set, message, code) : set,
  };
}
function builtins(name: string, code: string) {
  return deprecatedAlias(() => builtinModules, value => { builtinModules = value; },
    `repl.${name} is deprecated. Check module.builtinModules instead`, code);
}

export const REPL_MODE_SLOPPY = Symbol("repl-sloppy");
export const REPL_MODE_STRICT = Symbol("repl-strict");

export function Recoverable(this: { err: unknown }, err: unknown) {
  if (!(this instanceof Recoverable)) {
    return new (Recoverable as any)(err);
  }
  this.err = err;
}
Object.setPrototypeOf(Recoverable.prototype, SyntaxError.prototype);
Object.setPrototypeOf(Recoverable, SyntaxError);

const defaultWriterOptions = {
  showHidden: false,
  depth: 2,
  colors: false,
  customInspect: true,
  showProxy: true,
  maxArrayLength: 100,
  maxStringLength: 10000,
  breakLength: 80,
  compact: 3,
  sorted: false,
  getters: false,
  numericSeparator: false,
};

export function writer(obj: unknown): string {
  return util.inspect(obj, writer.options);
}
writer.options = { ...defaultWriterOptions };

export interface ReplOptions {
  prompt?: string;
  input?: any;
  output?: any;
  terminal?: boolean;
  eval?: (
    cmd: string,
    context: Record<string, any>,
    filename: string,
    callback: (err: unknown, result?: unknown) => void
  ) => void;
  useColors?: boolean;
  useGlobal?: boolean;
  ignoreUndefined?: boolean;
  writer?: (obj: unknown) => string;
  completer?: (line: string, callback: (err: unknown, result: [string[], string]) => void) => void;
  replMode?: symbol;
  breakEvalOnSigint?: boolean;
  preview?: boolean;
  allowBlockingCompletions?: boolean;
  stream?: any;
}

export interface ReplCommand {
  help?: string;
  action: (this: any, text: string) => void;
}

function isRecoverableError(error: unknown, input = ""): boolean {
  if ((error as any)?.name !== "SyntaxError") return false;
  const msg = String((error as SyntaxError).message ?? "");
  return (
    msg.includes("Unexpected end of input") ||
    msg.includes("unexpected end of") ||
    msg.includes("unexpected token in expression: ''") ||
    (msg === "expected '}' after template expression" && /`/.test(input)) ||
    (msg === "missing formal parameter" && /[(,]\s*$/.test(input)) ||
    (msg === "invalid property name" && (/[{,]\s*$/.test(input) || /\bclass\b[^{]*\{[^}]*$/.test(input))) ||
    msg.includes("unterminated") ||
    /Unexpected token\s*$/i.test(msg)
  );
}

// The REPL may inherit a directory that has already been unlinked. Resolve
// its synthetic module relative to the executable, without changing cwd.
function replPath(filename: string): string {
  let base: string;
  try {
    base = process.cwd();
  } catch {
    base = path.dirname(process.execPath);
  }
  return path.resolve(base, filename);
}

function tryEvalCode(
  code: string,
  context: Record<string, any>,
  filename: string,
  useGlobal: boolean,
  strict: boolean,
  breakOnSigint: boolean
): unknown {
  const prefix = strict ? '"use strict"; void 0;\n' : "";
  const trimmed = code.trim();
  const options = /\bimport\s*\(/.test(code)
    ? {
        filename: replPath(filename),
        breakOnSigint,
        importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER,
      }
    : { filename, breakOnSigint, displayErrors: false, lineOffset: strict ? -1 : 0 };
  // Only a compile failure can request another line. A SyntaxError
  // thrown by eval, JSON.parse or new RegExp is a runtime exception.
  let script: InstanceType<typeof vm.Script> | undefined;
  if (trimmed.startsWith("{") && !trimmed.endsWith(";") && !trimmed.startsWith('{"use strict"')) {
    try {
      script = new vm.Script(`${prefix}(${code})`, options);
    } catch (error: any) {
      if (error?.name !== "SyntaxError") throw error;
      // The synthetic closing parenthesis can replace an EOF diagnostic.
      // Check the open expression before falling back to a block.
      try {
        new vm.Script(`${prefix}(${code}`, options);
      } catch (openError) {
        if (!trimmed.endsWith("}") && isRecoverableError(openError, code))
          throw new (Recoverable as any)(openError);
      }
    }
  }
  try {
    if (!script) {
      try {
        script = new vm.Script(prefix + code, options);
      } catch (error: any) {
        if (error?.name !== "SyntaxError" || !/\bawait\b/.test(code)) throw error;
        const body = trimmed.startsWith("await ") ? "return " + code : code;
        script = new vm.Script(`(async () => {${prefix}${body}\n})()`, options);
      }
    }
  } catch (error: any) {
    if (isRecoverableError(error, code)) throw new (Recoverable as any)(error);
    if (error?.name === "SyntaxError") syntaxSources.set(error, code);
    throw error;
  }
  return useGlobal ? script.runInThisContext(options) : script.runInContext(context, options);
}

const syntaxSources = new WeakMap<Error, string>();
function syntaxContext(error: any, source: string) {
  const loc = /\bREPL\d+:(\d+):(\d+)/.exec(error.stack);
  const lines = source.trimEnd().split(/\r?\n/);
  const line = lines[loc ? Number(loc[1]) - 1 : lines.length - 1] ?? lines.at(-1) ?? "";
  let column = loc ? Math.max(0, Number(loc[2]) - 1) : 0;
  if (error.message === "function declarations can't appear in single-statement context" && /["']use strict["']/.test(line)) {
    error.message = "In strict mode code, functions can only be declared at top level or inside a block.";
  }
  const statement = /^\s*import\s*(?:(.*?)\s+from\s*)?(["'])([^"']+)\2\s*;?\s*$/.exec(line);
  if (statement) {
    const bindings = statement[1];
    let lhs = "";
    if (bindings) {
      if (/^\*\s+as\s+/.test(bindings)) {
        lhs = "const " + bindings.replace(/^\*\s+as\s+/, "") + " = ";
      } else {
        const names: string[] = [];
        const def = /^([\w$]+)\b/.exec(bindings);
        if (def) names.push("default: " + def[1]);
        const group = /\{([^}]*)\}/.exec(bindings);
        if (group) names.push(...group[1].split(",").map(s => s.trim().replace(/\s+as\s+/, ": ")).filter(Boolean));
        lhs = "const { " + names.join(", ") + " } = ";
      }
    }
    error.message = "Cannot use import statement inside the Node.js REPL, alternatively use dynamic import: " +
      lhs + "await import(" + JSON.stringify(statement[3]) + ");";
  }
  if (error.message === "expecting ';'") {
    const missing = /(?:^|\s)(?:let|var|const)\s+[\w$]+\s+([\w$]+)/.exec(line);
    if (missing) {
      column = missing.index + missing[0].length - missing[1].length;
      error.message = "Unexpected identifier '" + missing[1] + "'";
    }
  }
  return line + "\n" + line.slice(0, column).replace(/[^\t]/g, " ") + "^\n\n";
}

// A required file can fail before its cache entry is committed. Only read
// the filename associated with this exception by the loader. User-supplied
// Error.stack text alone is never a reason to open a file.
function moduleSyntaxContext(error: Error, stack: string) {
  const file = failedModuleFilename(error);
  if (!file) return "";
  // A formatter can prepend the error heading to the parser frame.
  const frame = stack.split("\n").find(line => line.startsWith("    at "))?.trimStart();
  if (!frame) return "";
  if (!frame.startsWith("at " + file + ":")) return "";
  const location = /:(\d+):(\d+)$/.exec(frame);
  if (!location) return "";
  try {
    const stat = fs.statSync(file);
    if (!stat.isFile() || stat.size > 4 * 1024 * 1024) return "";
    const line = fs.readFileSync(file, "utf8").split(/\r\n?|\n/)[Number(location[1]) - 1];
    if (!line || line.length > 1024) return "";
    const column = Math.max(0, Number(location[2]) - 1);
    return file + ":" + location[1] + "\n" + line + "\n" +
      line.slice(0, column).replace(/[^\t]/g, " ") + "^\n\n";
  } catch {
    return "";
  }
}

// Keep the inner script frames, but don't expose the REPL's own evaluation
// and stream dispatch. Pass real CallSites to an application formatter.
function prepareReplStack(error: Error, frames: any[]): string {
  const end = frames.findIndex((site) =>
    /^REPL\d+$/.test(site.getFileName()) && site.getFunctionName() === "<eval>"
  );
  const sites = end < 0 ? [] : frames.slice(0, end);
  const prepare = (Error as any).prepareStackTrace;
  if (typeof prepare === "function") return prepare(error, sites);
  return String(error) + sites.map((site) => "\n    at " + site).join("");
}

let replSequence = 0;
const DOT_COMMAND_RE = /^\s*\.([^\d\s.][^\s]*)(?:\s+(.*))?$/;
// Only property paths are candidates for completion. Never evaluate a call
// or a computed expression supplied as part of a partially entered command.
const MEMBER_CHAIN_RE =
  /^([a-zA-Z_$][\w$]*(?:\??\.[a-zA-Z_$][\w$]*|\[(?:[\w$]+|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`[^`]*`)\])*)(\??\.)([\w$]*)$/;
const LITERAL_MEMBER_RE = /^(\(?(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`[^`]*`|\[\])\)?)(\??\.)([\w$]*)$/;
const IDENTIFIER_TAIL_RE = /([a-zA-Z_$][\w$]*)$/;
const IDENTIFIER = /^[_$\p{ID_Start}][$\p{ID_Continue}\u200c\u200d]*$/u;
const KEYWORDS = (
  "await break case catch class const continue debugger default delete do else enum export extends false finally for " +
  "function if import in instanceof let new null of return static super switch this throw true try typeof var void while with yield"
).split(" ");

function completeFile(input: string): [string[], string] {
  let base = "";
  let files: string[];
  try {
    files = fs.readdirSync(input);
  } catch {
    base = path.basename(input);
    try {
      files = fs.readdirSync(path.dirname(input));
    } catch {
      return [[], base];
    }
  }
  return [files.filter((name) => name.startsWith(base)).sort(), base];
}

// Completion lists directories only when blocking work is allowed.
// Never resolve or load a candidate. In particular, tab completion must
// not execute a package's main module or run a user-defined loader.
function completeModule(prefix: string, esm: boolean, scan: boolean): [string[], string] {
  if (prefix === ".") return [["./", "../"], prefix];
  if (prefix === "..") return [["../"], prefix];
  const local = /^\.{1,2}[\\/]/.test(prefix) || path.isAbsolute(prefix);
  const groups: string[][] = [];
  const seen = new Set<string>();
  function add(names: Iterable<string>) {
    const items: string[] = [];
    for (const name of names) {
      if (!name.startsWith(prefix) || seen.has(name)) continue;
      seen.add(name);
      items.push(name);
    }
    if (items.length) groups.push(items.sort());
  }
  if (!local) {
    add(Module.builtinModules.filter((name) => !name.startsWith("_"))
      .map((name) => name.startsWith("node:") ? name : "node:" + name));
    add(builtinModules);
  }
  if (scan && !prefix.startsWith("node:")) {
    const base = prefix.slice(0, Math.max(prefix.lastIndexOf("/"), prefix.lastIndexOf("\\")) + 1);
    const dirs = local ? ["."] : (Module as any)._nodeModulePaths(path.dirname(replPath("repl")));
    for (const dir of dirs) {
      const items: string[] = [];
      try {
        for (const entry of fs.readdirSync(path.resolve(dir, base), { withFileTypes: true })) {
          if (entry.name.startsWith(".") || entry.name === "node_modules") continue;
          const name = base + entry.name;
          if (!name.startsWith(prefix)) continue;
          if (entry.isDirectory()) {
            items.push(name + "/");
            if (!esm || !local) items.push(name);
          } else if (esm && local) {
            items.push(name);
          } else if (/\.(?:js|json|node|mjs|cjs|ts|mts|cts)$/.test(name)) {
            items.push(name.replace(/\.(?:js|json|node)$/, ""));
          }
        }
      } catch {
        // Missing/unreadable lookup directories are ordinary.
      }
      add(items);
    }
  }
  return [groups.flatMap((items, i) => i ? ["", ...items] : items), prefix];
}

// Prefer properties closest to the receiver, separating prototype levels
// with a blank entry as expected by readline. Never probe a proxy.
function completeProperties(target: any, prefix: string, filter: string, global = false): string[] {
  const seen = new Set<string>();
  const groups: string[][] = [];
  const lower = filter.toLowerCase();
  function group(keys: string[]) {
    const items: string[] = [];
    for (const key of keys) {
      if (!IDENTIFIER.test(key) || seen.has(key) || !key.toLowerCase().startsWith(lower)) continue;
      if (/^__(?:define|lookup)(?:Getter|Setter)__$/.test(key)) continue;
      if (global && (key === "InternalError" || key === "invokeAsyncHook" || key.startsWith("__lexe"))) continue;
      seen.add(key);
      items.push(prefix + key);
    }
    if (!items.length) return;
    groups.push(items.sort());
  }
  if (global && filter) group(KEYWORDS);
  for (let cur = target == null ? null : Object(target); cur; cur = Object.getPrototypeOf(cur)) {
    if (util.types.isProxy(cur)) break;
    const names = Object.getOwnPropertyNames(cur);
    if (global && cur === target && target !== globalThis) names.push(...Object.getOwnPropertyNames(globalThis));
    group(names);
  }
  // Object member completions display inherited groups first, while
  // shadowed properties still belong to their nearest defining object.
  if (!global) groups.reverse();
  const result: string[] = [];
  for (const items of groups) {
    if (result.length) result.push("");
    for (const item of items) result.push(item);
  }
  return result;
}

export function REPLServer(
  this: Record<string, any>,
  options?: string | ReplOptions,
  outputArg?: any,
  evalArg?: ReplOptions["eval"],
  useGlobalArg?: boolean,
  ignoreUndefinedArg?: boolean,
  replModeArg?: symbol
) {
  if (!(this instanceof REPLServer)) {
    process.emitWarning("Instantiating REPLServer without the 'new' keyword has been deprecated.", "DeprecationWarning", "DEP0185");
    return new (REPLServer as any)(options, outputArg, evalArg, useGlobalArg, ignoreUndefinedArg, replModeArg);
  }

  let opts: ReplOptions;
  if (typeof options === "string" || outputArg) {
    opts = {
      prompt: typeof options === "string" ? options : undefined,
      input: outputArg?.stdin ?? outputArg,
      output: outputArg?.stdout ?? outputArg,
      eval: evalArg,
      useGlobal: useGlobalArg,
      ignoreUndefined: ignoreUndefinedArg,
      replMode: replModeArg,
    };
  } else if (options && typeof options === "object") {
    opts = { ...options };
  } else {
    opts = {};
  }

  if (opts.breakEvalOnSigint && opts.eval) {
    throw Object.assign(new TypeError('Cannot specify both "breakEvalOnSigint" and "eval" for REPL'), {
      code: "ERR_INVALID_REPL_EVAL_CONFIG",
    });
  }
  const input = opts.input ?? opts.stream?.stdin ?? opts.stream ?? process.stdin;
  const output = opts.output ?? opts.stream?.stdout ?? opts.stream ?? process.stdout;
  const initialPrompt = opts.prompt ?? "> ";

  const standalone = Boolean((opts as any)[Symbol.for("lexe.repl.standalone")]);
  this.allowBlockingCompletions = !!opts.allowBlockingCompletions;
  this._domain = createDomain();
  this.useGlobal = Boolean(opts.useGlobal);
  this.ignoreUndefined = Boolean(opts.ignoreUndefined);
  this.replMode = opts.replMode === REPL_MODE_STRICT ? REPL_MODE_STRICT : REPL_MODE_SLOPPY;
  this.breakEvalOnSigint = Boolean(opts.breakEvalOnSigint);
  this.editorMode = false;
  this.isCompletionEnabled = true;
  this.underscoreAssigned = false;
  this.last = undefined;
  this.underscoreErrAssigned = false;
  this.lastError = undefined;
  this.lines = [];
  this.lines.level = [];
  this.commands = Object.create(null);

  this._standalone = standalone;
  this._promptCount = 0;
  this._originalPrompt = initialPrompt;
  this._bufferedCommand = "";
  this._editorBuffer = "";
  this._exited = false;
  this._historyPath = null;
  this._inEval = false;

  const customCompleter =
    typeof opts.completer === "function"
      ? opts.completer.length === 2
        ? opts.completer
        : (line: string, cb: (err: unknown, res: any) => void) => cb(null, opts.completer!(line, cb))
      : (line: string, cb: (err: unknown, res: [string[], string]) => void) => this.complete(line, cb);

  if (opts.completer) this.complete = customCompleter;
  // Node's readline.Interface can also initialize a derived instance.
  (Interface as typeof Interface & ((options: ReplOptions) => void)).call(this, {
    ...opts,
    input,
    output,
    prompt: initialPrompt,
    completer: this.completeOnEditorMode(customCompleter),
  });

  if (typeof opts.useColors === "boolean") {
    this.useColors = opts.useColors;
  } else {
    this.useColors = Boolean(
      this.terminal && this.output?.isTTY && (typeof this.output?.hasColors !== "function" || this.output.hasColors())
    );
  }

  if (typeof opts.writer === "function") {
    this.writer = opts.writer;
  } else {
    const boundWriter = (obj: unknown) => {
      // Only list console operations available to this build of the
      // interactive shell. The inspector-only compatibility methods are
      // still accessible on the original object and with showHidden.
      if (obj === globalThis.console && !process.features.inspector && !boundWriter.options.showHidden) {
        const descriptors = Object.getOwnPropertyDescriptors(obj);
        for (const key of ["profile", "profileEnd", "timeStamp", "context", "createTask"]) delete descriptors[key];
        obj = Object.create(Object.getPrototypeOf(obj), descriptors);
      }
      const value = util.inspect(obj, boundWriter.options);
      if (util.types.isNativeError(obj) && !value.includes("\n") && value === String(obj)) return "[" + value + "]";
      // util.inspect's native renderer resets the terminal after each span.
      return this.useColors ? value.replace(/\u001b\[0m$/, "").replace(/\u001b\[0m/g, "\x1b[39m") : value;
    };
    writer.options.colors = this.useColors;
    boundWriter.options = writer.options;
    this.writer = boundWriter;
    if (standalone) {
      Object.defineProperty(util.inspect, "replDefaults", {
        configurable: true,
        enumerable: true,
        get: () => boundWriter.options,
        set(value) {
          if (!value || typeof value !== "object" || Array.isArray(value)) {
            throw Object.assign(new TypeError('The "options" argument must be of type object'), {
              code: "ERR_INVALID_ARG_TYPE",
            });
          }
          Object.assign(boundWriter.options, value);
        },
      });
    }
  }

  if (typeof opts.eval === "function") {
    this.eval = opts.eval;
  } else {
    // A global session shares a realm with the socket host. Preserve its
    // matches between commands without clobbering the host's RegExp state.
    const run = this.useGlobal ? createRegExpScope() : (fn: () => unknown) => fn();
    this.eval = (
      cmd: string,
      context: Record<string, any>,
      filename: string,
      cb: (err: unknown, result?: unknown) => void
    ) => {
      try {
        const res = run(() => tryEvalCode(
          cmd,
          context,
          filename,
          this.useGlobal,
          this.replMode === REPL_MODE_STRICT,
          this.breakEvalOnSigint
        ));
        if (/\bawait\b/.test(cmd) && util.types.isPromise(res)) {
          Promise.resolve(res).then((value) => cb(null, value), cb);
        } else {
          cb(null, res);
        }
      } catch (err) {
        if ((process as any).domain && (process as any).domain !== this._domain) {
          const nested = (process as any).domain;
          nested.exit();
          if (nested.listenerCount("error")) {
            nested.emit("error", err);
            return;
          }
        }
        cb(err);
      }
    };
  }

  const streamMessage = "repl.inputStream and repl.outputStream are deprecated. Use repl.input and repl.output instead";
  Object.defineProperties(this, {
    inputStream: deprecatedAlias(() => this.input, value => { this.input = value; }, streamMessage, "DEP0141"),
    outputStream: deprecatedAlias(() => this.output, value => { this.output = value; }, streamMessage, "DEP0141"),
  });
  this.context = this.createContext();
  this._defineDefaultCommands();

  const reportError = (error: any) => {
    this.lastError = error;
    if (standalone && process.listenerCount("uncaughtException")) {
      process.emit("uncaughtException", error);
      return;
    }
    if (error?.code === "ERR_INVALID_REPL_INPUT") {
      this._writeOutput(`Uncaught:\nTypeError [${error.code}]: ${error.message}\n`);
      return;
    }
    if (error?.code === "MODULE_NOT_FOUND") {
      const message = error.message.split("\n")[0].replace(/ from '.*'$/, "");
      const paths = [...(error.requireStack?.slice(0, -1) ?? []), "<repl>"];
      const trace = Object.getOwnPropertyDescriptor(error, "stack")?.value;
      const frames = typeof trace === "string"
        ? trace.split("\n").filter((s) => s.startsWith("    at ") && !/^    at (?:<eval> \()?REPL\d+:/.test(s)) : [];
      this._writeOutput(`Uncaught Error: ${message}\nRequire stack:\n- ${paths.join("\n- ")}\n` +
        (frames.length ? frames.join("\n") + " {\n" : "{\n") +
        `  code: 'MODULE_NOT_FOUND',\n  requireStack: ${util.inspect(paths)}\n}\n`);
      return;
    }
    if (util.types.isNativeError(error) || error instanceof Error) {
      const source = syntaxSources.get(error);
      if (source) this._writeOutput(syntaxContext(error, source));
      const title = String(error);
      const stack = Object.getOwnPropertyDescriptor(error, "stack")?.value;
      if (!source && error.name === "SyntaxError" && typeof stack === "string") {
        const context = moduleSyntaxContext(error, stack);
        if (context) this._writeOutput(context);
      }
      let message = !source && typeof stack === "string" && stack.startsWith(title) ? stack : title;
      // The context formatter already removed the outer eval frame. An
      // anonymous user function still has a bare REPL location.
      const boundary = /\n    at (?:<eval> \(REPL\d+:|REPL\d+:\d+:\d+(?=\n    at (?:Script\.)?runIn(?:This)?Context\b))/.exec(message);
      if (boundary) message = message.slice(0, boundary.index);
      // Parsing inside eval can leave a second, anonymous parser position
      // in the same input. Keep named user frames and module diagnostics.
      if (error.name === "SyntaxError" && /^\n    at REPL\d+:\d+:\d+\s*$/.test(message.slice(title.length)))
        message = title;
      const keys = Object.keys(error).filter((k) => k !== "domainThrown" && k !== "domainEmitter");
      let detail = "";
      if (keys.length) {
        detail = " {\n" + keys.map((key) => {
          const desc = Object.getOwnPropertyDescriptor(error, key)!;
          const value = "value" in desc ? util.inspect(desc.value, { colors: this.useColors }) : "[Getter]";
          return "  " + key + ": " + value;
        }).join(",\n") + "\n}";
      }
      const first = message.split("\n", 1)[0];
      this._writeOutput((!keys.length && first.length + 9 > 80 ? "Uncaught:\n" : "Uncaught ") + message + detail + "\n");
    } else {
      this._writeOutput(`Uncaught ${this.writer(error)}\n`);
    }
  };
  this._domain.on("error", (error: unknown) => {
    reportError(error);
    if (!this._exited) this.displayPrompt();
  });
  const finishEval = (err: unknown, ret: unknown, suppressPrompt = false) => {
    this._inEval = false;
    if (err && err instanceof Recoverable) {
      this._bufferedCommand += `${this._pendingLine ?? ""}\n`;
      if (!suppressPrompt && !this._exited) {
        this.displayPrompt(true);
      }
      return;
    }

    const hadBuffered = this._bufferedCommand.length > 0;
    this._bufferedCommand = "";
    if (hadBuffered) {
      this.setPrompt(this._originalPrompt);
    }

    if (err) {
      reportError(err);
    } else {
      this.last = ret;
      if (!(this.ignoreUndefined && ret === undefined)) {
        const formatted = this.writer(ret);
        if (formatted !== undefined) {
          this._writeOutput(`${formatted}\n`);
        }
      }
    }

    if (!suppressPrompt && !this._exited) {
      this.displayPrompt();
    }
  };

  this._writeOutput = (text: string) => {
    if (this.output && typeof this.output.write === "function") {
      this.output.write(text);
    }
  };

  this._evaluate = (code: string, suppressPrompt = false) => {
    this._pendingLine = code;
    this._inEval = true;
    this._domain.run(() =>
      this.eval(code, this.context, `REPL${++replSequence}`, (err: unknown, ret: unknown) => finishEval(err, ret, suppressPrompt))
    );
  };

  this.on("line", (line: string) => {
    if (this._exited) return;
    line ??= "";

    if (this.editorMode) {
      this._editorBuffer += line + "\n";
      const indent = /^\s*/.exec(line)![0];
      if (indent && this._sawKeyPress) this.write(indent);
      return;
    }

    const match = DOT_COMMAND_RE.exec(line);
    if (match && (!this._bufferedCommand || Object.hasOwn(this.commands, match[1]))) {
      const keyword = match[1];
      const rest = (match[2] ?? "").trim();
      const cmd = this.commands[keyword];
      if (cmd && typeof cmd.action === "function") {
        const promptCount = this._promptCount;
        try {
          cmd.action.call(this, rest);
        } catch (err) {
          this._writeOutput(`${err instanceof Error ? err.message : String(err)}\n`);
        }
        if (this._promptCount === promptCount && !this._exited && !this.editorMode && keyword !== "exit") {
          this.displayPrompt();
        }
        return;
      }
      this._writeOutput("Invalid REPL keyword\n");
      this.displayPrompt();
      return;
    }

    if (!opts.eval && line === "" && this._bufferedCommand.length === 0) {
      this.displayPrompt();
      return;
    }

    if (!opts.eval && !this._bufferedCommand && /^\s*npm\s+(?:--?)?[\w]+/.test(line)) {
      this._writeOutput("npm should be run outside of the Node.js REPL, in your normal shell.\n(Press Ctrl+D to exit.)\n");
      this.displayPrompt();
      return;
    }
    this.lines.push(line);
    const evalInput = `${this._bufferedCommand}${line}\n`;
    this._pendingLine = line;
    this._inEval = true;
    this._domain.run(() => this.eval(evalInput, this.context, `REPL${++replSequence}`, finishEval));
  });

  this.on("SIGINT", () => {
    if (this._bufferedCommand.length > 0 || this.editorMode) {
      this._bufferedCommand = "";
      this._editorBuffer = "";
      this.editorMode = false;
      this.setPrompt(this._originalPrompt);
      this._writeOutput("\n");
      this.displayPrompt();
      return;
    }
    this.close();
  });

  this.on("close", () => {
    if (!this._exited) {
      this._exited = true;
      this._saveHistorySync();
      process.nextTick(() => this.emit("exit"));
    }
  });

  this.displayPrompt();
}

Object.setPrototypeOf(REPLServer.prototype, Interface.prototype);
Object.setPrototypeOf(REPLServer, Interface);

REPLServer.prototype._ttyWrite = function replTtyWrite(s: string, key: any) {
  if (this.editorMode && key?.ctrl && (key.name === "d" || key.name === "c")) {
    const code = this._editorBuffer + this.line;
    const submit = key.name === "d";
    this.editorMode = false;
    this._editorBuffer = "";
    this.setPrompt(this._originalPrompt);
    if (this.line.trim()) this._addHistory();
    this.line = "";
    this.cursor = 0;
    if (submit && code.trim()) {
      this._writeOutput("\n");
      this.lines.push(code);
      this._evaluate(code + "\n");
    } else {
      if (!code) this._writeOutput("\n(To exit, press Ctrl+C again or Ctrl+D or type .exit)");
      this._writeOutput("\n");
      this.displayPrompt();
    }
    return;
  }
  type ReadlineBase = Interface & { _ttyWrite(input: string, key: unknown): void };
  return (Interface.prototype as ReadlineBase)._ttyWrite.call(this, s, key);
};

REPLServer.prototype._saveHistorySync = function _saveHistorySync() {
  if (!this._historyPath || !this._historyDirty || !Array.isArray(this.history)) return;
  try {
    fs.writeFileSync(this._historyPath, this.history.join("\n"), { mode: 0o600 });
    this._historyDirty = false;
    this.emit("flushHistory");
  } catch {
    // Ignore history flush errors on exit
  }
};

REPLServer.prototype._defineDefaultCommands = function _defineDefaultCommands() {
  this.defineCommand("break", {
    help: "Sometimes you get stuck, this gets you out",
    action(this: any) {
      this.clearBufferedCommand();
      this.editorMode = false;
      this._editorBuffer = "";
      this.setPrompt(this._originalPrompt);
    },
  });

  this.defineCommand("clear", {
    help: "Break, and also clear the local context",
    action(this: any) {
      this.clearBufferedCommand();
      if (!this.useGlobal) {
        this._writeOutput("Clearing context...\n");
        this.resetContext();
      }
    },
  });

  this.defineCommand("exit", {
    help: "Exit the REPL",
    action(this: any) {
      this.close();
    },
  });

  this.defineCommand("help", {
    help: "Print this help message",
    action(this: any) {
      const names = Object.keys(this.commands).filter((key) => this.terminal || key !== "editor").sort();
      const width = Math.max(...names.map((k) => k.length)) + 3;
      for (const name of names) {
        const help = this.commands[name]?.help ?? "";
        this._writeOutput(`.${help ? name.padEnd(width) + help : name}\n`);
      }
      this._writeOutput("\nPress Ctrl+C to abort current expression, Ctrl+D to exit the REPL\n");
    },
  });

  this.defineCommand("save", {
    help: "Save all evaluated commands in this REPL session to a file",
    action(this: any, file: string) {
      if (!file) {
        this._writeOutput('The "file" argument must be specified\n');
        return;
      }
      try {
        fs.writeFileSync(file, this.lines.join("\n"), "utf8");
        this._writeOutput(`Session saved to: ${file}\n`);
      } catch {
        this._writeOutput(`Failed to save: ${file}\n`);
      }
    },
  });

  this.defineCommand("load", {
    help: "Load JS from a file into the REPL session",
    action(this: any, file: string) {
      if (!file) {
        this._writeOutput('The "file" argument must be specified\n');
        return;
      }
      try {
        if (!fs.statSync(file).isFile()) {
          this._writeOutput(`Failed to load: ${file} is not a valid file\n`);
          return;
        }
        const content = fs.readFileSync(file, "utf8");
        if (this.terminal) this._writeOutput(content + "\n");
        this.lines.push(content);
        this._evaluate(content, true);
      } catch (err) {
        this._writeOutput(`Failed to load: ${file}\n`);
      }
    },
  });

  this.defineCommand("editor", {
    help: "Enter editor mode",
    action(this: any) {
      this.editorMode = true;
      this._editorBuffer = "";
      this._writeOutput("// Entering editor mode (Ctrl+D to finish, Ctrl+C to cancel)\n");
      this.setPrompt("");
    },
  });
};

REPLServer.prototype.setupHistory = function setupHistory(
  config:
    | string
    | {
        filePath?: string;
        size?: number;
        history?: string[];
        removeHistoryDuplicates?: boolean;
        onHistoryFileLoaded?: (err: Error | null, repl?: any) => void;
      } = {},
  cb?: (err: Error | null, repl?: any) => void
) {
  const options = typeof config === "string" ? { filePath: config } : config;
  const onReady = cb ?? options.onHistoryFileLoaded;
  this._saveHistorySync();
  this._historyPath = null;
  this._historyDirty = false;
  this.setupHistoryManager({ ...options, onHistoryFileLoaded: undefined });
  const message = (text: string) => {
    this._writeToOutput(text);
    this._refreshLine();
  };
  const disable = () => {
    this._historyPrev = () => {
      delete this._historyPrev;
      message(
        "\nPersistent history support disabled. Set the NODE_REPL_HISTORY environment\nvariable to a valid, user-writable path to enable.\n"
      );
      this._historyPrev();
    };
  };
  let filename = options.filePath?.trim();
  if (filename === undefined) {
    try {
      filename = path.join(os.homedir(), ".node_repl_history");
    } catch {
      message("\nError: Could not get the home directory.\nREPL session history will not be persisted.\n");
    }
  }
  if (!filename) {
    disable();
  } else {
    let fd;
    try {
      fd = fs.openSync(filename, "a+", 0o600);
      if (fs.fstatSync(fd).isFile()) {
        const data = fs.readFileSync(fd, "utf8");
        this.history = data ? data.split(/\r?\n+/, this.historySize) : [];
        this._historyPath = filename;
        this._historyDirty = data !== this.history.join("\n");
        if (!this._historyListener) {
          this._historyListener = () => {
            this._historyDirty = true;
          };
          this.on("history", this._historyListener);
        }
      }
    } catch {
      message("\nError: Could not open history file.\nREPL session history will not be persisted.\n");
      disable();
    } finally {
      if (fd !== undefined) fs.closeSync(fd);
    }
  }
  if (typeof onReady === "function") queueMicrotask(() => onReady(null, this));
};

REPLServer.prototype.clearBufferedCommand = function clearBufferedCommand() {
  this._bufferedCommand = "";
};

REPLServer.prototype.close = function close() {
  if (!this._exited) {
    this._exited = true;
    this._saveHistorySync();
    Interface.prototype.close.call(this);
    process.nextTick(() => this.emit("exit"));
  } else {
    Interface.prototype.close.call(this);
  }
};

REPLServer.prototype.createContext = function createContext() {
  const ctx: Record<string, any> = this.useGlobal ? globalThis : vm.createContext();
  const filename = replPath("repl");
  const localRequire = Module.createRequire(filename);
  const replModule = new Module(filename);
  replModule.id = "<repl>";
  replModule.filename = filename;
  replModule.paths = (Module as any)._nodeModulePaths(path.dirname(filename));
  if (this.useGlobal) {
    Object.assign(ctx, { module: replModule, require: localRequire });
    if (this._standalone) ctx.exports = replModule.exports;
  }
  if (!this.useGlobal) {
    vm.runInContext("Error", ctx).prepareStackTrace = prepareReplStack;
    // Snapshot application globals while keeping the realm's own intrinsics.
    for (const key of Object.keys(globalThis)) {
      if (key === "globalThis" || key === "global" || key === "process" || key === "console") continue;
      const desc = Object.getOwnPropertyDescriptor(globalThis, key);
      if (desc?.configurable) Object.defineProperty(ctx, key, desc);
    }
    ctx.global = ctx;
    const processView = new Proxy(process, {
      get(target, key) {
        if (["on", "addListener", "once", "prependListener", "prependOnceListener"].includes(key as string)) {
          return function (event: string, ...args: any[]) {
            if (event === "uncaughtException") {
              const error: any = new TypeError("Listeners for `uncaughtException` cannot be used in the REPL");
              error.code = "ERR_INVALID_REPL_INPUT";
              throw error;
            }
            Reflect.apply((target as any)[key], target, [event, ...args]);
            return processView;
          };
        }
        return Reflect.get(target, key, target);
      },
    });
    const properties = {
      require: localRequire,
      module: replModule,
      exports: replModule.exports,
      console: new Console(this.output, this.output),
      process: processView,
      Buffer,
      setTimeout,
      clearTimeout,
      setInterval,
      clearInterval,
      setImmediate,
      clearImmediate,
      queueMicrotask,
    };
    for (const [key, value] of Object.entries(properties)) {
      Object.defineProperty(ctx, key, { value, writable: true, configurable: true });
    }
  }
  for (const name of builtinModules) {
    if (name.includes("/") || Object.hasOwn(ctx, name)) continue;
    Object.defineProperty(ctx, name, {
      configurable: true,
      get() {
        const value = localRequire(name);
        Object.defineProperty(ctx, name, { value, writable: true, configurable: true });
        return value;
      },
      set(value) {
        Object.defineProperty(ctx, name, { value, writable: true, configurable: true });
      },
    });
  }
  for (const [key, field] of [
    ["_", "last"],
    ["_error", "lastError"],
  ]) {
    if (!Object.hasOwn(ctx, key)) {
      Object.defineProperty(ctx, key, {
        configurable: true,
        get: () => this[field],
        set: (value) => {
          Object.defineProperty(ctx, key, { value, writable: true, configurable: true });
          if (ctx === this.context) {
            this[key === "_" ? "underscoreAssigned" : "underscoreErrAssigned"] = true;
            this._writeOutput(`Expression assignment to ${key} now disabled.\n`);
          }
        },
      });
    }
  }
  return ctx;
};

REPLServer.prototype.resetContext = function resetContext() {
  if (!this.useGlobal) {
    this.context = this.createContext();
  }
  this.underscoreAssigned = false;
  this.underscoreErrAssigned = false;
  this.lines = [];
  this.lines.level = [];
  this.emit("reset", this.context);
};

REPLServer.prototype.setPrompt = function setPrompt(prompt: string) {
  if (!this._bufferedCommand && !this.editorMode) {
    this._originalPrompt = prompt;
  }
  Interface.prototype.setPrompt.call(this, prompt);
};

REPLServer.prototype.displayPrompt = function displayPrompt(preserveCursor?: boolean) {
  this._promptCount++;
  const nextPrompt = this.editorMode ? "" : this._bufferedCommand.length > 0 ? "| " : this._originalPrompt;
  Interface.prototype.setPrompt.call(this, nextPrompt);
  Interface.prototype.prompt.call(this, preserveCursor);
};

REPLServer.prototype.complete = function complete(
  line: string,
  callback: (err: unknown, result: [string[], string]) => void
) {
  if (!this.isCompletionEnabled) {
    callback(null, [[], line]);
    return;
  }

  const trimmed = line.trimStart();
  if (trimmed.startsWith(".") && this._bufferedCommand.length === 0) {
    const partial = trimmed.slice(1);
    const cmds = Object.keys(this.commands)
      .filter((k) => k.startsWith(partial))
      .sort();
    callback(null, [cmds, partial]);
    return;
  }

  const specifier = /\b(require|import)\s*\(\s*(["'`])([^"'`]*)$/.exec(trimmed);
  if (specifier) {
    callback(null, completeModule(specifier[3], specifier[1] === "import", this.allowBlockingCompletions));
    return;
  }
  if (/\b(?:require|import)\s*\(\s*(["'`])[^"'`]*\1$/.test(trimmed)) {
    callback(null, [[], undefined as any]);
    return;
  }
  const file = this.allowBlockingCompletions && /\bfs(?:\.promises)?\.\s*[a-z]\w+\(\s*["']([^"']*)$/.exec(trimmed);
  if (file) {
    callback(null, completeFile(file[1]));
    return;
  }
  const token = trimmed.replace(/^(?:(?:const|let|var)\s+)?[\w$]+\s*=\s*/, "");
  const literal = LITERAL_MEMBER_RE.exec(token);
  if (literal) {
    const target = literal[1].includes("[]") && /^\(?\[/.test(literal[1]) ? [] : "";
    callback(null, [completeProperties(target, literal[1] + literal[2], literal[3]), token]);
    return;
  }
  const memberMatch = MEMBER_CHAIN_RE.exec(token);
  if (memberMatch) {
    const [, expr, separator, filter] = memberMatch;
    const read = (obj: any, key: string) => {
      if (obj == null) return;
      for (let cur = Object(obj); cur; cur = Object.getPrototypeOf(cur)) {
        if (util.types.isProxy(cur)) return;
        const desc = Object.getOwnPropertyDescriptor(cur, key);
        if (desc) return desc.value;
      }
    };
    const variable = (key: string) => {
      if (Object.hasOwn(this.context, key)) return read(this.context, key);
      try {
        return this.useGlobal ? vm.runInThisContext(key) : vm.runInContext(key, this.context);
      } catch {
        return undefined;
      }
    };
    const root = /^[\w$]+/.exec(expr)![0];
    let target = variable(root);
    for (const [, prop, index] of expr.slice(root.length).matchAll(/\.([\w$]+)|\[(.+?)\]/g)) {
      const key = prop ?? (/^["'`]/.test(index) ? index.slice(1, -1) : /^\d+$/.test(index) ? index : variable(index));
      target = typeof key === "string" || typeof key === "number" ? read(target, String(key)) : undefined;
    }
    callback(null, [completeProperties(target, expr + separator, filter), token]);
    return;
  }

  const idMatch = IDENTIFIER_TAIL_RE.exec(token);
  const filter = idMatch ? idMatch[1] : "";
  if (token && (!idMatch || token[idMatch.index - 1] === ".")) {
    callback(null, [[], token]);
    return;
  }
  callback(null, [completeProperties(this.context ?? globalThis, "", filter, true), filter]);
};

REPLServer.prototype.completeOnEditorMode = function completeOnEditorMode(
  callback: NonNullable<ReplOptions["completer"]>
) {
  return (line: string, cb: (err: unknown, result: [string[], string]) => void) => {
    if (!this.editorMode) return callback.call(this, line, cb);
    callback.call(this, line, (error, result) => {
      if (error || !result?.[0]?.length) return cb(error, result);
      const [items, prefix] = result;
      const matches = items.filter(Boolean);
      let common = matches[0] ?? "";
      for (const item of matches) {
        let i = 0;
        while (i < common.length && common[i] === item[i]) i++;
        common = common.slice(0, i);
      }
      cb(null, [[common], prefix]);
    });
  };
};

REPLServer.prototype.defineCommand = function defineCommand(keyword: string, cmd: ReplCommand | ReplCommand["action"]) {
  const entry = typeof cmd === "function" ? { action: cmd } : cmd;
  if (!entry || typeof entry.action !== "function") {
    throw new TypeError('The "cmd" argument must be a function or object with action');
  }
  this.commands[keyword] = entry;
};

export function start(options?: string | ReplOptions, ...args: any[]) {
  const server = new (REPLServer as any)(options, ...args);
  if (typeof options === "object" && (options as any)?.[Symbol.for("lexe.repl.standalone")]) {
    (repl as any).repl = server;
  }
  return server;
}

const repl = {
  start,
  writer,
  REPLServer,
  REPL_MODE_SLOPPY,
  REPL_MODE_STRICT,
  Recoverable,
};
Object.defineProperties(repl, {
  builtinModules: builtins("builtinModules", "DEP0191"),
  _builtinLibs: builtins("_builtinLibs", "DEP0142"),
});
export default repl;
