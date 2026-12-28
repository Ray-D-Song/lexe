import { Script, runInNewContext } from "node:vm";

describe("ECMAScript runtime boundaries", () => {
  it("keeps the last JSON source for duplicate keys on both record layouts", () => {
    for (const size of [0, 10]) {
      const keys = Array.from({ length: size }, (_, i) => '"' + i + '":0,').join("");
      let source;
      JSON.parse('{' + keys + '"a":1,"a":2,"a":1.00}', (key, value, context) => {
        if (key === "a") source = context.source;
        return value;
      });
      expect(source).toBe("1.00");
    }
  });

  it("distinguishes a nullish receiver from an invalid Reflect.set target", () => {
    for (const receiver of [null, undefined]) {
      let called = false;
      const target = { set prop(value) { called = this === receiver && value === 42; } };
      expect(Reflect.set(target, "other", 1, receiver)).toBe(false);
      expect(Reflect.set(target, "prop", 42, receiver)).toBe(true);
      expect(called).toBe(true);
      expect(() => Reflect.set(receiver as any, "prop", 42)).toThrow(TypeError);
    }
  });

  it("reads the super base between computed key evaluation and the assignment RHS", () => {
    const base = { set x(value: number) { written = value; } };
    let written = 0;
    const obj = {
      assign() {
        super[(Object.setPrototypeOf(obj, base), "x")] = (Object.setPrototypeOf(obj, null), 42);
      },
    };
    obj.assign();
    expect(written).toBe(42);
  });

  it("handles index coercion and detachment in typed array constructor order", () => {
    const buffer = new ArrayBuffer(8);
    const seen = [];
    const target = new Proxy(function () {}, {
      get() { seen.push("prototype"); return null; },
    });
    const offset = { valueOf() { seen.push("offset"); return 0; } };
    const length = { valueOf() { seen.push("length"); buffer.transfer(); return 1; } };
    const view = new Uint16Array(buffer);
    expect(() => Reflect.construct(Uint16Array, [buffer, offset, length], target)).toThrow(TypeError);
    expect(seen).toEqual(["prototype", "offset", "length"]);
    expect(Object.isFrozen(Object.freeze(view))).toBe(true);
    expect(() => new Uint16Array(buffer, 1)).toThrow(RangeError);
  });

  it("copies overlapping slice species forward without canonicalizing NaN bits", () => {
    const words = new Uint32Array([0x7fc00011, 0x7fc00022, 1, 2]);
    const floats = new Float32Array(words.buffer, 0, 3);
    Object.defineProperty(floats, "constructor", {
      value: { [Symbol.species]: function (n) { return new Float32Array(words.buffer, 4, n); } },
    });
    floats.slice();
    expect([...words]).toEqual(Array(4).fill(0x7fc00011));
  });

  it("exposes native syntax for language intrinsics and preserves application source", () => {
    for (const fn of [JSON.parse, String.prototype.localeCompare, Date.prototype.toLocaleString,
      Object.getOwnPropertyDescriptor(RegExp, "$&")!.get]) {
      expect(Function.prototype.toString.call(fn)).toMatch(/^function (?:\w+)?\(\)\s*\{\s*\[native code\]\s*\}$/);
    }
    expect(Function("return 123").toString()).toContain("return 123");
  });

  it("loads embedded bytecode and creates enumerable array elements", async () => {
    const array = await Array.fromAsync([Promise.resolve(1), 2]);
    expect(Object.keys(array)).toEqual(["0", "1"]);
    expect(array).toEqual([1, 2]);
    expect(Array.from((Iterator as any).zip([[1], [2]]))).toEqual([[1, 2]]);
    const values = Array.from((Iterator as any).zipKeyed({ a: [1] }));
    expect((values[0] as any).a).toBe(1);
  });

  it("closes rejected sync iterators once and preserves the original throw", async () => {
    const reason = new Error("reject");
    let count = 0;
    const source = {
      [Symbol.iterator]() {
        return this;
      },
      next() {
        return { value: Promise.reject(reason), done: false };
      },
      return() {
        count++;
        throw new Error("return");
      },
    };
    let caught;
    try {
      for await (const item of source) throw new Error("unexpected " + item);
    } catch (error) {
      caught = error;
    }
    expect(caught).toBe(reason);
    expect(count).toBe(1);
  });

  it("skips return and value on async iterator exhaustion", async () => {
    let count = 0;
    const source = {
      [Symbol.asyncIterator]() {
        return this;
      },
      async next() {
        return {
          done: true,
          get value() {
            count++;
            return 1;
          },
        };
      },
      async return() {
        count++;
        return { done: true, value: 1 };
      },
    };
    for await (const item of source) throw new Error("unexpected " + item);
    expect(count).toBe(0);
  });

  it("coerces a computed key at definition or write, preserving evaluation order", () => {
    const trace = runInNewContext(`
      const log = [], key = {toString(){ log.push("key"); return "x"; }};
      const obj = { [key]: log.push("init") };
      obj[key] = log.push("rhs");
      [obj[key] = log.push("fallback")] = [];
      obj[key] += log.push("add");
      log.join(",");
    `);
    expect(trace).toBe("key,init,rhs,key,fallback,key,key,add,key");
  });

  it("validates restricted globals at execution and preserves frozen template arrays", () => {
    const script = new Script("let undefined;");
    expect(() => script.runInThisContext()).toThrow(SyntaxError);
    const template = new Script("((t) => t)\u0060hi\u0060").runInThisContext();
    expect(Object.isFrozen(template)).toBe(true);
    expect(Object.isFrozen(template.raw)).toBe(true);
    expect(() => new Script("class C { #x; m() { #x in {} = 0 } }")).toThrow(
      SyntaxError
    );
    expect(
      new Script(
        "class C { get\n*m(){} set\n*n(){} }; new C().get"
      ).runInNewContext()
    ).toBeUndefined();
  });

  it("keeps intrinsic Number conversion and JSON.parse call semantics", () => {
    expect(Number.prototype.toString.call(Object(1000000000000000128))).toBe(
      "1000000000000000100"
    );
    expect(() => Number.prototype.toString.call({})).toThrow(TypeError);
    expect(() => (10).toString(37)).toThrow(RangeError);
    expect((42).toString({ valueOf: () => 16 } as any)).toBe("2a");
    expect(() => Reflect.construct(JSON.parse, ["1"])).toThrow(TypeError);
    const inherited = Object.create(new Uint8Array(2));
    inherited.NaN = 1;
    expect(Object.hasOwn(inherited, "NaN")).toBe(false);
  });

  it("distinguishes iterator step failures from a rejected mapping", () => {
    const events: string[] = [];
    const source = {
      get [Symbol.iterator]() {
        events.push("iterator");
        return () => ({
          next() { throw new Error("step"); },
          return() { events.push("close"); return { done: true }; }
        });
      }
    };
    expect(() => Array.from(source)).toThrow(/step/);
    expect(events).toEqual(["iterator"]);
    const iterator = (Iterator as any).from({
      next() { return { value: 1, done: false }; },
      return() { events.push("close"); return { done: true }; }
    });
    const helper = iterator.map(() => { throw new Error("map"); });
    expect(() => helper.next()).toThrow(/map/);
    expect(helper.next().done).toBe(true);
    expect(events).toEqual(["iterator", "close"]);
  });

  it("validates all property descriptors before applying any of them", () => {
    const target = {};
    const descriptors = { first: { value: 1 }, second: { get: 1 } };
    expect(() => Object.defineProperties(target, descriptors as any)).toThrow(TypeError);
    expect(Object.hasOwn(target, "first")).toBe(false);
    const items = new Proxy([1], { defineProperty: Reflect.defineProperty });
    expect(items.pop()).toBe(1);
    expect(items.length).toBe(0);
  });

  it("snapshots typed array input before callbacks or overlapping writes", () => {
    const values = new Int32Array([4, 2, 3, 1]);
    values.sort((a, b) => { values.fill(0); return a - b; });
    expect([...values]).toEqual([1, 2, 3, 4]);

    const words = new Uint16Array(4);
    const bytes = new Uint8Array(words.buffer, 0, 4);
    bytes.set([1, 2, 3, 4]);
    words.set(bytes);
    expect([...words]).toEqual([1, 2, 3, 4]);
    expect(() => words.set(new BigInt64Array(0) as any)).toThrow(TypeError);
  });

  it("keeps variable-size views extensible while respecting fixed shared views", () => {
    const buffer = new (ArrayBuffer as any)(4, { maxByteLength: 16 });
    const shared = new (SharedArrayBuffer as any)(4, { maxByteLength: 16 });
    expect(Reflect.preventExtensions(new Uint8Array(buffer, 0, 2))).toBe(false);
    expect(Reflect.preventExtensions(new Uint8Array(shared))).toBe(false);
    expect(Reflect.preventExtensions(new Uint8Array(shared, 0, 2))).toBe(true);
  });

  it("preserves binding and grammar boundaries in generated functions", () => {
    expect(Function("π", "return [π, typeof anonymous]")(2)).toEqual([2, "undefined"]);
    expect(() => Function("/*", "*/) {")).toThrow(SyntaxError);
    expect(() => Function("return ({ [1,2]: 3 })")).toThrow(SyntaxError);
    expect(() => Function("return new obj?.Constructor()")).toThrow(SyntaxError);
    expect(() => Function("class C { [Object.freeze({}).x = 1]() {} }")()).toThrow(TypeError);
    const Constructor = class extends Function {};
    expect(new Constructor("return 42").bind(null) instanceof Constructor).toBe(true);
  });

  it("keeps sloppy caller inspection local to an active, non-strict call", () => {
    const run = Function(`
      function read(a, b) {
        const args = read.arguments;
        return [read.caller, args.length, args[0], args.callee === read];
      }
      function outer() { return eval("read(4)"); }
      function strict() { "use strict"; return read(5)[0]; }
      const [caller, ...args] = outer();
      return [caller === outer, ...args, strict(), read.arguments, read.caller];
    `);
    expect(run()).toEqual([true, 1, 4, true, null, null, null]);
    expect(() => Function('"use strict";').caller).toThrow(TypeError);
  });

  it("copies the hoisted block closure without crossing lexical declarations", () => {
    const run = Function(`
      let first;
      { function h() { return 1; } first = h; function h() { return 2; } }
      { { function h() { return 3; } } let h; }
      return [first === h, h(), eval("try { 5; throw 1 } catch {} finally { 7 }")];
    `);
    expect(run()).toEqual([true, 2, undefined]);
  });

  it("uses the source URL in stack frames without evaluating comment-like strings", () => {
    const stack = Function('return Error().stack;\n//# sourceURL=generated.js')();
    expect(stack).toContain("generated.js");
    const literal = Function('const s = "//# sourceURL=literal.js"; return Error().stack;')();
    expect(literal.includes("literal.js")).toBe(false);
  });

  it("uses the child realm's own Intl intrinsics", () => {
    expect(runInNewContext(`
      const format = new Intl.NumberFormat("de-DE").format;
      globalThis.Intl = null;
      format(5678.9)
    `)).toBe("5.678,9");
    expect(typeof Intl.NumberFormat).toBe("function");
  });

  it("interrupts a synchronous wait inside a timed VM", () => {
    expect(() =>
      runInNewContext(
        "Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1000)",
        {},
        { timeout: 20 }
      )
    ).toThrow(/timed out/);
  });
});

