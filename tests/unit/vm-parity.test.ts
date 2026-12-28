import { spawnSync } from "node:child_process";
import assert from "node:assert";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { inspect } from "node:util";
import vm, {
  Module,
  Script,
  SourceTextModule,
  SyntheticModule,
  compileFunction,
  constants,
  createContext,
  createScript,
  isContext,
  measureMemory,
  runInContext,
  runInNewContext,
  runInThisContext,
} from "node:vm";

it("inspects linked namespaces without reading an uninitialized export", async () => {
  const mod = new SourceTextModule("export const a = 1; export var b = 2;");
  await mod.link(() => { throw Error("unexpected dependency"); });
  expect(inspect(mod.namespace)).toBe("[Module: null prototype] { a: <uninitialized>, b: undefined }");
  assert.throws(() => (mod.namespace as any).a, ReferenceError);
  await mod.evaluate();
  expect(inspect(mod.namespace)).toBe("[Module: null prototype] { a: 1, b: 2 }");
});

it("exports the complete node:vm API surface on both ESM and CJS", () => {
  const cjsVm = require("node:vm");
  const expectedNames = [
    "Module",
    "Script",
    "SourceTextModule",
    "SyntheticModule",
    "compileFunction",
    "constants",
    "createContext",
    "createScript",
    "isContext",
    "measureMemory",
    "runInContext",
    "runInNewContext",
    "runInThisContext",
  ];
  for (const name of expectedNames) {
    expect((vm as Record<string, unknown>)[name]).toBeDefined();
    expect(cjsVm[name]).toBe((vm as Record<string, unknown>)[name]);
  }
  expect(Script).toBeTypeOf("function");
  expect(Module).toBeTypeOf("function");
  expect(SourceTextModule).toBeTypeOf("function");
  expect(SyntheticModule).toBeTypeOf("function");
  expect(createScript).toBeTypeOf("function");
  expect(createContext).toBeTypeOf("function");
  expect(isContext).toBeTypeOf("function");
  expect(runInContext).toBeTypeOf("function");
  expect(runInNewContext).toBeTypeOf("function");
  expect(runInThisContext).toBeTypeOf("function");
  expect(compileFunction).toBeTypeOf("function");
  expect(measureMemory).toBeTypeOf("function");

  expect(Object.getPrototypeOf(constants)).toBeNull();
  expect(Object.isFrozen(constants)).toBe(true);
  expect(typeof constants.DONT_CONTEXTIFY).toBe("symbol");
  expect(typeof constants.USE_MAIN_CONTEXT_DEFAULT_LOADER).toBe("symbol");
});

it("keeps one native stack budget across repeated VM entries near the recursion limit", () => {
  const child = spawnSync(process.execPath, ["-e", `
    const vm = require("node:vm");
    function recurse(run) {
      try { return recurse(run); }
      catch { return run("() => 42")(); }
    }
    for (const run of [vm.runInThisContext, vm.runInNewContext]) {
      if (recurse(run) !== 42) process.exitCode = 1;
    }
  `], { encoding: "utf8", timeout: 10000 });
  assert.equal(child.status, 0, child.error?.message || child.stderr || child.signal || "");
});

it("validates isContext arguments and tracks contextification", () => {
  for (const bad of [null, undefined, 1, "str", true, Symbol("s"), () => {}]) {
    expect(() => isContext(bad as unknown as object)).toThrow(TypeError);
  }
  const plain = {};
  const arr = [1, 2];
  expect(isContext(plain)).toBe(false);
  expect(isContext(arr)).toBe(false);

  const created = createContext(plain);
  expect(created).toBe(plain);
  expect(isContext(plain)).toBe(true);
  // Idempotent
  expect(createContext(plain)).toBe(plain);

  // runInNewContext contextifies its sandbox so runInContext works afterwards
  const sb: Record<string, unknown> = { a: 1 };
  runInNewContext("let b = 41; var c = a + b;", sb);
  expect(isContext(sb)).toBe(true);
  expect(sb.c).toBe(42);
  expect(runInContext("b + c", sb)).toBe(83);
});

