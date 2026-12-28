import { spawnCapture } from "./test-utils";

it("WeakRef keeps target alive through the current job (KeepDuringJob)", async () => {
  const ref = new WeakRef({ ok: 42 });
  expect(ref.deref()?.ok).toBe(42);
  await Promise.resolve();
  expect(ref.deref()?.ok).toBe(42);
  await new Promise((resolve) => setTimeout(resolve, 0));
  if (typeof (globalThis as { __gc?: () => void }).__gc === "function") {
    (globalThis as { __gc: () => void }).__gc();
  }
  expect(ref.deref()).toBe(undefined);
});

it("releases unregister tokens and unobserved timeout signals after a job", async () => {
  const run = await spawnCapture(process.execPath, ["--expose-gc", "-e", `
    const assert = require("node:assert/strict");
    const done = [];
    const registry = new FinalizationRegistry(value => done.push(value));
    const token = {};
    let target = {};
    const listener = () => {};
    function setup() {
      const self = {};
      registry.register(self, "self", self);
      const separate = {};
      registry.register(target, "separate", separate);
      registry.register({}, "removed", token);
      registry.register({}, "removed", token);
      assert.equal(registry.unregister(token), true);
      assert.equal(registry.unregister(token), false);
      const signal = AbortSignal.timeout(60000);
      signal.addEventListener("abort", listener);
      return [new WeakRef(separate), new WeakRef(signal)];
    }
    const [separate, signal] = setup();
    const check = attempt => {
      gc();
      if (done.length < 2 && attempt < 6) return setImmediate(() => check(attempt + 1));
      assert.deepEqual(done.sort(), ["self", "separate"]);
      assert.equal(registry.unregister(token), false);
      console.log("ok");
    };
    setImmediate(() => {
      gc();
      assert.equal(separate.deref(), undefined);
      assert.ok(target);
      target = null;
      signal.deref().removeEventListener("abort", listener);
      setImmediate(() => {
        gc();
        assert.equal(signal.deref(), undefined);
        setImmediate(() => check(0));
      });
    });
  `]);
  expect(run).toEqual({ code: 0, stdout: "ok\n", stderr: "" });
});

it("collects orphaned composite listeners after the current job and retains live timeouts", async () => {
  const run = await spawnCapture(process.execPath, ["--expose-gc", "-e", `
    const assert = require("node:assert/strict");
    function orphan() {
      const origin = new AbortController().signal;
      const inner = AbortSignal.any([origin]);
      const outer = AbortSignal.any([inner, origin]);
      outer.addEventListener("abort", () => assert.fail("orphan fired"));
      return [origin, inner, outer].map(s => new WeakRef(s));
    }
    const refs = orphan();
    let nextJob = false;
    const pending = gc({ execution: "async" });
    assert.ok(pending instanceof Promise);
    queueMicrotask(() => { nextJob = true; });
    pending.then(async () => {
      assert.ok(nextJob);
      for (let i = 0; i < 6 && refs.some(r => r.deref()); i++) {
        await gc({ execution: "async" });
      }
      assert.ok(refs.every(r => !r.deref()));
      const guard = setTimeout(() => assert.fail("lost timeout"), 2000);
      AbortSignal.any([AbortSignal.any([AbortSignal.timeout(30)])])
        .addEventListener("abort", ev => {
          assert.equal(ev.target.reason.name, "TimeoutError");
          clearTimeout(guard);
          console.log("ok");
        });
      await gc({ execution: "async" });
    });
  `]);
  expect(run).toEqual({ code: 0, stdout: "ok\n", stderr: "" });
});

it("inherits the process GC flag in workers even with an explicit empty execArgv", async () => {
  const run = await spawnCapture(process.execPath, ["--expose_gc", "-e", `
    const assert = require("node:assert/strict");
    const { Worker } = require("node:worker_threads");
    assert.throws(() => new Worker("", { eval: true, execArgv: ["--expose-gc"] }),
      { code: "ERR_WORKER_INVALID_EXEC_ARGV" });
    const worker = new Worker(
      'gc({ execution: "async" }).then(() => require("node:worker_threads").parentPort.postMessage("done"))',
      { eval: true, execArgv: [] });
    worker.on("message", message => console.log(message));
  `]);
  expect(run).toEqual({ code: 0, stdout: "done\n", stderr: "" });
});