it("awaits iterator close on abrupt completion and preserves an earlier throw", async () => {
  const calls: string[] = [];
  function iterator(fail = false) {
    return {
      [Symbol.asyncIterator]() { return this; },
      async next() { return { value: 1, done: false }; },
      async return() {
        await Promise.resolve();
        calls.push("return");
        if (fail) throw new Error("cleanup");
        return { done: true, value: 0 };
      },
    };
  }
  for await (const _ of iterator()) break;
  calls.push("after break");
  try {
    for await (const _ of iterator(true)) throw new Error("body");
  } catch (error) {
    calls.push((error as Error).message);
  }
  async function leave() {
    for await (const n of iterator(true)) return n;
  }
  await expect(leave()).rejects.toThrow("cleanup");
  const bad = iterator();
  bad.next = async () => { throw new Error("next"); };
  try {
    for await (const _ of bad) throw new Error("unreachable");
  } catch (error) {
    calls.push((error as Error).message);
  }
  expect(calls).toEqual(["return", "after break", "return", "body", "return", "next"]);
});

it("keeps a captured continuation alive while an async generator is suspended", async () => {
  let wake!: () => void;
  let ready!: () => void;
  const waiting = new Promise<void>((resolve) => { ready = resolve; });
  async function* source() {
    let resume!: () => void;
    wake = () => resume();
    await new Promise<void>((resolve) => {
      resume = resolve;
      ready();
    });
    yield 1;
  }
  const received: number[] = [];
  async function consume() {
    for await (const n of source()) received.push(n);
  }
  const done = consume();
  await waiting;
  (globalThis as typeof globalThis & { __gc: () => void }).__gc();
  wake();
  await done;
  expect(received).toEqual([1]);
});