it("implements live contextification with isolated realm intrinsics, symbols, and descriptors", () => {
  const sym = Symbol("hiddenSym");
  const proto = { inheritedVal: 77 };
  const sandbox: Record<string | symbol, unknown> = Object.create(proto);
  sandbox.x = 10;
  sandbox[sym] = "symVal";
  Object.defineProperty(sandbox, "hidden", {
    value: "secret",
    enumerable: false,
    configurable: true,
    writable: true,
  });
  Object.defineProperty(sandbox, "selfThis", {
    enumerable: true,
    configurable: true,
    get() {
      return this;
    },
  });

  const ctx = createContext(sandbox);
  expect(runInContext("globalThis === this", ctx)).toBe(true);
  expect(runInContext("globalThis === sandboxRef", Object.assign(sandbox, { sandboxRef: sandbox }))).toBe(true);
  expect(runInContext("Object !== hostObj", Object.assign(sandbox, { hostObj: Object }))).toBe(true);
  expect(runInContext("selfThis === sandboxRef", ctx)).toBe(true);
  expect(runInContext("hidden", ctx)).toBe("secret");
  expect(runInContext("globalThis[s]", Object.assign(sandbox, { s: sym }))).toBe("symVal");
  expect(runInContext("inheritedVal", ctx)).toBe(77);
  expect(runInContext("'inheritedVal' in globalThis", ctx)).toBe(false);
  expect(runInContext("var localVar = 42; delete localVar; localVar", ctx)).toBe(42);
  expect(sandbox.localVar).toBeUndefined();
  assert.throws(() => runInContext("noSuchVariable", ctx), { name: "ReferenceError" });
  expect(runInContext("typeof noSuchVariable", ctx)).toBe("undefined");
  assert.throws(() => { throw new Error("cross realm"); }, runInContext("/cross realm/", ctx));
  // Builtin Object.prototype properties still come from the child realm, not the host realm
  expect(runInContext("toString === Object.prototype.toString", ctx)).toBe(true);

  const visibleKeys = runInContext("Object.keys(globalThis)", ctx) as string[];
  expect(visibleKeys).toContain("x");
  expect(visibleKeys).not.toContain("hidden");
  expect(visibleKeys).not.toContain("Array");

  const ownNames = runInContext("Object.getOwnPropertyNames(globalThis)", ctx) as string[];
  expect(ownNames).toContain("hidden");
  expect(ownNames).toContain("Array");

  // Sloppy write to non-writable builtin `undefined` must not mutate sandbox
  runInContext("undefined = 123;", ctx);
  expect(Object.prototype.hasOwnProperty.call(sandbox, "undefined")).toBe(false);

  // Persistent lexical & var bindings across runs
  runInContext("let lex = 5; const cst = 6; var vr = 7;", ctx);
  expect(runInContext("lex + cst + vr", ctx)).toBe(18);
  expect(sandbox.vr).toBe(7);
  expect(Object.prototype.hasOwnProperty.call(sandbox, "lex")).toBe(false);

  // delete global property propagates to sandbox
  expect(runInContext("delete x", ctx)).toBe(true);
  expect("x" in sandbox).toBe(false);
});

it("supports vm.constants.DONT_CONTEXTIFY", () => {
  const c = createContext(constants.DONT_CONTEXTIFY) as Record<string, unknown>;
  expect(isContext(c)).toBe(true);
  expect(runInContext("globalThis === this", c)).toBe(true);
  expect(runInContext("globalThis", c)).toBe(c);
  runInContext("var added = 123;", c);
  expect(c.added).toBe(123);

  const res = runInNewContext("globalThis.v = 9; v", constants.DONT_CONTEXTIFY);
  expect(res).toBe(9);
});

it("enforces codeGeneration.strings and codeGeneration.wasm", async () => {
  const wasmBytes = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
  const ctx = createContext(
    { wasmBytes },
    { codeGeneration: { strings: false, wasm: false } }
  );

  const ChildEvalError = runInContext("EvalError", ctx) as ErrorConstructor;
  for (const snippet of [
    "eval('1 + 1')",
    "eval(123)",
    "new Function('return 1')()",
  ]) {
    let cgErr: unknown;
    try {
      runInContext(snippet, ctx);
    } catch (e) {
      cgErr = e;
    }
    expect(cgErr).toBeDefined();
    expect((cgErr as { name?: string }).name).toBe("EvalError");
    expect(cgErr).toBeInstanceOf(ChildEvalError);
  }

  expect(runInContext("WebAssembly.validate(wasmBytes)", ctx)).toBe(true);
  let syncErr: unknown;
  try {
    runInContext("new WebAssembly.Module(wasmBytes)", ctx);
  } catch (e) {
    syncErr = e;
  }
  expect(syncErr).toBeDefined();
  expect((syncErr as Error).name).toBe("CompileError");
  expect((syncErr as Error).message).toContain("disallowed by embedder");

  let asyncCompileErr: unknown;
  try {
    await (runInContext("WebAssembly.compile(wasmBytes)", ctx) as Promise<unknown>);
  } catch (e) {
    asyncCompileErr = e;
  }
  expect((asyncCompileErr as Error).name).toBe("CompileError");

  let asyncInstErr: unknown;
  try {
    await (runInContext("WebAssembly.instantiate(wasmBytes)", ctx) as Promise<unknown>);
  } catch (e) {
    asyncInstErr = e;
  }
  expect((asyncInstErr as Error).name).toBe("CompileError");
});

