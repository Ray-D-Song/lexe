import os from "node:os";
import { spawnSync } from "node:child_process";
import path from "node:path";
import fs from "node:fs";
import repl, {
  REPLServer,
  REPL_MODE_SLOPPY,
  REPL_MODE_STRICT,
  Recoverable,
  start,
  writer,
} from "node:repl";
import { Interface } from "node:readline";
import { PassThrough } from "node:stream";
import Module from "node:module";

declare module "node:repl" {
  interface REPLServer {
    history: string[];
    complete(line: string, callback: (error: Error | null, pair: [string[], string]) => void): void;
  }
}

describe("node:repl parity", () => {
  it("exports all Node.js repl top-level members in both ESM and CJS", () => {
    const cjs = require("node:repl");
    const legacy = require("repl");
    expect(cjs).toBe(legacy);
    expect(start).toBe(cjs.start);
    expect(writer).toBe(cjs.writer);
    expect(REPLServer).toBe(cjs.REPLServer);
    expect(REPL_MODE_SLOPPY).toBe(cjs.REPL_MODE_SLOPPY);
    expect(REPL_MODE_STRICT).toBe(cjs.REPL_MODE_STRICT);
    expect(Recoverable).toBe(cjs.Recoverable);
    expect(repl.builtinModules).toBe(cjs._builtinLibs);
    expect(repl.builtinModules).toContain("repl");
    const previous = cjs.builtinModules;
    try {
      cjs.builtinModules = ["os"];
      expect(cjs._builtinLibs).toEqual(["os"]);
    } finally {
      cjs._builtinLibs = previous;
    }
    expect(Module.builtinModules).toContain("repl");

    expect(writer(123)).toBe("123");
    expect(writer.options.depth).toBe(2);
    const options = require("node:util").inspect.defaultOptions;
    const original = options.colors;
    const input = new PassThrough();
    const colored = start({ input, output: new PassThrough(), useColors: true });
    try {
      expect(colored.writer.options.colors).toBe(true);
      expect(options.colors).toBe(original);
    } finally {
      colored.close();
      writer.options.colors = original;
    }
    const rec = new (Recoverable as any)(new SyntaxError("eof"));
    expect(rec instanceof Error).toBe(true);
    expect(rec instanceof SyntaxError).toBe(true);
  });

  it("evaluates expressions, multiline Recoverable inputs, dot commands, and emits exit", async () => {
    const input = new PassThrough();
    const output = new PassThrough();
    const chunks: string[] = [];
    output.on("data", (d: Buffer | string) => chunks.push(d.toString()));

    const r = start({
      prompt: "test> ",
      input,
      output,
      terminal: false,
    });

    expect(r instanceof REPLServer).toBe(true);
    expect(r instanceof Interface).toBe(true);

    r.defineCommand("ping", {
      help: "Ping test",
      action(arg: string) {
        this.output.write(`pong:${arg}\n`);
      },
    });

    const exited = new Promise<void>((resolve) => r.on("exit", resolve));

    input.write("1 + 2\n");
    input.write("10 + _\n");
    input.write("function add(a, b) {\n");
    input.write("  return a + b;\n");
    input.write("}\n");
    input.write("add(10, 3)\n");
    input.write(".ping hi\n");
    input.write(".clear\n");
    input.write("typeof add\n");
    input.write(".exit\n");

    await exited;
    const text = chunks.join("");
    expect(text).toContain("3\n");
    expect(text).toContain("13\n");
    expect(text).toContain("pong:hi\n");
    expect(text).toContain("Clearing context...\n");
    expect(text).toContain("'undefined'\n");
  });

  it("supports complete() and setupHistory()", async () => {
    const input = new PassThrough();
    const output = new PassThrough();
    const r = new (REPLServer as any)({ input, output, terminal: false });
    r.context.myCustomVar = 42;

    const [completions, filter] = await new Promise<[string[], string]>((resolve) => {
      r.complete("myCus", (_err: unknown, res: [string[], string]) => resolve(res));
    });
    expect(filter).toBe("myCus");
    expect(completions).toContain("myCustomVar");

    const histFile = path.join(os.tmpdir(), `lexe-repl-hist-${Date.now()}-${Math.random()}.txt`);
    fs.writeFileSync(histFile, "prev1\nprev2\n");
    try {
      await new Promise<void>((resolve, reject) => {
        r.setupHistory(histFile, (err: Error | null) => (err ? reject(err) : resolve()));
      });
      expect(r.history).toEqual(["prev1", "prev2", ""]);
      r.close();
    } finally {
      try {
        fs.unlinkSync(histFile);
      } catch {}
    }
  });

  it("routes the legacy duplex stream and keeps readline history working", () => {
    const stream = new PassThrough();
    const written: string[] = [];
    stream.write = ((chunk: unknown) => { written.push(String(chunk)); return true; }) as any;
    let calls = 0;
    const r = (start as any)("", stream, (code: string, _ctx: any, _file: string, cb: Function) => {
      if (++calls === 1) cb(new (Recoverable as any)(new SyntaxError("continue")));
      else cb(null, code.trim());
    });
    try {
      stream.emit("data", Buffer.from("first\nsecond\n"));
      expect(calls).toBe(2);
      expect(written).toContain("| ");
      expect(written.join("")).toContain("'first\\nsecond'");
    } finally { r.close(); }
  });

  it("completes computed properties without invoking accessors", () => {
    const input = new PassThrough(), output = new PassThrough();
    const r = start({ input, output, terminal: false, prompt: "" });
    try {
      r.write("const key = 'value'; const obj = {\n");
      r.write("  value: 1, nested: {}\n");
      r.write("};\n");
      const responses: [string[], string][] = [];
      let reads = 0;
      Object.defineProperty(r.context, "sideEffect", { get() { reads++; return {}; } });
      for (const line of ['obj[key].tofi', 'obj["nested"].toStr', 'sideEffect.na']) {
        r.complete(line, (error, pair) => {
          expect(error).toBe(null);
          responses.push(pair);
        });
      }
      expect(responses).toEqual([
        [['obj[key].toFixed'], 'obj[key].tofi'],
        [['obj["nested"].toString'], 'obj["nested"].toStr'],
        [[], 'sideEffect.na'],
      ]);
      expect(reads).toBe(0);
    } finally { r.close(); }
  });

  it("loads the configured history limit and saves the latest command on close", async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-repl-"));
    const filePath = path.join(dir, "history");
    fs.writeFileSync(filePath, "first\nsecond\n");
    const input = new PassThrough();
    const r = start({ input, output: new PassThrough(), terminal: true, useColors: false });
    try {
      await new Promise<void>((resolve, reject) => r.setupHistory({
        size: 1, filePath, onHistoryFileLoaded: (err: Error | null) => err ? reject(err) : resolve(),
      }));
      expect(r.history).toEqual(["first"]);
      input.write("1 + 1\n");
      r.close();
      expect(fs.readFileSync(filePath, "utf8")).toBe("1 + 1");
    } finally {
      r.close();
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

});

it("completes optional chains, keeps incomplete function parameters local and defers exit", async () => {
  const input = new PassThrough();
  const server = start({ input, output: new PassThrough(), terminal: false, prompt: "" });
  const complete = (line: string) => new Promise((resolve, reject) => server.complete(line,
    (error: Error | null, value: unknown) => error ? reject(error) : resolve(value)));
  try {
    expect(await complete("require('node:timers/")).toEqual([["node:timers/promises"], "node:timers/"]);
    expect(await complete('import("node:fs/')).toEqual([["node:fs/promises"], "node:fs/"]);
    expect(await complete("const log = console?.lo")).toEqual([["console?.log"], "console?.lo"]);
    input.write("function demo(\narg) {\nvar nested = {key: 1};\n}\n");
    expect(await complete("nested.k")).toEqual([[], "nested.k"]);
    input.write(".exit\n");
    await new Promise(resolve => server.once("exit", resolve));
  } finally {
    server.close();
  }
  const custom = start({
    input: new PassThrough(), output: new PassThrough(), terminal: false,
    completer: (line: string) => [["custom"], line] as [string[], string],
  });
  try {
    custom.complete("c", (error, value) => {
      expect(error).toBe(null);
      expect(value).toEqual([["custom"], "c"]);
    });
  } finally {
    custom.close();
  }
});

if (!["win32", "aix", "sunos"].includes(process.platform)) {
  it("starts an interactive session and resolves builtins after its working directory was removed", () => {
    // Keep the deleted cwd local to a disposable process.
    const child = spawnSync(process.execPath, ["-e", `
      const fs = require("node:fs");
      const dir = fs.mkdtempSync(require("node:path").join(require("node:os").tmpdir(), "lexe-repl-"));
      process.chdir(dir);
      fs.rmdirSync(dir);
      const session = require("node:child_process").spawnSync(process.execPath, ["--interactive"], {
        input: 'const p = require("node:path");\\nprocess.exit(p.sep === "/" ? 42 : 1);\\n',
        encoding: "utf8", timeout: 4000
      });
      if (session.error) throw session.error;
      process.stderr.write(session.stderr);
      process.exit(session.status ?? 1);
    `], { encoding: "utf8", timeout: 6000 });
    expect(child.stderr).toBe("");
    expect(child.status).toBe(42);
  });
}

it("keeps session captures across host matches and resets recoverable input", () => {
  const child = spawnSync(process.execPath, ["-e", `
    const assert = require("node:assert/strict");
    const { PassThrough } = require("node:stream");
    const input = new PassThrough();
    const output = new PassThrough();
    let text = "";
    output.on("data", chunk => { text += chunk; });
    const r = require("node:repl").start({ input, output, useGlobal: true, terminal: false, prompt: "" });
    /(host)/.test("host");
    r.write('/(cat)(dog)/.test("catdog")\\n');
    assert.equal(RegExp.$1, "host");
    /(another)/.test("another");
    r.write("RegExp.$2\\n");
    assert.equal(RegExp.$1, "another");
    r.write("function unfinished() {\\n.break\\n");
    r.write("eval('function bad() {')\\n1 + 2\\n");
    assert.match(text, /^true\\n'dog'\\n\\| Uncaught SyntaxError: [^\\n]+\\n3\\n$/);
    r.close();
  `], { encoding: "utf8", timeout: 5000 });
  expect(child.stderr).toBe("");
  expect(child.status).toBe(0);
});

it("hides the top-level REPL frame without swallowing the next result", () => {
  const output = new PassThrough();
  let text = "";
  output.on("data", chunk => { text += chunk; });
  const r = start({ input: new PassThrough(), output, terminal: false, prompt: "" });
  try {
    r.write("throw new Error('first')\nthrow { second: true }\n");
    expect(text).toBe("Uncaught Error: first\nUncaught { second: true }\n");
    r.write("function userCode() { throw new Error('inner') }; userCode()\n");
    expect(text).toContain("at userCode (");
    r.write("(() => {throw new Error('anonymous')})()\n");
    expect(text).toMatch(/Uncaught Error: anonymous\n    at REPL\d+:\d+:\d+/);
  } finally {
    r.close();
  }
});

it("prints a failed module's syntax line and ignores a forged stack location", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-repl-module-"));
  const file = path.join(dir, "bad.cjs");
  const output = new PassThrough();
  let text = "";
  output.on("data", chunk => { text += chunk; });
  const session = start({ input: new PassThrough(), output, terminal: false, prompt: "" });
  try {
    fs.writeFileSync(file, "var first second;\n");
    session.write("require(" + JSON.stringify(file) + ")\n");
    expect(text).toContain("var first second;");
    text = "";
    session.write("throw Object.assign(new SyntaxError('fake'), {stack:" +
      JSON.stringify("    at " + file + ":1:1") + "})\n");
    expect(text).toContain("SyntaxError: fake");
    expect(text).not.toContain("var first second;");
  } finally {
    session.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

it("only switches off implicit result assignment in the active context", () => {
  const input = new PassThrough();
  const output = new PassThrough();
  let text = "";
  output.on("data", chunk => { text += chunk; });
  const r = start({ input, output, terminal: false, prompt: "", replMode: REPL_MODE_STRICT });
  try {
    input.write("let x = 4\n_ = x\n5\n_\n.clear\n7\n_\n");
    expect(text).toBe("undefined\nExpression assignment to _ now disabled.\n4\n5\n4\nClearing context...\n7\n7\n");
  } finally {
    r.close();
  }
});
