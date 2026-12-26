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
