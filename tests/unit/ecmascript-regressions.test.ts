import { Script, runInNewContext } from "node:vm";

describe("ECMAScript runtime boundaries", () => {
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
