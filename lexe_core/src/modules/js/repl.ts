// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
import fs from "node:fs";
import Module from "node:module";
import { Interface } from "node:readline";
import util from "node:util";
import vm from "node:vm";

export const builtinModules: string[] = Module.builtinModules.filter(
  (m: string) => !m.startsWith("node:") && !m.startsWith("_")
);
export const _builtinLibs = builtinModules;

export const REPL_MODE_SLOPPY = Symbol("repl-sloppy");
export const REPL_MODE_STRICT = Symbol("repl-strict");

export function Recoverable(this: any, err: unknown) {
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
}

export interface ReplCommand {
  help?: string;
  action: (this: any, text: string) => void;
}

function isRecoverableError(error: unknown): boolean {
  if (!(error instanceof SyntaxError)) return false;
  const msg = String((error as SyntaxError).message ?? "");
  return (
    msg.includes("Unexpected end of input") ||
    msg.includes("unexpected end of") ||
    msg.includes("unexpected token in expression: ''") ||
    /expecting\s+['")}\]`'"]/i.test(msg) ||
    msg.includes("unterminated") ||
    /Unexpected token\s*$/i.test(msg)
  );
}

function tryEvalCode(
  code: string,
  context: Record<string, any>,
  filename: string,
  useGlobal: boolean,
  strict: boolean
): unknown {
  const prefix = strict ? '"use strict";\n' : "";
  const trimmed = code.trim();
  const run = (src: string) =>
    useGlobal
      ? vm.runInThisContext(src, { filename })
      : vm.runInContext(src, context, { filename });

  if (trimmed.startsWith("{") && !trimmed.startsWith("{\"use strict\"")) {
    try {
      return run(`${prefix}(${code})`);
    } catch (wrappedErr) {
      if (isRecoverableError(wrappedErr)) {
        throw new (Recoverable as any)(wrappedErr);
      }
      if (!(wrappedErr instanceof SyntaxError)) {
        throw wrappedErr;
      }
    }
  }
  return run(`${prefix}${code}`);
}

const DOT_COMMAND_RE = /^\s*\.([^\d\s.][^\s]*)(?:\s+(.*))?$/;
const MEMBER_CHAIN_RE = /([a-zA-Z_$][\w$]*(?:\.[a-zA-Z_$][\w$]*)*)\.([a-zA-Z_$][\w$]*)?$/;
const IDENTIFIER_TAIL_RE = /([a-zA-Z_$][\w$]*)$/;

export function REPLServer(
  this: any,
  options?: string | ReplOptions,
  outputArg?: any,
  evalArg?: ReplOptions["eval"],
  useGlobalArg?: boolean,
  ignoreUndefinedArg?: boolean,
  replModeArg?: symbol
) {
  if (!(this instanceof REPLServer)) {
    return new (REPLServer as any)(
      options,
      outputArg,
      evalArg,
      useGlobalArg,
      ignoreUndefinedArg,
      replModeArg
    );
  }

  let opts: ReplOptions;
  if (typeof options === "string") {
    opts = {
      prompt: options,
      output: outputArg,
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

  const input = opts.input ?? process.stdin;
  const output = opts.output ?? process.stdout;
  const initialPrompt = opts.prompt ?? "> ";

  this.allowBlockingCompletions = false;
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
      : (line: string, cb: (err: unknown, res: [string[], string]) => void) =>
          this.complete(line, cb);

  Interface.call(this, {
    ...opts,
    input,
    output,
    prompt: initialPrompt,
    completer: customCompleter,
  });

  if (typeof opts.useColors === "boolean") {
    this.useColors = opts.useColors;
  } else {
    this.useColors = Boolean(
      this.terminal && this.output && typeof this.output.hasColors === "function" && this.output.hasColors()
    );
  }

  if (typeof opts.writer === "function") {
    this.writer = opts.writer;
  } else {
    const boundWriter = (obj: unknown) =>
      util.inspect(obj, { ...writer.options, colors: this.useColors });
    boundWriter.options = { ...writer.options, colors: this.useColors };
    this.writer = boundWriter;
  }

  if (typeof opts.eval === "function") {
    this.eval = opts.eval;
  } else {
    this.eval = (
      cmd: string,
      context: Record<string, any>,
      filename: string,
      cb: (err: unknown, result?: unknown) => void
    ) => {
      try {
        const res = tryEvalCode(
          cmd,
          context,
          filename,
          this.useGlobal,
          this.replMode === REPL_MODE_STRICT
        );
        cb(null, res);
      } catch (err) {
        if (err instanceof Recoverable || isRecoverableError(err)) {
          cb(err instanceof Recoverable ? err : new (Recoverable as any)(err));
        } else {
          cb(err);
        }
      }
    };
  }

  this.history = Array.isArray(this.history) ? this.history : [];
  this.historyIndex = typeof this.historyIndex === "number" ? this.historyIndex : -1;
  this.historyManager = { history: this.history };

  this.context = this.createContext();
  this._defineDefaultCommands();

  const finishEval = (err: unknown, ret: unknown, suppressPrompt = false) => {
    this._inEval = false;
    if (err && (err instanceof Recoverable || isRecoverableError(err))) {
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
      if (err instanceof Error && typeof (err as any).recoverable === "boolean") {
        // leave as-is
      }
      this.lastError = err;
      if (!this.underscoreErrAssigned && this.context) {
        this.context._error = err;
      }
      const errText = err instanceof Error ? err.stack || `${err.name}: ${err.message}` : String(err);
      this._writeOutput(`${errText}\n`);
    } else {
      this.last = ret;
      if (!this.underscoreAssigned && this.context) {
        this.context._ = ret;
      }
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

  this.on("line", (line: string) => {
    if (this._exited) return;

    if (this.editorMode) {
      if (line === "\x04") {
        const code = this._editorBuffer;
        this._editorBuffer = "";
        this.editorMode = false;
        this.setPrompt(this._originalPrompt);
        this.lines.push(code);
        this._pendingLine = code;
        this._inEval = true;
        this.eval(code, this.context, "REPL", (err: unknown, ret: unknown) =>
          finishEval(err, ret)
        );
        return;
      }
      this._editorBuffer += `${line}\n`;
      this.displayPrompt(true);
      return;
    }

    const match = DOT_COMMAND_RE.exec(line);
    if (match && this._bufferedCommand.length === 0) {
      const keyword = match[1];
      const rest = (match[2] ?? "").trim();
      const cmd = this.commands[keyword];
      if (cmd && typeof cmd.action === "function") {
        try {
          cmd.action.call(this, rest);
        } catch (err) {
          this._writeOutput(`${err instanceof Error ? err.message : String(err)}\n`);
        }
        if (!this._exited && keyword !== "exit") {
          this.displayPrompt();
        }
        return;
      }
      this._writeOutput("Invalid REPL keyword\n");
      this.displayPrompt();
      return;
    }

    if (line.trim() === "" && this._bufferedCommand.length === 0) {
      this.displayPrompt();
      return;
    }

    this.lines.push(line);
    const evalInput = `${this._bufferedCommand}${line}\n`;
    this._pendingLine = line;
    this._inEval = true;
    this.eval(evalInput, this.context, "REPL", (err: unknown, ret: unknown) =>
      finishEval(err, ret)
    );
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
      this.emit("exit");
    }
  });

  if (this.terminal) {
    this.displayPrompt();
  }
}

Object.setPrototypeOf(REPLServer.prototype, Interface.prototype);
Object.setPrototypeOf(REPLServer, Interface);

REPLServer.prototype._saveHistorySync = function _saveHistorySync() {
  if (!this._historyPath || !Array.isArray(this.history)) return;
  try {
    fs.writeFileSync(this._historyPath, `${this.history.join("\n")}\n`, "utf8");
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
      this._writeOutput("Clearing context...\n");
      this.clearBufferedCommand();
      this.resetContext();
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
      const names = Object.keys(this.commands).sort();
      for (const name of names) {
        const help = this.commands[name]?.help ?? "";
        this._writeOutput(`.${name}${help ? `  ${help}` : ""}\n`);
      }
    },
  });

  this.defineCommand("save", {
    help: "Save all evaluated commands in this REPL session to a file",
    action(this: any, file: string) {
      if (!file) {
        this._writeOutput("The \"file\" argument must be specified\n");
        return;
      }
      try {
        fs.writeFileSync(file, `${this.lines.join("\n")}\n`, "utf8");
        this._writeOutput(`Session saved to: ${file}\n`);
      } catch (err) {
        this._writeOutput(`Failed to save: ${err instanceof Error ? err.message : String(err)}\n`);
      }
    },
  });

  this.defineCommand("load", {
    help: "Load JS from a file into the REPL session",
    action(this: any, file: string) {
      if (!file) {
        this._writeOutput("The \"file\" argument must be specified\n");
        return;
      }
      try {
        const content = fs.readFileSync(file, "utf8");
        for (const line of content.split(/\r?\n/)) {
          this.write(`${line}\n`);
        }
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
  historyPath: string,
  cb?: (err: Error | null, repl?: any) => void
) {
  let err: Error | null = null;
  if (typeof historyPath !== "string" || !historyPath) {
    err = new TypeError("The \"path\" argument must be a non-empty string");
  } else {
    this._historyPath = historyPath;
    try {
      if (fs.existsSync(historyPath)) {
        const raw = fs.readFileSync(historyPath, "utf8");
        this.history = raw
          .split(/\r?\n/)
          .filter((l: string) => l.length > 0)
          .reverse();
      }
    } catch (e) {
      err = e instanceof Error ? e : new Error(String(e));
    }
  }
  if (typeof cb === "function") {
    queueMicrotask(() => cb(err, this));
  }
};

REPLServer.prototype.clearBufferedCommand = function clearBufferedCommand() {
  this._bufferedCommand = "";
};

REPLServer.prototype.close = function close() {
  if (!this._exited) {
    this._exited = true;
    this._saveHistorySync();
    Interface.prototype.close.call(this);
    this.emit("exit");
  } else {
    Interface.prototype.close.call(this);
  }
};

REPLServer.prototype.createContext = function createContext() {
  if (this.useGlobal) {
    return globalThis;
  }
  const ctx: Record<string, any> = vm.createContext();
  ctx.global = ctx;
  ctx.globalThis = ctx;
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
  const nextPrompt = this.editorMode
    ? ""
    : this._bufferedCommand.length > 0
      ? "... "
      : this._originalPrompt;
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
      .map((k) => `.${k}`);
    callback(null, [cmds, trimmed]);
    return;
  }

  const memberMatch = MEMBER_CHAIN_RE.exec(line);
  if (memberMatch) {
    const expr = memberMatch[1];
    const filter = memberMatch[2] ?? "";
    let target: any = this.context;
    for (const part of expr.split(".")) {
      if (target == null) break;
      target = target[part];
    }
    if (target != null && (typeof target === "object" || typeof target === "function")) {
      const seen = new Set<string>();
      let cur: any = target;
      while (cur && cur !== Object.prototype) {
        for (const key of Object.getOwnPropertyNames(cur)) {
          if (key.startsWith(filter)) seen.add(key);
        }
        cur = Object.getPrototypeOf(cur);
      }
      callback(null, [[...seen].sort(), filter]);
      return;
    }
  }

  const idMatch = IDENTIFIER_TAIL_RE.exec(line);
  const filter = idMatch ? idMatch[1] : "";
  const candidates = new Set<string>();
  const ctx = this.context ?? globalThis;
  for (const key of Object.getOwnPropertyNames(ctx)) {
    if (key.startsWith(filter)) candidates.add(key);
  }
  for (const key of Object.getOwnPropertyNames(globalThis)) {
    if (key.startsWith(filter)) candidates.add(key);
  }
  callback(null, [[...candidates].sort(), filter]);
};

REPLServer.prototype.completeOnEditorMode = function completeOnEditorMode(
  callback: (err: unknown, result: [string[], string]) => void
) {
  return (line: string, cb: (err: unknown, result: [string[], string]) => void) => {
    if (this.editorMode) {
      cb(null, [[], ""]);
      return;
    }
    callback.call(this, line, cb);
  };
};

REPLServer.prototype.defineCommand = function defineCommand(
  keyword: string,
  cmd: ReplCommand | ReplCommand["action"]
) {
  const entry = typeof cmd === "function" ? { action: cmd } : cmd;
  if (!entry || typeof entry.action !== "function") {
    throw new TypeError("The \"cmd\" argument must be a function or object with action");
  }
  this.commands[keyword] = entry;
};

export function start(options?: string | ReplOptions) {
  return new (REPLServer as any)(options);
}

export default {
  start,
  writer,
  REPLServer,
  REPL_MODE_SLOPPY,
  REPL_MODE_STRICT,
  Recoverable,
  builtinModules,
  _builtinLibs,
};
