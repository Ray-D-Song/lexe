import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { spawnSync } from "node:child_process";

function run(source: string, code = 0, args: string[] = []) {
  const child = spawnSync(process.execPath, [...args, "-e", source], {
    timeout: 5000,
    encoding: "utf8",
  });
  assert.equal(child.status, code, child.stderr);
  return child;
}

it("inspects thrown objects without calling toString or printing primitive hints", () => {
  const source = "throw { toString() { throw this; } };";
  const { stderr } = run(source, 1);
  assert.equal(stderr, `[eval]:1\n${source}\n^\n\n{ toString: [Function: toString] }\n\nNode.js ${process.version}\n`);
});

it("preserves a throwing microtask's single hook pair and reports errors thrown at exit", () => {
  const child = run(`
    const hooks = require("node:async_hooks");
    const events = [];
    let task;
    hooks.createHook({
      init(id, name) { if (name === "Microtask") task = id; },
      before(id) { if (id === task) events.push("before"); },
      after(id) { if (id === task) events.push("after"); },
      destroy(id) { if (id === task) events.push("destroy"); },
    }).enable();
    process.on("uncaughtException", (error) => {
      events.push(error.message);
      if (error.message === "exit") console.log(events.join(","));
    });
    queueMicrotask(() => { throw Error("microtask"); });
    process.on("exit", () => { throw Error("exit"); });
  `);
  assert.equal(child.stdout.trim(), "before,after,microtask,destroy,exit");
});

it("dispatches callback failures to the correct domain and leaves the parent intact", () => {
  const child = run(`
    const { create } = require("node:domain");
    const { exists } = require("node:fs");
    const EventEmitter = require("node:events");
    const d = create();
    const calls = [];
    d.on("error", (error) => {
      if (process.domain === d || error.domain !== d) throw Error("wrong scope");
      calls.push(error.message);
    });
    d.run(() => {
      new EventEmitter().emit("error", Error("emit"));
      d.exit();
      d.intercept(() => { throw Error("unreachable"); })(Error("cb"));
      d.enter();
      process.nextTick(() => { throw Error("tick"); });
      exists(".", () => { throw Error("fs"); });
    });
    if (process.domain) throw Error("leaked scope");
    process.on("exit", () => console.log(calls.sort().join(",")));
  `);
  assert.equal(child.stdout.trim(), "cb,emit,fs,tick");
});

it("propagates the domain handler exception instead of the original error", () => {
  const child = run(
    `
    const d = require("domain").create();
    d.on("error", () => { throw Error("handler failed"); });
    d.run(() => process.nextTick(() => { throw Error("ignored"); }));
  `,
    7
  );
  assert.match(child.stderr, /handler failed/);
  assert.doesNotMatch(child.stderr, /Error: ignored/);
});

it("keeps native error messages writable, configurable and non-enumerable", () => {
  assert.equal(Object.hasOwn(new Error(), "message"), false);
  assert.throws(
    () => readFileSync("missing-" + process.pid),
    (err: any) => {
      const desc = Object.getOwnPropertyDescriptor(err, "message")!;
      return !!(desc && desc.value && !desc.enumerable && desc.writable && desc.configurable);
    }
  );
});

it("exposes explicit GC and async storage diagnostics only when requested", () => {
  const source = `
    gc();
    console.log(require("internal/async_context_frame").enabled);
  `;
  const flags = ["--expose-gc", "--expose-internals"];
  assert.equal(run(source, 0, flags).stdout.trim(), "true");
  assert.equal(run(source, 0, [...flags, "--no-async-context-frame"]).stdout.trim(), "false");
  assert.equal(run("console.log(typeof gc)").stdout.trim(), "undefined");
});

it("allows var and lexical declarations to shadow the CLI crypto binding", () => {
  const child = run(`
    console.log(typeof crypto.randomBytes, crypto === globalThis.crypto);
    var crypto = { value: 7 };
    { const crypto = 3; console.log(crypto); }
    console.log(crypto.value, typeof globalThis.crypto.getRandomValues);
  `);
  assert.equal(child.stdout.trim(), "function false\n3\n7 function");
});

it("delivers tick arguments and warnings after array prototype methods have changed", () => {
  const child = run(`
    const iterator = Array.prototype[Symbol.iterator];
    const includes = Array.prototype.includes;
    const pop = Array.prototype.pop;
    let warned = false;
    process.once("warning", () => { warned = true; });
    process.emitWarning("tick");
    process.nextTick((a, b) => {
      Array.prototype[Symbol.iterator] = iterator;
      Array.prototype.includes = includes;
      Array.prototype.pop = pop;
      console.log(a + b, warned);
    }, 2, 3);
    Array.prototype[Symbol.iterator] = Array.prototype.includes = Array.prototype.pop = undefined;
  `);
  assert.equal(child.stdout.trim(), "5 true");
});

