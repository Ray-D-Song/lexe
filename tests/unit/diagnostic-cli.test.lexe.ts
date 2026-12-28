import { spawnSync } from "node:child_process";
import { appendFileSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

function workspace(test: (run: (...args: string[]) => string, cwd: string) => void) {
  const cwd = mkdtempSync(join(tmpdir(), "lexe-diagnostics-"));
  try {
    test((...args) => {
      const child = spawnSync(process.execPath, args, { cwd, encoding: "utf8" });
      if (child.status !== 0) throw new Error(child.stderr);
      return child.stdout;
    }, cwd);
  } finally {
    rmSync(cwd, { force: true, recursive: true });
  }
}

it("keeps the throw site separate from the original stack, even across eval and events", () => {
  workspace((_, cwd) => {
    const fatal = (source: string, ...flags: string[]) => {
      writeFileSync(join(cwd, "entry.cjs"), source);
      const child = spawnSync(process.execPath, [...flags, "entry.cjs"], { cwd, encoding: "utf8" });
      expect(child.status).toBe(1);
      return child.stderr.replace(/\r\n/g, "\n");
    };
    const source = 'const reason = new Error("left\\0right");\nfunction raise() { throw reason; }\nraise();';
    const output = fatal(source, "--no-extra-info-on-fatal-exception");
    expect(output).toContain("entry.cjs:2\nfunction raise() { throw reason; }\n                   ^\n");
    expect(output).toMatch(/Error: left\0right\n    at Object\.<anonymous> \(.*entry\.cjs:1:16\)/);
    expect(output).not.toContain("Node.js v");

    const nested = fatal('eval("const runner = () => { throw new Error(42) }; runner()")');
    expect(nested).toContain("<anonymous_script>:1\nconst runner = () =>");
    expect(nested).toMatch(/at runner \(eval at <anonymous> \(.*entry\.cjs:1:1\), <anonymous>:1:30\)/);
    const event = fatal('const e = new Error("boom");\nnew (require("events").EventEmitter)().emit("error", Object.freeze(e));');
    expect(event).toMatch(/at Object\.<anonymous> \(.*entry\.cjs:1:11\)/);
    expect(event).toMatch(/Emitted 'error' event[\s\S]*entry\.cjs:2:/);

    const syntax = fatal('new (require("vm").Script)("const bad = ;", { filename: "inline.js", lineOffset: 2 })');
    expect(syntax).toContain("inline.js:3\nconst bad = ;\n            ^\n\nSyntaxError: Unexpected token ';'");
    expect(syntax).toMatch(/at new Script \(node:vm:/);
  });
});

it("uses embedded original source and mapped coordinates for an uncaught error", () => {
  workspace((_, cwd) => {
    const map = {
      version: 3, sources: ["original.ts"], sourcesContent: ["\n  throw new Error('original');"],
      names: [], mappings: "AACE",
    };
    writeFileSync(join(cwd, "out.cjs"), 'throw new Error("bad");\n//# sourceMappingURL=data:application/json;base64,' +
      Buffer.from(JSON.stringify(map)).toString("base64"));
    const child = spawnSync(process.execPath, ["--enable-source-maps", "out.cjs"], { cwd, encoding: "utf8" });
    expect(child.status).toBe(1);
    expect(child.stderr.replace(/\r\n/g, "\n")).toContain("original.ts:2\n  throw new Error('original');\n  ^");
    expect(child.stderr).toMatch(/Error: bad[\s\S]*original\.ts:2:3/);
  });
});

it("preserves async parents and ESM display URLs on a compile cache hit", () => {
  workspace((_, cwd) => {
    writeFileSync(join(cwd, "entry.mjs"), [
      'async function fail() { await 0; throw new Error("boom"); }',
      'async function start() { await Promise.all([1, fail()]); }',
      'try { await start(); } catch (e) { console.log(e.stack); }',
    ].join("\n"));
    const cache = join(cwd, "cache");
    const trace = () => {
      const result = spawnSync(process.execPath, ["entry.mjs"], {
        cwd, encoding: "utf8", env: { ...process.env, NODE_COMPILE_CACHE: cache, NODE_DISABLE_COMPILE_CACHE: "" },
      });
      if (result.status !== 0) throw new Error(result.stderr);
      return result.stdout.trim().split(/\r?\n/);
    };
    const cold = trace();
    expect(cold[1]).toMatch(/at fail \(file:.*entry\.mjs:1:40\)/);
    expect(cold[2]).toBe("    at async Promise.all (index 1)");
    expect(cold[3]).toMatch(/at async start \(file:.*entry\.mjs:2:26\)/);
    expect(cold[4]).toMatch(/at async file:.*entry\.mjs:3:7$/);
    expect(readdirSync(cache).length).toBeGreaterThan(0);
    expect(trace()).toEqual(cold);
  });
});

it("samples executing functions in a separate log for each isolate", () => {
  workspace((run, cwd) => {
    run(
      "--prof",
      "-e",
      `
      const { Worker } = require("worker_threads");
      function spin() {
        const start = Date.now();
        while (Date.now() - start < 80) {}
      }
      new Worker("(" + spin + ")()", { eval: true });
      spin();
    `
    );
    const logs = readdirSync(cwd).filter((name) => name.endsWith(".log"));
    expect(logs.length).toBe(2);
    const profiles = logs.map((name) => JSON.parse(run("--prof-process", "--preprocess", name)));
    expect(new Set(profiles.map((p) => p.thread)).size).toBe(2);
    for (const profile of profiles) {
      expect(profile.ticks.some((t: { name: string }) => t.name === "spin")).toBe(true);
    }
  });
});

it("restores the matching Lexe bootstrap and rejects modified bytecode before executing JS", () => {
  workspace((run, cwd) => {
    run("--build-snapshot", "node:generate_default_snapshot");
    const args = ["--random_seed=42", "-p", "Math.random()"];
    expect(run("--snapshot-blob=snapshot.blob", ...args)).toBe(run("--no-node-snapshot", ...args));
    appendFileSync(join(cwd, "snapshot.blob"), "x");
    const bad = spawnSync(process.execPath, ["--snapshot-blob=snapshot.blob", "-p", "42"], { cwd, encoding: "utf8" });
    expect(bad.status).not.toBe(0);
    expect(bad.stderr).toContain("does not match");
    expect(bad.stdout).toBe("");
  });
});

it("restores a compiled startup program without rerunning its builder", () => {
  workspace((run, cwd) => {
    const entry = join(cwd, "build.js");
    const blob = "--snapshot-blob=state.blob";
    writeFileSync(entry, `
      const fs = require("fs");
      const api = require("node:v8").startupSnapshot;
      fs.appendFileSync("log", "build");
      let count = 0;
      const get = () => count;
      class State {
        increment() { count++; }
      }
      const state = new State();
      state.self = state;
      const bytes = new Uint8Array([1, 2]);
      state.map = new Map([["view", bytes.subarray(1)]]);
      api.addSerializeCallback(obj => { obj.increment(); bytes[1] = 42; }, state);
      api.addDeserializeCallback(obj => obj.increment(), state);
      api.setDeserializeMainFunction(obj => {
        obj.increment();
        console.log(JSON.stringify([
          api.isBuildingSnapshot(), process.argv[1], obj.self === obj,
          obj instanceof State, obj.map.get("view").buffer === bytes.buffer, bytes[1], get()
        ]));
      }, state);
    `);
    run("--build-snapshot", blob, entry);
    rmSync(entry);
    for (const name of ["first", "second"]) {
      expect(JSON.parse(run(blob, name))).toEqual([false, name, true, true, true, 42, 3]);
    }
    expect(readFileSync(join(cwd, "log"), "utf8")).toBe("build");
    appendFileSync(join(cwd, "state.blob"), "invalid");
    const bad = spawnSync(process.execPath, [blob, "third"], { cwd, encoding: "utf8" });
    expect(bad.status).toBe(1);
    expect(bad.stdout).toBe("");
  });
});

it("leaves the previous snapshot intact if serialization fails", () => {
  workspace((run, cwd) => {
    const entry = join(cwd, "entry.js");
    writeFileSync(entry, 'require("fs").marker = 42;');
    run("--build-snapshot", entry);
    writeFileSync(entry, `require("v8").startupSnapshot.addSerializeCallback(() => { throw Error("abort build"); });`);
    const bad = spawnSync(process.execPath, ["--build-snapshot", entry], { cwd, encoding: "utf8" });
    expect(bad.status).toBe(1);
    expect(bad.stderr).toContain("abort build");
    expect(run("--snapshot-blob=snapshot.blob", "-p", 'require("fs").marker').trim()).toBe("42");
  });
});

it("warns once on instantiation for an uncoerced asm.js integer result", () => {
  workspace((run) => {
    const result = run("--no-warnings", "-e", `
      const warnings = [];
      process.on("warning", w => warnings.push([w.name, w.message]));
      function integer() {
        "use asm";
        function sum(a,b) { a=a|0; b=b|0; return a+b; }
        return sum;
      }
      function valid() {
        "use asm";
        function sum(a,b) { a=a|0; b=b|0; return (a+b)|0; }
        function double(x) { x=+x; return x+x; }
        return {sum:sum, double:double};
      }
      function unused() {
        "use asm";
        function sub(x) { x=x|0; return x-1; }
        return sub;
      }
      const values = [valid().sum(1, 2), valid().double(2.5), integer()(3, 4), integer()(4, 5)];
      setImmediate(() => console.log(JSON.stringify({ values, warnings })));
    `);
    expect(JSON.parse(result)).toEqual({
      values: [3, 5, 7, 9],
      warnings: [["V8", "[eval]:6 Invalid asm.js: Invalid return type"]],
    });
  });
});