it("supports microtaskMode: 'afterEvaluate' and catches infinite microtask loops with timeout", () => {
  const sb: Record<string, unknown> = { done: false };
  const ctx = createContext(sb, { microtaskMode: "afterEvaluate" });
  runInContext("Promise.resolve(42).then((v) => { done = v; })", ctx);
  expect(sb.done).toBe(42);

  let err: unknown;
  try {
    runInContext(
      "Promise.resolve().then(function loop() { return Promise.resolve().then(loop); })",
      ctx,
      { timeout: 30 }
    );
  } catch (e) {
    err = e;
  }
  expect((err as { code?: string }).code).toBe("ERR_SCRIPT_EXECUTION_TIMEOUT");
});

it("cancels only the interrupted afterEvaluate microtask queue", async () => {
  const state = { entered: false, stale: false, fresh: false, parent: false };
  const ctx = createContext({ state }, { microtaskMode: "afterEvaluate" });
  const parentJob = Promise.resolve().then(() => {
    state.parent = true;
  });
  let error: unknown;
  try {
    runInContext(
      `Promise.resolve().then(() => {
        state.entered = true;
        Promise.resolve().then(() => { state.stale = true; });
        while (true) {}
      })`,
      ctx,
      { timeout: 30 }
    );
  } catch (err) {
    error = err;
  }
  expect(error).toMatchObject({ code: "ERR_SCRIPT_EXECUTION_TIMEOUT" });
  expect(state.entered).toBe(true);
  runInContext("Promise.resolve().then(() => { state.fresh = true; })", ctx);
  await parentJob;
  expect(state).toEqual({
    entered: true,
    stale: false,
    fresh: true,
    parent: true,
  });
});

it("reports a module timeout once and leaves the caller's promise queue usable", async () => {
  const events: string[] = [];
  const context = createContext({ events }, { microtaskMode: "afterEvaluate" });
  const module = new SourceTextModule(
    'Promise.resolve().then(() => events.push("stale")); while (true) {}',
    { context }
  );
  await module.link(() => { throw new Error("unexpected import"); });
  const unhandled = (reason: unknown) => events.push(String(reason));
  process.on("unhandledRejection", unhandled);
  try {
    await expect(module.evaluate({ timeout: 20 })).rejects.toMatchObject({
      code: "ERR_SCRIPT_EXECUTION_TIMEOUT",
    });
    runInContext('Promise.resolve().then(() => events.push("fresh"))', context);
    await new Promise<void>((resolve) => setImmediate(resolve));
    expect(events).toEqual(["fresh"]);
  } finally {
    process.off("unhandledRejection", unhandled);
  }
});

it("implements Script, createScript, directives, cachedData, and timeouts", () => {
  const code = "base + 2\n//# sourceURL=unit-vm.js\n//# sourceMappingURL=unit-vm.js.map";
  const s1 = new Script(code, {
    filename: "unit-vm.js",
    lineOffset: 5,
    produceCachedData: true,
  });
  expect(s1.sourceURL).toBe("unit-vm.js");
  expect(s1.sourceMapURL).toBe("unit-vm.js.map");
  expect(s1.cachedDataProduced).toBe(true);
  expect(Buffer.isBuffer(s1.cachedData)).toBe(true);

  const exportedBuf = s1.createCachedData();
  expect(Buffer.isBuffer(exportedBuf)).toBe(true);

  const s2 = createScript(code, {
    filename: "unit-vm.js",
    lineOffset: 5,
    cachedData: exportedBuf,
  });
  expect(s2.cachedDataRejected).toBe(false);
  expect(s2.runInNewContext({ base: 40 })).toBe(42);

  const sBad = new Script(code, {
    filename: "unit-vm.js",
    lineOffset: 5,
    cachedData: Buffer.from("invalid-cache-bytes"),
  });
  expect(sBad.cachedDataRejected).toBe(true);
  expect(sBad.runInNewContext({ base: 10 })).toBe(12);

  expect(() => new Script("1", { cachedData: "bad" as unknown as Buffer })).toThrow(TypeError);

  const rThis = runInThisContext("100 + 23", { filename: "this-ctx.js" });
  expect(rThis).toBe(123);

  // Timeout validation
  for (const bad of ["10", null, true]) {
    expect(() => runInNewContext("1", {}, { timeout: bad as unknown as number })).toThrow(TypeError);
  }
  for (const badRange of [0, -1, 1.5, NaN, Infinity, 4294967296]) {
    let err: unknown;
    try {
      runInNewContext("1", {}, { timeout: badRange });
    } catch (e) {
      err = e;
    }
    expect((err as { code?: string }).code).toBe("ERR_OUT_OF_RANGE");
  }

  // Timeout triggers catchably in outer try/catch
  let timeoutErr: unknown;
  try {
    runInNewContext("while (true) {}", {}, { timeout: 25 });
  } catch (e) {
    timeoutErr = e;
  }
  expect(timeoutErr).toBeInstanceOf(Error);
  expect((timeoutErr as { code?: string }).code).toBe("ERR_SCRIPT_EXECUTION_TIMEOUT");
});

