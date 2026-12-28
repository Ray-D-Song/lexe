import assert from "node:assert";
import { isBuiltin } from "node:module";
import nodeTest, {
  __resetTestPlanForTests,
  assert as testAssert,
  mock,
  snapshot,
  only,
  skip,
  todo,
  after,
  afterEach,
  before,
  beforeEach,
  describe,
  it,
  run,
  suite,
  test,
} from "node:test";

it("exports node:test surface", () => {
  expect(typeof test).toBe("function");
  expect(typeof describe).toBe("function");
  expect(typeof suite).toBe("function");
  expect(typeof run).toBe("function");
  expect(test).toBe(it);
  expect(describe).toBe(suite);
  expect(typeof before).toBe("function");
  expect(typeof after).toBe("function");
  expect(typeof beforeEach).toBe("function");
  expect(typeof afterEach).toBe("function");
  expect(nodeTest).toBe(test);
  expect(Object.hasOwn(nodeTest, "TestContext")).toBe(false);
  expect(isBuiltin("test")).toBe(false);
  expect(isBuiltin("node:test")).toBe(true);
  expect([test.skip, test.only, test.todo]).toEqual([skip, only, todo]);
  expect(typeof mock.method).toBe("function");
  expect(typeof snapshot.setResolveSnapshotPath).toBe("function");
});

it("preserves mixed registration order and keeps async suites separate", async () => {
  __resetTestPlanForTests();
  const order: string[] = [];
  test("first", () => {
    order.push("first");
  });
  describe("outer", async (ctx) => {
    await new Promise<void>((resolve) => setImmediate(resolve));
    before(() => {
      order.push("before " + ctx.fullName);
    });
    test("inner", (t) => {
      order.push(t.fullName);
    });
    after(() => {
      order.push("after");
    });
  });
  test("last", () => {
    order.push("last");
  });
  const result = await run();
  expect(result.pass).toBe(3);
  expect(order).toEqual([
    "first",
    "before outer",
    "outer > inner",
    "after",
    "last",
  ]);
});

it("counts assertions and subtests, scopes mock methods and runs cleanup", async () => {
  __resetTestPlanForTests();
  const order: string[] = [];
  const obj = { read: () => "original" };
  let signal: AbortSignal;
  testAssert.register("isMock", (value) => assert.strictEqual(value, "mocked"));
  test("parent", async (t) => {
    signal = t.signal;
    t.plan(4);
    t.before(() => {
      order.push("before");
    });
    t.after(() => {
      order.push("after");
    });
    t.beforeEach((c) => {
      order.push("before " + c.name);
    });
    t.afterEach((c) => {
      order.push("after " + c.name);
    });
    const read = t.mock.method(obj, "read", () => "mocked");
    t.assert.isMock(obj.read());
    t.assert.strictEqual(read.mock.callCount(), 1);
    t.runOnly(true);
    await t.test("filtered", () => {
      throw Error("unexpected");
    });
    await t.test("child", { only: true }, (c) => {
      c.assert.strictEqual(c.fullName, "parent > child");
      order.push("child");
    });
    let attempts = 0;
    t.assert.strictEqual(
      await t.waitFor(
        () => {
          if (!attempts++) throw Error("try again");
          return "ready";
        },
        { interval: 1 }
      ),
      "ready"
    );
  });
  const result = await run();
  expect(result.fail).toBe(0);
  expect(result.pass).toBe(2);
  expect(order).toEqual([
    "before",
    "before child",
    "child",
    "after child",
    "after",
  ]);
  expect(signal!.aborted).toBe(true);
  expect(obj.read()).toBe("original");
});

it("run() executes describe/tests with hooks", async () => {
  __resetTestPlanForTests();
  const order: string[] = [];

  before(() => {
    order.push("before");
  });
  beforeEach(() => {
    order.push("beforeEach");
  });
  afterEach(() => {
    order.push("afterEach");
  });
  after(() => {
    order.push("after");
  });

  describe("math", () => {
    test("adds", () => {
      order.push("test");
      assert.equal(1 + 1, 2);
    });
    test.skip("skipped", () => {
      throw new Error("should not run");
    });
  });

  const result = await run();
  expect(result.fail).toBe(0);
  expect(result.pass).toBe(1);
  expect(result.skip).toBe(1);
  expect(order).toEqual(["before", "beforeEach", "test", "afterEach", "after"]);
});

it("top-level test() returns a promise that runs the test", async () => {
  __resetTestPlanForTests();
  let ran = false;
  await test("immediate", () => {
    ran = true;
  });
  expect(ran).toBe(true);
});

