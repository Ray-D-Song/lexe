import os from "node:os";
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
    expect(Module.builtinModules).toContain("repl");

    expect(writer(123)).toBe("123");
    expect(writer.options.depth).toBe(2);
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
      expect(r.history).toEqual(["prev2", "prev1"]);
      r.close();
    } finally {
      try {
        fs.unlinkSync(histFile);
      } catch {}
    }
  });
});