it("implements compileFunction with params, parsingContext, contextExtensions, and cachedData", () => {
  const ctx = createContext({ multiplier: 3 });
  const ext1 = { offset: 1, shadow: 100 };
  const ext2 = { shadow: 2 };
  const fn = compileFunction("offset += 4; return (a + b) * multiplier + offset + shadow;", ["a", "b"], {
    parsingContext: ctx,
    contextExtensions: [ext1, ext2],
    produceCachedData: true,
    filename: "compiled-fn.js",
  }) as ((a: number, b: number) => number) & {
    cachedData?: Buffer;
    cachedDataProduced?: boolean;
  };

  expect(fn.cachedDataProduced).toBe(true);
  expect(Buffer.isBuffer(fn.cachedData)).toBe(true);
  expect(fn(4, 6)).toBe(37); // (4+6)*3 + 5 + 2
  expect(ext1.offset).toBe(5);

  const fnFromCache = compileFunction(
    "return (a + b) * 2;",
    ["a", "b"],
    { cachedData: Buffer.from("corrupt") }
  ) as ((a: number, b: number) => number) & { cachedDataRejected?: boolean };
  expect(fnFromCache.cachedDataRejected).toBe(true);
  expect(fnFromCache(3, 4)).toBe(14);
});

it("resolves default VM imports against the script and shares the main module cache", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-vm-import-"));
  const filename = path.join(dir, "entry.js");
  const target = path.join(dir, "choice.mjs");
  const options = { filename, importModuleDynamically: constants.USE_MAIN_CONTEXT_DEFAULT_LOADER };
  fs.writeFileSync(target, "export const token = {}; export const realm = Object;");
  try {
    const expr = "import('./choice.mjs')";
    const absolute = await runInThisContext(
      `import(${JSON.stringify(pathToFileURL(target).href)})`,
      options
    );
    expect(absolute.realm).toBe(Object);
    const delayed = new Script(`eval("() => ${expr}")`, options).runInNewContext({});
    for (const result of [
      new Script(expr, options).runInThisContext(),
      runInThisContext(expr, options),
      runInNewContext(expr, {}, options),
      runInContext(expr, createContext({}), options),
      compileFunction("return " + expr, [], options)(),
      delayed(),
      runInNewContext(expr, {}, { ...options, filename: pathToFileURL(filename).href }),
    ]) {
      const namespace = await result;
      expect(namespace.token).toBe(absolute.token);
      expect(namespace.realm).toBe(Object);
    }
    fs.unlinkSync(target);
    expect((await runInThisContext(expr, options)).token).toBe(absolute.token);
    const other = { ...options, filename: pathToFileURL(filename).href + "?fresh" };
    await expect(runInThisContext(expr, other)).rejects.toMatchObject({ code: "ERR_MODULE_NOT_FOUND" });
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

it("links valid typeless import cycles and rejects circular re-exports during linking", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-vm-cycle-"));
  const options = {
    filename: path.join(dir, "entry.js"),
    importModuleDynamically: constants.USE_MAIN_CONTEXT_DEFAULT_LOADER,
  };
  try {
    fs.writeFileSync(path.join(dir, "a.js"), "export const a = 42; export { read } from './b.js'");
    fs.writeFileSync(
      path.join(dir, "b.js"),
      "import { a } from './a.js'; export function read(){return a}"
    );
    const valid = await runInThisContext("import('./a.js')", options);
    expect(valid.read()).toBe(42);
    fs.writeFileSync(path.join(dir, "x.js"), "export { missing } from './y.js'");
    fs.writeFileSync(path.join(dir, "y.js"), "export { missing } from './x.js'");
    await expect(runInNewContext("import('./x.js')", {}, options)).rejects.toBeInstanceOf(
      SyntaxError
    );
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

it("keeps the loader with the compiled code across same-name scripts, caches and delayed imports", async () => {
  const filename = "same.js";
  const allow = { filename, importModuleDynamically: constants.USE_MAIN_CONTEXT_DEFAULT_LOADER };
  const missing = { code: "ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING" };
  const expr = 'import("node:path")';
  const denied = compileFunction("return " + expr, [], { filename });
  const allowed = compileFunction("return " + expr, [], allow);
  const source = "() => " + expr;
  const script = new Script(source, allow);
  const later = script.runInThisContext();
  const cached = new Script(source, { filename, cachedData: script.createCachedData() });
  const cachedLater = cached.runInThisContext();
  await expect(denied()).rejects.toMatchObject(missing);
  expect((await allowed()).sep).toBe(path.sep);
  expect((await later()).sep).toBe(path.sep);
  await expect(cachedLater()).rejects.toMatchObject(missing);
  const context = createContext({ denied });
  await expect(runInContext("denied()", context, allow)).rejects.toMatchObject(missing);
  expect((await runInContext(`eval('${expr}')`, context, allow)).sep).toBe(path.sep);
  await expect(runInThisContext(`(0, eval)('${expr}')`, allow)).rejects.toMatchObject(missing);
  await expect(runInThisContext(`Function('return ${expr}')()`, allow)).rejects.toMatchObject(missing);
});

it("collects unused synthetic modules and preserves namespaces and linked dependencies", () => {
  const child = spawnSync(process.execPath, ["--expose-gc", "--experimental-vm-modules", "-e", `
    const vm = require("node:vm");
    const assert = require("node:assert/strict");
    async function create() {
      const unused = new vm.SyntheticModule([], () => unused);
      const mod = new vm.SyntheticModule(["value"], () => mod.setExport("value", { self: mod }));
      await mod.link(() => {});
      await mod.evaluate();
      return [unused, mod, mod.namespace.value].map(value => new WeakRef(value));
    }
    async function retainNamespace() {
      const mod = new vm.SyntheticModule(["value"], function () { this.setExport("value", 41); });
      await mod.link(() => {});
      await mod.evaluate();
      return mod.namespace;
    }
    (async () => {
      const refs = await create();
      const ns = await retainNamespace();
      const context = vm.createContext({});
      const parent = new vm.SourceTextModule('export { value } from "dep"', { context });
      await parent.link(() => new vm.SyntheticModule(["value"], function () {
        this.setExport("value", 42);
      }, { context }));
      await new Promise(resolve => setImmediate(resolve));
      gc();
      gc();
      for (const ref of refs) assert.equal(ref.deref(), undefined);
      assert.equal(ns.value, 41);
      await parent.evaluate();
      assert.equal(parent.namespace.value, 42);
      console.log("ok");
    })().catch(error => { console.error(error); process.exitCode = 1; });
  `], { encoding: "utf8" });
  assert.equal(child.status, 0, child.stderr);
  expect(child.stdout.trim()).toBe("ok");
});

it("accepts valid VM module caches across identifiers and rejects mismatched or corrupt data", async () => {
  const code = "export const answer = 42";
  const original = new SourceTextModule(code);
  const cachedData = original.createCachedData();
  const cached = new SourceTextModule(code, { cachedData });
  expect(cached.identifier).not.toBe(original.identifier);
  await cached.link(() => { throw new Error("unexpected dependency"); });
  await cached.evaluate();
  expect((cached.namespace as any).answer).toBe(42);
  assert.throws(() => new SourceTextModule("export default 42", { cachedData }),
    { code: "ERR_VM_MODULE_CACHED_DATA_REJECTED" });
  const corrupt = Buffer.from(cachedData);
  corrupt[corrupt.length - 1] ^= 1;
  assert.throws(() => new SourceTextModule(code, { cachedData: corrupt }),
    { code: "ERR_VM_MODULE_CACHED_DATA_REJECTED" });
});

it("uses each linked module's own dynamic import callback and referrer", async () => {
  const refs: unknown[] = [];
  const child = new SourceTextModule('export const load = () => import("value");', {
    async importModuleDynamically(_specifier, ref) {
      refs.push(ref);
      expect(arguments[3]).toBe("evaluation");
      const value = new SourceTextModule("export default 42");
      await value.link(() => { throw new Error("unexpected dependency"); });
      await value.evaluate();
      return value;
    },
  });
  const root = new SourceTextModule('import { load } from "child"; export default (await load()).default;');
  await root.link(() => child);
  await root.evaluate();
  expect((root.namespace as any).default).toBe(42);
  expect(refs.length).toBe(1);
  expect(refs[0]).toBe(child);
});

it("implements importModuleDynamically on Script and SourceTextModule", async () => {
  const sMissing = new Script("import('nope')");
  let missingErr: unknown;
  try {
    await (sMissing.runInNewContext({}) as Promise<unknown>);
  } catch (e) {
    missingErr = e;
  }
  expect((missingErr as { code?: string }).code).toBe("ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING");

  const sDefault = new Script("import('node:path')", {
    importModuleDynamically: constants.USE_MAIN_CONTEXT_DEFAULT_LOADER,
  });
  const pathNs = await (sDefault.runInNewContext({}) as Promise<{
    join: (...args: string[]) => string;
  }>);
  expect(typeof pathNs.join).toBe("function");
  expect(pathNs.join("foo", "bar")).toContain("bar");

  const code = `
    const { Script, createContext, SourceTextModule, compileFunction } = require("vm");
    const assert = require("assert");
    (async () => {
      const calls = [];
      const context = createContext({ factor: 6 });
      const source = "import('dyn-dep', { with: { type: 'custom' } })";
      const options = {
        async importModuleDynamically(spec, ref, attrs) {
          calls.push([spec, ref, Object.getPrototypeOf(attrs), attrs.type]);
          const mod = new SourceTextModule("export const answer = factor * 7;", { context });
          await mod.link(() => { throw new Error("unexpected link"); });
          await mod.evaluate();
          return mod;
        },
      };
      const script = new Script(source, options);
      const fn = compileFunction("return " + source, [], options);
      if (process.execArgv.includes("--experimental-vm-modules")) {
        assert.strictEqual((await script.runInContext(context)).answer, 42);
        assert.strictEqual((await fn()).answer, 42);
        const invalid = new Script(source, { importModuleDynamically: async () => ({ default: 42 }) });
        await assert.rejects(invalid.runInThisContext(), { code: "ERR_VM_MODULE_NOT_MODULE" });
        assert.deepStrictEqual(calls, [
          ["dyn-dep", script, null, "custom"],
          ["dyn-dep", fn, null, "custom"],
        ]);
      } else {
        const error = { code: "ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING_FLAG" };
        await assert.rejects(script.runInContext(context), error);
        await assert.rejects(fn(), error);
        assert.deepStrictEqual(calls, []);
      }
      console.log("done");
    })().catch(error => { console.error(error); process.exitCode = 1; });
  `;
  for (const flags of [[], ["--experimental-vm-modules"]]) {
    const child = spawnSync(process.execPath, [...flags, "-e", code], { encoding: "utf8" });
    assert.strictEqual(child.status, 0, child.stderr);
    expect(child.stdout.trim()).toBe("done");
  }
});

it("implements Module, SourceTextModule, SyntheticModule, cyclic links, TLA, import.meta, and cache", async () => {
  expect(() => new (Module as unknown as new () => unknown)()).toThrow(TypeError);

  const ctx = createContext({ base: 10 });
  const syn = new SyntheticModule(
    ["val", "extra"],
    function () {
      this.setExport("val", 30);
      this.setExport("extra", 2);
    },
    { identifier: "vm:syn", context: ctx }
  );
  expect(syn instanceof Module).toBe(true);
  expect(syn.status).toBe("unlinked");
  expect(syn.dependencySpecifiers).toBeUndefined();
  expect(() => syn.setExport("val", 1)).toThrow(/linked/);

  const depA = new SourceTextModule(
    `import { getB } from "mod-b";
     import { val } from "vm:syn";
     export const aVal = 1 + val;
     export function sumCycle() { return aVal + getB(); }`,
    { identifier: "mod-a", context: ctx }
  );
  const depB = new SourceTextModule(
    `import { aVal } from "mod-a";
     export function getB() { return aVal + base; }`,
    {
      identifier: "mod-b",
      context: ctx,
      initializeImportMeta(meta: { url?: string }) {
        meta.url = "custom://mod-b";
      },
    }
  );
  const entry = new SourceTextModule(
    `import { sumCycle } from "mod-a";
     import { getB } from "mod-b";
     const awaited = await Promise.resolve(getB());
     export const total = sumCycle() + awaited;`,
    {
      identifier: "entry.mjs",
      context: ctx,
      initializeImportMeta(meta: { url?: string; tag?: string }, mod: unknown) {
        meta.url = "custom://entry.mjs";
        meta.tag = (mod as { identifier: string }).identifier;
      },
    }
  );
  expect(entry instanceof Module).toBe(true);
  expect(entry.status).toBe("unlinked");
  expect(Array.from(entry.dependencySpecifiers ?? [])).toEqual(["mod-a", "mod-b"]);

  let nsBeforeErr: unknown;
  try {
    void entry.namespace;
  } catch (e) {
    nsBeforeErr = e;
  }
  expect((nsBeforeErr as { code?: string }).code).toBe("ERR_VM_MODULE_STATUS");

  const modCacheBuf = entry.createCachedData();
  expect(Buffer.isBuffer(modCacheBuf)).toBe(true);
  const cachedEntry = new SourceTextModule(
    `import { sumCycle } from "mod-a";
     import { getB } from "mod-b";
     const awaited = await Promise.resolve(getB());
     export const total = sumCycle() + awaited;`,
    { identifier: "entry.mjs", context: ctx, cachedData: modCacheBuf }
  );
  expect("cachedDataRejected" in cachedEntry).toBe(false);
  expect(cachedEntry.dependencySpecifiers).toEqual(entry.dependencySpecifiers);

  const bySpec: Record<string, Module> = {
    "mod-a": depA,
    "mod-b": depB,
    "vm:syn": syn,
  };
  await entry.link((spec) => bySpec[spec]);
  expect(entry.status).toBe("linked");
  expect(syn.status).toBe("linked");

  let relinkErr: unknown;
  try {
    await entry.link(() => syn);
  } catch (e) {
    relinkErr = e;
  }
  expect((relinkErr as { code?: string }).code).toBe("ERR_VM_MODULE_ALREADY_LINKED");

  // Linking across different contexts must reject
  const otherCtx = createContext({});
  const foreign = new SourceTextModule("export const x = 1;", { context: otherCtx });
  const hostMod = new SourceTextModule("import { x } from 'x';", { context: ctx });
  let diffCtxErr: unknown;
  try {
    await hostMod.link(() => foreign);
  } catch (e) {
    diffCtxErr = e;
  }
  expect((diffCtxErr as { code?: string }).code).toBe("ERR_VM_MODULE_DIFFERENT_CONTEXT");

  await entry.evaluate();
  expect(entry.status).toBe("evaluated");
  // aVal = 1 + 30 = 31; bVal = 31 + 10 = 41; sumCycle = 72; total = 72 + 41 = 113
  expect((entry.namespace as { total: number }).total).toBe(113);

  // createCachedData after evaluate throws ERR_VM_MODULE_CANNOT_CREATE_CACHED_DATA
  let cacheAfterErr: unknown;
  try {
    entry.createCachedData();
  } catch (e) {
    cacheAfterErr = e;
  }
  expect((cacheAfterErr as { code?: string }).code).toBe(
    "ERR_VM_MODULE_CANNOT_CREATE_CACHED_DATA"
  );

  // SyntheticModule live binding update & unknown export error
  syn.setExport("val", 100);
  expect((syn.namespace as { val: number }).val).toBe(100);
  expect(() => syn.setExport("missingExport", 1)).toThrow(ReferenceError);

  // Errored module preserves status & error identity across re-evaluate
  const badMod = new SourceTextModule("throw new Error('module-boom');", { context: ctx });
  await badMod.link(() => {
    throw new Error("no deps");
  });
  let firstEvalErr: unknown;
  try {
    await badMod.evaluate();
  } catch (e) {
    firstEvalErr = e;
  }
  expect(badMod.status).toBe("errored");
  expect(badMod.error).toBe(firstEvalErr);
  let secondEvalErr: unknown;
  try {
    await badMod.evaluate();
  } catch (e) {
    secondEvalErr = e;
  }
  expect(secondEvalErr).toBe(firstEvalErr);
});

it("implements measureMemory", async () => {
  expect(() => measureMemory({ mode: "bad" as "summary" })).toThrow();
  expect(() => measureMemory({ execution: "bad" as "default" })).toThrow();

  const summary = await measureMemory();
  expect(typeof summary.total.jsMemoryEstimate).toBe("number");
  expect(summary.total.jsMemoryRange.length).toBe(2);

  const detailed = (await measureMemory({ mode: "detailed", execution: "eager" })) as {
    total: { jsMemoryEstimate: number };
    current: { jsMemoryEstimate: number };
    other: unknown[];
    WebAssembly: { code: number; metadata: number };
  };
  expect(typeof detailed.current.jsMemoryEstimate).toBe("number");
  expect(Array.isArray(detailed.other)).toBe(true);
  expect(typeof detailed.WebAssembly.code).toBe("number");
});

it("validates cached scripts from a different process before reusing their bytecode", () => {
  const code = "answer * 2";
  const child = spawnSync(process.execPath, [
    "-e", "process.stdout.write(new (require('node:vm').Script)(process.argv[1]).createCachedData())", code,
  ]);
  expect(child.status).toBe(0);
  const cachedData = child.stdout;
  const valid = new Script(code, { cachedData });
  expect(valid.cachedDataRejected).toBe(false);
  expect(valid.runInNewContext({ answer: 21 })).toBe(42);
  expect(new Script(code, { cachedData: new DataView(cachedData.buffer, cachedData.byteOffset, cachedData.length) }).cachedDataRejected).toBe(false);
  expect(new Script("answer + 2", { cachedData }).cachedDataRejected).toBe(true);
  for (const index of [0, 7, cachedData.length - 1]) {
    const damaged = Buffer.from(cachedData);
    damaged[index] ^= 1;
    const rebuilt = new Script(code, { cachedData: damaged });
    expect(rebuilt.cachedDataRejected).toBe(true);
    expect(rebuilt.runInNewContext({ answer: 21 })).toBe(42);
  }
});

it("checks wrapper boundaries, integer offsets and displayed script locations", () => {
  const ctx = createContext({});
  for (const value of [1.25, NaN, Infinity, -(2 ** 31) - 1, 2 ** 31]) {
    assert.throws(() => new Script("", { columnOffset: value }), { code: "ERR_OUT_OF_RANGE" });
    assert.throws(() => compileFunction("", [], { lineOffset: value }), { code: "ERR_OUT_OF_RANGE" });
  }
  assert.throws(() => compileFunction("}); (function () {"), SyntaxError);
  assert.throws(() => compileFunction("", ["a) { return 1; }); (function (b"]), SyntaxError);
  assert.throws(() => new Script("const bad = ;", { filename: "input.js", displayErrors: false }),
    (e: Error) => /^input\.js:1\nconst bad = ;\n +\^/.test(e.stack!));
  const source = "  throw new Error('bad')";
  const script = new Script(source, { filename: "source.js", lineOffset: 4, columnOffset: 7 });
  expect(script.sourceMapURL).toBeUndefined();
  assert.throws(() => script.runInContext(ctx), (e: Error) => {
    assert.match(e.stack!, /^source\.js:5\n  throw.*\n  \^/);
    assert.match(e.stack!, /^\s*at source\.js:5:16$/m);
    return true;
  });
  assert.throws(() => script.runInContext(ctx, { displayErrors: false }),
    (e: Error) => !e.stack!.startsWith("source.js:5\n"));
  for (const value of [null, undefined]) {
    let thrown: unknown = "not thrown";
    try { runInContext("throw " + value, ctx); } catch (error) { thrown = error; }
    expect(thrown).toBe(value);
  }
});

it("includes the other VM realms and attributes their own buffer allocations", async () => {
  const settings = { mode: "detailed", execution: "eager" } as const;
  type DetailedMemory = { other: { jsMemoryEstimate: number }[] };
  const measure = measureMemory as (options: typeof settings) => Promise<vm.MemoryMeasurement & DetailedMemory>;
  const initial = await measure(settings);
  const ctx = createContext({});
  runInContext("globalThis.bytes = new ArrayBuffer(524288)", ctx);
  const after = await measure(settings);
  expect(after.other.length).toBeGreaterThan(initial.other.length);
  expect(after.other.some(entry => entry.jsMemoryEstimate >= 524288)).toBe(true);
  expect(runInContext("bytes.byteLength", ctx)).toBe(524288);
});

it("isolates ShadowRealm preloads, hooks, module state and callable arguments", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-realm-"));
  try {
    fs.writeFileSync(path.join(dir, "pre.cjs"), "globalThis.outer = 42;");
    fs.writeFileSync(path.join(dir, "state.mjs"), "let n = 0; export const next = () => n++;");
    fs.writeFileSync(path.join(dir, "re.mjs"), 'export { next } from "./state.mjs";');
    const code = `
      const assert = require("node:assert/strict");
      const realm = new ShadowRealm();
      assert.equal(outer, 42);
      assert.equal(realm.evaluate("typeof outer + typeof process"), "undefinedundefined");
      assert.throws(() => realm.evaluate("({})"), TypeError);
      const run = realm.evaluate("(fn, x) => fn(x) + 1");
      assert.equal(run(x => x * 2, 6), 13);
      assert.throws(() => run(() => ({}), 0), TypeError);
      assert.throws(() => run(() => 0, {}), TypeError);
      const stack = realm.evaluate("new Error('inner').stack");
      assert.equal(stack.split("\\n")[0], "Error: inner");
      (async () => {
        const get = await realm.importValue("./re.mjs", "next");
        const getAgain = await realm.importValue("./state.mjs", "next");
        assert.notEqual(get, getAgain);
        assert.equal(get(), 0);
        assert.equal(getAgain(), 1);
        assert.equal((await import("./state.mjs")).next(), 0);
        require("node:module").registerHooks({ resolve(name, ctx, next) {
          if (name === "private") return { shortCircuit: true, url: "data:text/javascript,export default 42" };
          return next(name, ctx);
        } });
        assert.equal((await import("private")).default, 42);
        await assert.rejects(realm.importValue("private", "default"), TypeError);
        await assert.rejects(realm.importValue("node:fs", "readFile"), TypeError);
        console.log("ok");
      })().catch(e => { console.error(e); process.exitCode = 1; });
    `;
    const child = spawnSync(process.execPath, ["--experimental-shadow-realm", "-r", "./pre.cjs", "-e", code],
      { cwd: dir, encoding: "utf8" });
    assert.strictEqual(child.status, 0, child.stderr);
    expect(child.stdout.trim()).toBe("ok");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