it("supports async tests and done callbacks", async () => {
  __resetTestPlanForTests();
  describe("async", () => {
    test("promise", async () => {
      await Promise.resolve();
      assert.ok(true);
    });
    test("done callback", (_t, done) => {
      queueMicrotask(() => done());
    });
  });
  const result = await run();
  expect(result.fail).toBe(0);
  expect(result.pass).toBe(2);
});

it("marks node:test children and prevents a child runner from spawning a nested test tree", async () => {
  const fs = await import("node:fs");
  const { join } = await import("node:path");
  const { tmpdir } = await import("node:os");
  const dir = fs.mkdtempSync(join(tmpdir(), "lexe-test-context-"));
  try {
    const entry = join(dir, "entry.cjs");
    const nested = join(dir, "nested.cjs");
    const marker = join(dir, "unexpected");
    fs.writeFileSync(nested, `require("node:fs").writeFileSync(${JSON.stringify(marker)}, "ran")`);
    fs.writeFileSync(entry, `
      const { run, test } = require("node:test");
      const assert = require("node:assert/strict");
      test("child context", async () => {
        assert.equal(process.env.NODE_TEST_CONTEXT, "child-v8");
        for await (const event of run({ files: [${JSON.stringify(nested)}] })) {
          assert.notEqual(event.type, "test:pass");
        }
      });
      test("skip precedes todo", { skip: true, todo: true }, () => assert.fail());
    `);
    const passes = [];
    for await (const event of run({ files: [entry] })) {
      if (event.type === "test:fail") throw event.data.details.error;
      if (event.type === "test:pass") {
        passes.push([event.data.name, event.data.skip, event.data.todo]);
      }
    }
    expect(passes).toEqual([
      ["child context", undefined, undefined],
      ["skip precedes todo", true, undefined],
    ]);
    expect(fs.existsSync(marker)).toBe(false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

it("restores mocked properties and virtual time after a test", async () => {
  __resetTestPlanForTests();
  const original = Date;
  const object = { x: 1 };
  test("clock", async (t: nodeTest.TestContext) => {
    const timers = await import("node:timers/promises");
    const prop = t.mock.property(object, "x", 2);
    prop.mock.mockImplementationOnce(3);
    t.assert.equal(object.x, 3);
    t.assert.equal(object.x, 2);
    t.mock.timers.enable({ now: 100 } as nodeTest.MockTimersOptions);
    const wait = timers.scheduler.wait(20);
    const marks: number[] = [];
    setTimeout(() => marks.push(Date.now()), 12);
    t.mock.timers.tick(12);
    t.mock.timers.tick(8);
    await wait;
    t.assert.deepStrictEqual(marks, [112]);
    t.assert.equal(Date.now(), 120);
  });
  expect(await run()).toMatchObject({ fail: 0 });
  expect(Date).toBe(original);
  expect(object.x).toBe(1);
});

it("preserves scalar error fields when reporting child test failures", async () => {
  const fs = require("node:fs");
  const { join } = require("node:path");
  const dir = fs.mkdtempSync(join(require("node:os").tmpdir(), "lexe-error-fields-"));
  try {
    const file = join(dir, "diagnostics.cjs");
    fs.writeFileSync(file, `
      require("node:test")("denied", () => {
        const error = Object.assign(Error("access denied"), {
          code: "ERR_ACCESS_DENIED", permission: "WorkerThreads", resource: ""
        });
        error.self = error;
        Object.defineProperty(error, "sensitive", {
          enumerable: true, get() { throw Error("getter ran"); }
        });
        throw error;
      });
    `);
    const events = await run({ files: [file] }).toArray();
    const error = events.find(event => event.type === "test:fail").data.details.error;
    expect(error.code).toBe("ERR_TEST_FAILURE");
    expect(error.cause.code).toBe("ERR_ACCESS_DENIED");
    expect(error.cause.permission).toBe("WorkerThreads");
    expect(error.cause.resource).toBe("");
    const { dot } = await import("node:test/reporters");
    let report = "";
    for await (const chunk of dot(events)) report += chunk;
    expect(report).toContain("Error: access denied");
    expect(report).toContain("permission: 'WorkerThreads'");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

it("keeps dynamic test imports in their run scope and reports a single plan", async () => {
  const fs = await import("node:fs");
  const { join } = await import("node:path");
  const { tap } = await import("node:test/reporters");
  const dir = fs.mkdtempSync(join(require("node:os").tmpdir(), "lexe-run-"));
  const marker = join(dir, "order");
  try {
    fs.writeFileSync(join(dir, "hooks.ts"), `
      import * as fs from "node:fs";
      export function globalSetup(): void { fs.writeFileSync(${JSON.stringify(marker)}, "start"); }
      export function globalTeardown(): void { fs.appendFileSync(${JSON.stringify(marker)}, "end"); }
    `);
    fs.writeFileSync(join(dir, "scope.test.mjs"), `
      import { test, before } from "node:test";
      import { appendFileSync } from "node:fs";
      const record = value => appendFileSync(${JSON.stringify(marker)}, value);
      before(() => record("-before"));
      test("skipped", () => record("unexpected"));
      test("kept", () => record("-test-"));
    `);
    const options = {
      cwd: dir, globalSetupPath: "./hooks.ts", isolation: "none", testNamePatterns: /kept/,
    } as const;
    const output = await run(options).compose(tap).toArray();
    expect(output.join("")).toContain("ok 1 - kept\n");
    expect(output.join("")).toContain("# tests 1\n");
    expect(fs.readFileSync(marker, "utf8")).toBe("start-before-test-end");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

it("can mock a non-configurable getter inherited by a stream without modifying its prototype", () => {
  const prototype = Object.defineProperty({}, "destroyed", { get: () => false });
  const target = Object.create(prototype);
  const getter = mock.getter(target, "destroyed", () => true);
  expect(target.destroyed).toBe(true);
  expect(Object.create(prototype).destroyed).toBe(false);
  getter.mock.restore();
  expect(Object.getOwnPropertyDescriptor(target, "destroyed")).toEqual(Object.getOwnPropertyDescriptor(prototype, "destroyed"));
  expect(target.destroyed).toBe(false);
});

it("keeps one builtin instance across hooks, restores module mocks, and flushes all reporters before exit", () => {
  const fs = require("node:fs");
  const { join } = require("node:path");
  const { spawnSync } = require("node:child_process");
  const dir = fs.mkdtempSync(join(require("node:os").tmpdir(), "lexe-module-mock-"));
  try {
    fs.writeFileSync(join(dir, "dep.cjs"), "module.exports = { read() { return 1 } };");
    fs.writeFileSync(join(dir, "entry.mjs"), `
      import runner, { mock, test } from "node:test";
      import assert from "node:assert/strict";
      import { createRequire, registerHooks } from "node:module";
      const load = createRequire(import.meta.url);
      const source = load("./dep.cjs");
      test("mock", async () => {
        const read = () => 42;
        const context = mock.module("./dep.cjs", { cache: true, namedExports: { read, ["__proto__"]: "data" } });
        const copy = load("./dep.cjs");
        assert.equal(copy.read, read);
        assert.equal(copy.__proto__, "data");
        assert.equal(Object.getPrototypeOf(copy), Object.prototype);
        assert.equal((await import("./dep.cjs")).read, read);
        assert.equal((await import("node:test")).default, runner);
        context.restore();
        assert.equal(load("./dep.cjs"), source);
        const hooks = registerHooks({ resolve() { throw Error("user hook"); } });
        try { assert.equal(process.getBuiltinModule("node:test"), runner); }
        finally { hooks.deregister(); }
      });
    `);
    const result = spawnSync(process.execPath, [
      "--test", "--test-force-exit", "--no-warnings", "--experimental-test-module-mocks",
      "--test-reporter=tap", "--test-reporter-destination=stdout",
      "--test-reporter=junit", "--test-reporter-destination=report.xml", "entry.mjs",
    ], { cwd: dir, timeout: 5000, encoding: "utf8" });
    assert.strictEqual(result.status, 0, result.stdout + result.stderr);
    assert.match(result.stdout, /# pass 1/);
    assert.match(fs.readFileSync(join(dir, "report.xml"), "utf8"), /<!-- pass 1 -->[\s\S]*<\/testsuites>\s*$/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

it("runs isolated files in parallel, bounds suite concurrency and orders file results", () => {
  const fs = require("node:fs");
  const { join } = require("node:path");
  const { spawnSync } = require("node:child_process");
  const dir = fs.mkdtempSync(join(require("node:os").tmpdir(), "lexe-parallel-"));
  try {
    fs.writeFileSync(join(dir, "first.cjs"), `
      const { describe, it } = require("node:test");
      const assert = require("node:assert/strict");
      const { existsSync } = require("node:fs");
      describe("bounded", { concurrency: 2 }, () => {
        let running = 0;
        let release;
        const gate = new Promise(resolve => { release = resolve; });
        it("first visitor", async t => {
          running++;
          await gate;
          await t.waitFor(() => assert.ok(existsSync("marker")), { timeout: 3000, interval: 10 });
          running--;
        });
        it("second visitor", async () => {
          assert.equal(++running, 2);
          release();
          await new Promise(resolve => setImmediate(resolve));
          running--;
        });
        it("queued visitor", () => assert.ok(running < 2));
      });
    `);
    fs.writeFileSync(join(dir, "second.cjs"), `
      require("node:test").test("other file", () => require("node:fs").writeFileSync("marker", "ready"));
    `);
    const result = spawnSync(process.execPath, [
      "--test", "--test-reporter=tap", "--test-concurrency", "2", "--test-timeout=5000", "first.cjs", "second.cjs",
    ], { cwd: dir, timeout: 7000, encoding: "utf8" });
    assert.equal(result.status, 0, result.stdout + result.stderr);
    assert.match(result.stdout, /queued visitor[\s\S]*other file[\s\S]*# pass 4/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

it("counts each aborted file without executing queued files", async () => {
  const events = await run({
    files: ["absent-a.cjs", "absent-b.cjs"],
    concurrency: 1,
    signal: AbortSignal.abort(new Error("cancel test run")),
  }).toArray();
  const failures = events.filter(event => event.type === "test:fail");
  expect(failures.map(event => event.data.details.error.failureType)).toEqual(["testAborted", "testAborted"]);
});

it("runs shared preloads in the root suite and filters a sorted CLI shard", () => {
  const fs = require("node:fs");
  const { join } = require("node:path");
  const { spawnSync } = require("node:child_process");
  const dir = fs.mkdtempSync(join(require("node:os").tmpdir(), "lexe-test-files-"));
  try {
    fs.writeFileSync(join(dir, "setup.cjs"), `
      const { before, after } = require("node:test");
      before(() => { globalThis.ready = true; });
      after(() => { console.log("cleanup"); });
    `);
    for (const name of ["c", "a", "b"]) {
      fs.writeFileSync(join(dir, name + ".test.cjs"), `
        const { suite, test } = require("node:test");
        suite("suite-${name}", () => {
          test("include", t => t.assert.ok(globalThis.ready));
          test("exclude", () => { throw Error("unexpected"); });
        });
      `);
    }
    const result = spawnSync(process.execPath, [
      "--test", "--require", "./setup.cjs", "--test-isolation=none",
      "--test-shard=1/2", "--test-skip-pattern=/exclude/", "*.test.cjs",
    ], { cwd: dir, timeout: 5000, encoding: "utf8" });
    assert.strictEqual(result.status, 0, result.stderr + result.stdout);
    assert.match(result.stdout, /cleanup[\s\S]*▶ suite-a[\s\S]*▶ suite-c[\s\S]*pass 2/);
    assert.doesNotMatch(result.stdout, /suite-b|exclude/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

it("distinguishes deadline cancellation, todo and late failed assertions in standalone tests", () => {
  const { spawnSync } = require("node:child_process");
  const child = spawnSync(process.execPath, ["-e", `
    const test = require("node:test");
    let signal;
    test("pending", { timeout: 15 }, t => {
      signal = t.signal;
      return new Promise(() => {});
    }).finally(() => test("resumed", t => t.assert.ok(signal.aborted)));
    test("todo", { todo: "" }, () => { throw Error("expected"); });
    test("planned", t => {
      t.plan(1, { wait: 1000 });
      setImmediate(() => t.assert.fail("planned failure"));
    });
  `], { timeout: 5000, encoding: "utf8" });
  assert.strictEqual(child.status, 1, child.stderr + child.stdout);
  assert.match(child.stdout, /tests 4[\s\S]*pass 1[\s\S]*fail 1[\s\S]*cancelled 1[\s\S]*todo 1/);
  assert.match(child.stdout, /planned failure/);
});

it("lcov accepts object mode coverage events through a Transform", async () => {
  const reporters = require("node:test/reporters");
  const output = new reporters.lcov();
  output.end({
    type: "test:coverage",
    data: { summary: { files: [{
      path: "sample.js", lines: [{ line: 2, count: 3 }], totalLineCount: 1, coveredLineCount: 1,
    }] } },
  });
  let record = "";
  for await (const chunk of output) record += chunk;
  expect(record).toContain("SF:sample.js\nDA:2,3\nLF:1\nLH:1\nend_of_record");
});