it("keeps the domain of a VM promise's reaction local and recovers from a nested filesystem error", () => {
  const child = run(`
    const assert = require("node:assert/strict");
    const vm = require("node:vm");
    const fs = require("node:fs");
    process.setUncaughtExceptionCaptureCallback(() => process.exit(2));
    assert.throws(() => require("node:domain"), {code: "ERR_DOMAIN_CALLBACK_NOT_AVAILABLE"});
    process.setUncaughtExceptionCaptureCallback(null);
    const domain = require("node:domain");
    assert.throws(() => process.setUncaughtExceptionCaptureCallback(() => {}), {
      code: "ERR_DOMAIN_CANNOT_SET_UNCAUGHT_EXCEPTION_CAPTURE",
    });
    const d = domain.create();
    d.on("error", error => {
      assert.equal(error.domain, d);
      assert.equal(error.domainThrown, true);
      assert.equal(error.code, "ENOENT");
      assert.ok(error.errno < 0);
      assert.notEqual(process.domain, d);
      setImmediate(() => console.log("recovered", process.domain));
    });
    d.run(() => {
      const promise = vm.runInNewContext("async () => 42")();
      assert.equal(promise.domain, undefined);
      promise.then(() => {
        assert.equal(process.domain, d);
        fs.open("missing-" + process.pid + "/no-file", "r", err => { throw err; });
      });
    });
  `);
  assert.equal(child.stdout.trim(), "recovered null");
});

it("reports the right eval frame after stack becomes an accessor without executing it", () => {
  const child = run(
    `new Error("other");
throw Object.defineProperty(new Error("chosen"), "stack", {
  get() { console.log("getter"); throw Error("unsafe"); },
  set() { console.log("setter"); }
});`,
    1
  );
  assert.equal(child.stdout, "");
  assert.match(child.stderr, /^\[eval\]:2\nthrow Object\.defineProperty/);
  assert.match(child.stderr, /Error: chosen\n +at \[eval\]:2:29/);

  const longStack = run(
    `
    const error = new Error("custom");
    error.stack = "a".repeat(9000) + "b".repeat(9000);
    throw Object.defineProperty(error, "stack", { get() { throw Error("unsafe"); } });
  `,
    1
  );
  assert.ok(longStack.stderr.includes("a".repeat(9000) + "b".repeat(9000)));
});

it("selects the eval grammar before execution and never retries a throwing program", () => {
  assert.equal(run("const msg: string = 'ok'; console.log(msg)").stdout, "ok\n");
  const module = run("import { join } from 'node:path'; const parts: string[] = ['ok']; console.log(join(...parts));");
  assert.equal(module.stdout, "ok\n");
  const original = run("const a=1,b=2; console.log(a<b>(0)); throw new SyntaxError('stop')", 1);
  assert.equal(original.stdout, "true\n");
  assert.match(
    run("declare module F {}", 1, ["--input-type=module-typescript"]).stderr,
    /^\[eval\]:1\ndeclare module F \{\}\n {8}\^{8}\n\nSyntaxError \[ERR_UNSUPPORTED_TYPESCRIPT_SYNTAX\]/
  );
});

it("prints piped input without consuming flags or treating stdin as an eval argument", () => {
  const print = (args: string[], input: string) =>
    spawnSync(process.execPath, args, { input, encoding: "utf8", timeout: 5000 });
  const args = ["-p", "--use_strict", "-", "arg"];
  const child = print(args, "JSON.stringify([__filename,process.execArgv,process.argv.slice(1),typeof fs])");
  assert.equal(child.status, 0, child.stderr);
  assert.deepEqual(JSON.parse(child.stdout), ["[stdin]", args.slice(0, 2), ["-", "arg"], "undefined"]);
  assert.equal(print(["--print"], "").stdout, "undefined\n");
  assert.equal(print(["-p"], "const x: number = 6; x * 7").stdout, "42\n");
  assert.equal(print(["-p", "-e", "2 + 3"], "throw 1").stdout, "5\n");
  assert.equal(print(["-p", "-e", "-1"], "").status, 9);
  assert.equal(print(["-p", "\\-1"], "").stdout, "-1\n");
  const esm = print(["-p"], "export default 1");
  assert.equal(esm.status, 1);
  assert.match(esm.stderr, /ERR_EVAL_ESM_CANNOT_PRINT/);
});

it("reports worker IDs only on explicit traced exits and prints the final Promise state", () => {
  const child = run('new (require("node:worker_threads").Worker)("process.exit(0)", { eval: true })', 0, [
    "--trace-exit",
  ]);
  assert.equal(child.stderr.match(/WARNING: Exited/g)?.length, 1);
  assert.match(child.stderr, /\(node:\d+, thread:\d+\) WARNING: Exited the environment with code 0\n/);
  const printed = spawnSync(process.execPath, ["-p", "Promise.resolve().then(() => 42)"], { encoding: "utf8" });
  assert.equal(printed.status, 0, printed.stderr);
  assert.equal(printed.stdout, "Promise { 42 }\n");
});
