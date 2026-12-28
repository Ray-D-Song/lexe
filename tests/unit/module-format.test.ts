const CWD = process.cwd();
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { spawnCapture } from "./test-utils";

const FIXTURES = `${CWD}/fixtures/module-format`;

describe("module format detection", () => {
  it("retains failed module diagnostics after rolling back require.cache", async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-load-errors-"));
    const main = path.join(dir, "main.cjs");
    try {
      fs.writeFileSync(main, 'require("./broken.mjs");');
      fs.writeFileSync(path.join(dir, "broken.mjs"), "var a b;");
      const syntax = await spawnCapture(process.execPath, [main]);
      expect(syntax.code).toBe(1);
      expect(syntax.stderr).toContain("var a b;");
      expect(syntax.stderr).toContain("SyntaxError: Unexpected identifier 'b'");

      const map = { version: 3, sources: ["original.ts"], mappings: "AAAA", names: [] };
      fs.writeFileSync(path.join(dir, "throws.cjs"), 'throw Error("probe");\n//# sourceMappingURL=data:application/json;base64,' +
        Buffer.from(JSON.stringify(map)).toString("base64"));
      fs.writeFileSync(main, 'import("./throws.cjs");');
      const mapped = await spawnCapture(process.execPath, ["--enable-source-maps", main]);
      expect(mapped.code).toBe(1);
      expect(mapped.stderr).toMatch(/original\.ts:1/);

      const secret = path.join(dir, "unrelated.txt");
      fs.writeFileSync(secret, "not part of this module");
      fs.writeFileSync(main, 'require("./forged.cjs");');
      fs.writeFileSync(path.join(dir, "forged.cjs"),
        'throw Object.assign(new Error("forged"), {stack: ' +
        JSON.stringify("Error: forged\n    at " + secret + ":1:1") + '});');
      const forged = await spawnCapture(process.execPath, [main]);
      expect(forged.code).toBe(1);
      expect(forged.stderr).toContain("forged");
      expect(forged.stderr).not.toContain("not part of this module");
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("keeps scoped package hints and lets load hooks supply a modified node URL", async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-hook-urls-"));
    try {
      const pkg = path.join(dir, "node_modules", "@test", "pkg");
      fs.mkdirSync(pkg, { recursive: true });
      fs.writeFileSync(path.join(pkg, "package.json"), "{}");
      fs.writeFileSync(path.join(pkg, "index.js"), "module.exports = 42;");
      const main = path.join(dir, "main.mjs");
      fs.writeFileSync(main, `
        import assert from "node:assert/strict";
        import { registerHooks } from "node:module";
        await assert.rejects(import("@test/pkg/index"), /Did you mean to import "@test\\/pkg\\/index\\.js"/);
        const hook = registerHooks({
          resolve(id, ctx, next) {
            if (id === "custom") return {url: "node:os?custom", shortCircuit: true};
            return next(id, ctx);
          },
          load(url, ctx, next) {
            if (url === "node:os?custom")
              return {format: "module", source: "export default 42", shortCircuit: true};
            return next(url, ctx);
          }
        });
        assert.equal((await import("custom")).default, 42);
        await assert.rejects(import("node:not-a-builtin"), { code: "ERR_UNKNOWN_BUILTIN_MODULE" });
        hook.deregister();
      `);
      expect(await spawnCapture(process.execPath, [main])).toEqual({ code: 0, stdout: "", stderr: "" });
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("records a cached module once under each parent and keeps its original parent", async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-cached-child-"));
    try {
      fs.writeFileSync(path.join(dir, "child.cjs"), "module.exports = module;");
      for (const name of ["a", "b"]) {
        fs.writeFileSync(path.join(dir, name + ".cjs"),
          'require("./child.cjs"); require("./child.cjs"); module.exports = module;');
      }
      const entry = path.join(dir, "main.cjs");
      fs.writeFileSync(entry, `
        const assert = require("node:assert/strict");
        const a = require("./a.cjs"), b = require("./b.cjs");
        assert.equal(a.children.length, 1);
        assert.equal(b.children.length, 1);
        assert.equal(a.children[0], b.children[0]);
        assert.equal(b.children[0].parent, a);
      `);
      expect(await spawnCapture(process.execPath, [entry])).toEqual({ code: 0, stdout: "", stderr: "" });
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("scopes loader conditions to nextResolve and lets the hook handle missing files", async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-resolve-hook-"));
    try {
      const pkg = path.join(dir, "node_modules", "probe");
      fs.mkdirSync(pkg, { recursive: true });
      fs.writeFileSync(path.join(pkg, "package.json"), JSON.stringify({
        exports: { custom: "./custom.mjs", default: "./plain.mjs" },
      }));
      fs.writeFileSync(path.join(pkg, "custom.mjs"), "export default 1;");
      fs.writeFileSync(path.join(pkg, "plain.mjs"), "export default 2;");
      const loader = path.join(dir, "loader.mjs");
      fs.writeFileSync(loader, `
        export async function resolve(spec, context, next) {
          if (spec === "custom-probe")
            return next("probe", { ...context, conditions: ["custom", ...context.conditions] });
          if (spec === "./missing.mjs") {
            try { await next(spec); } catch (err) {
              if (err.code !== "ERR_MODULE_NOT_FOUND") throw err;
              return { url: "data:text/javascript,export default 3", shortCircuit: true };
            }
            throw Error("nextResolve accepted a missing file");
          }
          return next(spec);
        }
      `);
      const entry = path.join(dir, "main.mjs");
      fs.writeFileSync(entry, `
        import custom from "custom-probe";
        import plain from "probe";
        import fallback from "./missing.mjs";
        console.log(custom, plain, fallback);
      `);
      expect(await spawnCapture(process.execPath, ["--no-warnings", "--experimental-loader", loader, entry]))
        .toEqual({ code: 0, stdout: "1 2 3\n", stderr: "" });
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("resolves relative URLs against a supplied parent and detects extensionless Wasm", async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-resolve-meta-"));
    try {
      fs.writeFileSync(path.join(dir, "package.json"), '{"type":"module"}');
      fs.writeFileSync(path.join(dir, "empty"), Buffer.from("0061736d01000000", "hex"));
      const pkg = path.join(dir, "node_modules", "plain");
      fs.mkdirSync(pkg, { recursive: true });
      fs.writeFileSync(path.join(pkg, "package.json"), "{}");
      const entry = path.join(dir, "main.mjs");
      fs.writeFileSync(entry, `
        import assert from "node:assert/strict";
        import { registerHooks } from "node:module";
        import * as wasm from "./empty";
        assert.deepEqual(Object.keys(wasm), []);
        const parent = new URL("./dir/entry.mjs", import.meta.url);
        assert.equal(import.meta.resolve("./missing.mjs", parent), new URL("./missing.mjs", parent).href);
        assert.throws(() => import.meta.resolve(".", {}), { code: "ERR_INVALID_ARG_TYPE" });
        assert.throws(() => import.meta.resolve(".", "data:,x"), { code: "ERR_UNSUPPORTED_RESOLVE_REQUEST" });
        assert.throws(() => import.meta.resolve("fs/"), { code: "ERR_MODULE_NOT_FOUND" });
        assert.equal(import.meta.resolve("plain/"), new URL("./node_modules/plain/", import.meta.url).href);
        const missing = new URL("./node_modules/plain/missing", import.meta.url).href;
        assert.equal(import.meta.resolve("plain/missing"), missing);
        await assert.rejects(import("plain/missing"), { code: "ERR_MODULE_NOT_FOUND" });
        registerHooks({ resolve(spec, ctx, next) { return next(spec, ctx); } });
        assert.equal(import.meta.resolve("plain/missing"), missing);
      `);
      expect(await spawnCapture(process.execPath, [
        "--no-warnings", "--experimental-import-meta-resolve", "--experimental-wasm-modules", entry,
      ])).toEqual({ code: 0, stdout: "", stderr: "" });
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("exposes live require(esm) bindings without adding markers to import()", async () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-live-default-"));
    try {
      fs.writeFileSync(path.join(dir, "value.mjs"),
        "export let count = 1; export { count as default }; export function inc() { count++; }");
      fs.writeFileSync(path.join(dir, "index.mjs"),
        'export { default, count, inc } from "./value.mjs";');
      fs.writeFileSync(path.join(dir, "entry.cjs"), `
        const assert = require("node:assert/strict");
        const { isModuleNamespaceObject } = require("node:util/types");
        assert.throws(() => require("./value"), { code: "MODULE_NOT_FOUND" });
        assert.throws(() => require("."), { code: "MODULE_NOT_FOUND" });
        const ns = require("./index.mjs");
        assert.ok(isModuleNamespaceObject(ns));
        assert.equal(Object.getPrototypeOf(ns), null);
        assert.equal(Object.isExtensible(ns), false);
        assert.deepEqual(Object.keys(ns), ["__esModule", "count", "default", "inc"]);
        assert.equal(ns.__esModule, true);
        assert.equal(Reflect.set(ns, "count", 100), false);
        assert.equal(Reflect.set(ns, "__esModule", false), false);
        ns.inc();
        assert.equal(ns.default, 2);
        import("./index.mjs").then(esm => {
          assert.equal("__esModule" in esm, false);
          assert.equal(esm.count, 2);
          esm.inc();
          assert.equal(ns.count, 3);
          assert.equal(ns, require("./index.mjs"));
          console.log("ok");
        });
      `);
      const run = await spawnCapture(process.execPath, [path.join(dir, "entry.cjs")]);
      expect({ ...run, stdout: run.stdout.trim() }).toEqual({ code: 0, stdout: "ok", stderr: "" });
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("treats a symlinked Worker entry as main when preserving dependency symlinks", async () => {
    if (process.platform === "win32") return;
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-worker-entry-"));
    try {
      const real = path.join(dir, "real");
      fs.mkdirSync(real);
      fs.writeFileSync(path.join(real, "worker.cjs"),
        'require("node:worker_threads").parentPort.postMessage(require("./value.cjs"))');
      fs.writeFileSync(path.join(real, "value.cjs"), 'module.exports = "real"');
      fs.writeFileSync(path.join(dir, "value.cjs"), 'module.exports = "alias"');
      const alias = path.join(dir, "alias.cjs");
      fs.symlinkSync(path.join(real, "worker.cjs"), alias);
      const run = await spawnCapture(process.execPath, [
        "--preserve-symlinks", "-e", `
          const { Worker } = require("node:worker_threads");
          const run = execArgv => new Promise((resolve, reject) =>
            new Worker(process.argv[1], { execArgv }).on("message", resolve).on("error", reject));
          Promise.all([run(["--preserve-symlinks"]),
                       run(["--preserve-symlinks", "--preserve-symlinks-main"])])
            .then(values => console.log(values.join(",")));
        `, alias,
      ]);
      expect({ ...run, stdout: run.stdout.trim() }).toEqual({ code: 0, stdout: "real,alias", stderr: "" });
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("runs typeless extensionless CommonJS as a CLI entry", async () => {
    const { code, stdout, stderr } = await spawnCapture(process.argv0, [
      `${FIXTURES}/typeless/cli`,
    ]);
    expect({ code, stdout, stderr }).toEqual({
      code: 0,
      stdout: "typeless-cli:cjs\n",
      stderr: "",
    });
  });

  it("imports typeless .js ESM syntax through CJS-first fallback", async () => {
    const mod = await import(`${FIXTURES}/typeless/esm-syntax.js`);
    expect(mod.label).toBe("esm-fallback");
    expect(mod.default).toBe("esm-fallback");
  });

  it("loads type:commonjs .js through the CJS facade", async () => {
    const mod = await import(`${FIXTURES}/type-commonjs/mod.js`);
    expect(mod.default).toEqual({ label: "type-commonjs-js" });
    expect(mod["module.exports"]).toBe(mod.default);
    expect("label" in mod).toBe(false);
  });

  it("keeps type:module .js and extensionless files as ESM", async () => {
    const js = await import(`${FIXTURES}/type-module/mod.js`);
    const ext = await import(`${FIXTURES}/type-module/cli`);
    expect(js.label).toBe("type-module-js");
    expect(js.default).toBe("type-module-js");
    expect(ext.label).toBe("type-module-ext");
    expect(ext.default).toBe("type-module-ext");
  });

  it("lets .cjs and .mjs override package type", async () => {
    const cjs = await import(`${FIXTURES}/overrides/forced.cjs`);
    const mjs = await import(`${FIXTURES}/overrides/forced.mjs`);
    expect(cjs.default).toEqual({ label: "always-cjs" });
    expect(cjs["module.exports"]).toBe(cjs.default);
    expect("label" in cjs).toBe(false);
    expect(mjs.label).toBe("always-esm");
    expect(mjs.default).toBe("always-esm");
  });

  it("does not inherit project root type across node_modules boundary", async () => {
    const { code, stdout, stderr } = await spawnCapture(process.argv0, [
      `${FIXTURES}/project-root/node_modules/orphan-dep/bin/cli`,
    ]);
    expect({ code, stdout, stderr }).toEqual({
      code: 0,
      stdout: "orphan:orphan-cjs\n",
      stderr: "",
    });
  });

  it("rejects ESM syntax in type:commonjs packages instead of falling back", async () => {
    const { code, stdout, stderr } = await spawnCapture(process.argv0, [
      `${FIXTURES}/type-commonjs-esm/module.js`,
    ]);
    expect(code).not.toBe(0);
    expect(stdout).not.toContain("executed");
    expect(stderr.length).toBeGreaterThan(0);
  });

  it("fails when the nearest package.json is invalid JSON", async () => {
    const { code, stderr } = await spawnCapture(process.argv0, [
      `${FIXTURES}/invalid-package-json/mod.js`,
    ]);
    expect(code).not.toBe(0);
    expect(stderr).toContain("Invalid package config");
  });

  it("propagates invalid package config when importing a package by name", async () => {
    const { code, stderr } = await spawnCapture(process.argv0, [
      `${FIXTURES}/import-invalid-pjson/entry.mjs`,
    ]);
    expect(code).not.toBe(0);
    expect(stderr).toContain("Invalid package config");
    expect(stderr).not.toContain("Error resolving module 'invalid-pjson'");
  });

  it("rejects non-string package.json type as invalid package config", async () => {
    const { code, stderr } = await spawnCapture(process.argv0, [
      `${FIXTURES}/type-non-string/mod.js`,
    ]);
    expect(code).not.toBe(0);
    expect(stderr).toContain("Invalid package config");
  });

  it("lets require() load explicit .mjs through the ESM loader", async () => {
    const { code, stdout, stderr } = await spawnCapture(process.argv0, [
      "-e",
      `require("${FIXTURES}/overrides/forced.mjs"); console.log("ok")`,
    ]);
    expect({ code, stdout, stderr }).toEqual({
      code: 0,
      stdout: "ok\n",
      stderr: "",
    });
  });

  it("continues node_modules search when earlier dirs lack the package", async () => {
    const { code, stdout, stderr } = await spawnCapture(process.argv0, [
      `${FIXTURES}/search-order/a/b/entry.js`,
    ]);
    expect({ code, stdout, stderr }).toEqual({
      code: 0,
      stdout: "later-pkg\n",
      stderr: "",
    });
  });

  it("resolves nested package subpaths without exports via directory main", async () => {
    const { code, stdout, stderr } = await spawnCapture(process.argv0, [
      `${FIXTURES}/nested-no-exports/entry.js`,
    ]);
    expect({ code, stdout, stderr }).toEqual({
      code: 0,
      stdout: "commander-main\n",
      stderr: "",
    });
  });

  it("applies package maps before disk fallbacks and exposes readable CJS URLs", async () => {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-maps-"));
    const write = (name: string, content: string) => {
      const file = path.join(root, name);
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(file, content);
    };
    try {
      const conditions = { import: "./esm.mjs", require: "./cjs.cjs", node: "./other.mjs" };
      const pkg = "node_modules/@demo/pkg/";
      write("package.json", JSON.stringify({
        imports: { "#cfg": conditions, "#lib/*": "./*.mjs" },
      }));
      write(pkg + "package.json", JSON.stringify({
        name: "@demo/pkg",
        exports: {
          ".": conditions,
          "./alias": "./other.mjs",
          "./common": "./cjs.cjs",
          "./no": null,
          "./data/private/*": null,
          "./data/*": "./*.mjs",
        },
      }));
      for (const dir of ["", pkg]) {
        write(dir + "esm.mjs", 'export default "esm"');
        write(dir + "cjs.cjs", 'module.exports = "cjs"');
        write(dir + "other.mjs", 'export default "other"');
      }
      for (const file of ["alias", "no", "private"]) {
        write(pkg + file + ".mjs", 'export default "shadow"');
      }
      write("entry.mjs", `
        import fs from "node:fs";
        import { createRequire } from "node:module";
        const require = createRequire(import.meta.url);
        const out = [];
        for (const name of ["@demo/pkg", "#cfg"]) {
          out.push((await import(name)).default, require(name));
        }
        for (const name of ["@demo/pkg/alias", "#lib/other"]) {
          out.push((await import(name)).default);
        }
        for (const name of ["no", "private", "data/private/esm", ""]) {
          const spec = "@demo/pkg/" + name;
          for (const resolve of [require.resolve, import.meta.resolve]) {
            try { out.push(resolve(spec)); } catch (e) { out.push(e.code); }
          }
        }
        out.push((await import("@demo/pkg/data/esm")).default);
        const url = import.meta.resolve("@demo/pkg/common");
        out.push(fs.readFileSync(new URL(url), "utf8"));
        console.log(JSON.stringify(out));
      `);
      const { code, stderr, stdout } = await spawnCapture(process.argv0, [path.join(root, "entry.mjs")]);
      expect({ code, stderr }).toEqual({ code: 0, stderr: "" });
      expect(JSON.parse(stdout)).toEqual([
        "esm", "cjs", "esm", "cjs", "other", "other",
        ...Array(8).fill("ERR_PACKAGE_PATH_NOT_EXPORTED"),
        "esm", 'module.exports = "cjs"',
      ]);
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  });
});

it("links CommonJS exports before evaluation and preserves the complete default export", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-cjs-link-"));
  try {
    const mod = path.join(dir, "mod.cjs");
    const touched = path.join(dir, "effect");
    fs.writeFileSync(mod, `require("fs").writeFileSync(${JSON.stringify(touched)}, "ran");
       exports.default = "nested"; exports.π = 1; exports["space key"] = 2;
       Object.defineProperty(exports,"hidden",{value:3});`);
    const entry = path.join(dir, "main.mjs");
    fs.writeFileSync(entry, 'import { missing } from "./mod.cjs"');
    const result = await spawnCapture(process.execPath, [entry]);
    expect(result.code).toBe(1);
    expect(result.stderr).toContain("missing");
    expect(fs.existsSync(touched)).toBe(false);
    const ns = await import(mod);
    expect(ns.default).toBe(ns["module.exports"]);
    expect(ns.default.default).toBe("nested");
    expect([ns.π, ns["space key"], ns.hidden]).toEqual([1, 2, 3]);
    expect(fs.readFileSync(touched, "utf8")).toBe("ran");
  } finally { fs.rmSync(dir, {recursive:true,force:true}); }
});

it("distinguishes recursive CommonJS dependencies from re-entry into an evaluating ES module", async () => {
  const dir=fs.mkdtempSync(path.join(os.tmpdir(),"lexe-cycle-"));
  try {
    const a=path.join(dir,"a.cjs");
    const b=path.join(dir,"b.cjs");
    fs.writeFileSync(a, 'exports.a = 1; exports.b = require("./b.cjs").b');
    fs.writeFileSync(b, 'exports.b = require("./a.cjs").a + 1');
    expect((await import(a)).b).toBe(2);
    const entry=path.join(dir,"entry.mjs");
    fs.writeFileSync(entry, 'import "./require.cjs"; export const a = 1');
    fs.writeFileSync(path.join(dir,"require.cjs"),'require("./entry.mjs")');
    const result = await spawnCapture(process.execPath, [entry]);
    expect(result.code).toBe(1);
    expect(result.stderr).toContain("ERR_REQUIRE_CYCLE_MODULE");
    const caught = await spawnCapture(process.execPath, ["-e",
      "import(" + JSON.stringify(pathToFileURL(entry).href) + ").catch(e => console.log(e))",
    ]);
    expect(caught.code).toBe(0);
    expect(caught.stdout.split("\n", 1)[0]).toContain("ERR_REQUIRE_CYCLE_MODULE");
  } finally { fs.rmSync(dir, {recursive:true,force:true}); }
});

it("sets the entry identity, honors a custom CommonJS wrapper and keeps node: modules separate from mocks", async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-entry-"));
  try {
    const main = path.join(root, "main.cjs");
    fs.writeFileSync(path.join(root, "child.cjs"), "module.exports = require.main === module.parent");
    fs.writeFileSync(main, `
      const assert = require("node:assert/strict");
      assert.equal(require.main, module);
      assert.equal(process.mainModule, module);
      assert.equal(module.id, ".");
      const fs = require("fs");
      require.cache.fs = { exports: 42 };
      assert.equal(require("fs"), 42);
      assert.equal(require("node:fs"), fs);
      assert.deepEqual(require.resolve.paths("./child"), [__dirname]);
      assert.equal(require.resolve.paths("node:fs"), null);
      const Module = require("module");
      Module.wrapper[0] += "globalThis.wrapped = true;";
      assert.equal(require("./child.cjs"), true);
      assert.equal(globalThis.wrapped, true);
      assert.deepEqual(module.children.map(c => c.filename), [require.resolve("./child.cjs")]);
    `);
    expect(await spawnCapture(process.execPath, [main])).toEqual({code: 0, stdout: "", stderr: ""});
  } finally { fs.rmSync(root, { recursive: true, force: true }); }
});

it("distinguishes missing files, cached syntax errors and completed ES modules", async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-es-cache-"));
  try {
    const mod = path.join(root, "app.mjs");
    await expect(import(mod)).rejects.toMatchObject({ code: "ERR_MODULE_NOT_FOUND" });
    fs.writeFileSync(mod, 'export const scope = [typeof require, typeof exports, typeof module, import.meta.main]');
    const first = await import(mod);
    expect(first.scope).toEqual(["undefined", "undefined", "undefined", false]);
    fs.unlinkSync(mod);
    expect(await import(mod)).toBe(first);
    const broken = path.join(root, "bad.mjs");
    fs.writeFileSync(broken, "export const foo = ;");
    const error = await import(broken).catch((e) => e);
    expect(error).toBeInstanceOf(SyntaxError);
    await expect(import(broken)).rejects.toBe(error);
  } finally { fs.rmSync(root, { recursive: true, force: true }); }
});

it("caches stripped types and required ESM without reusing stale code or wrapper positions", async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-compile-strip-"));
  try {
    const main = path.join(root, "main.cts");
    const dep = path.join(root, "dep.mjs");
    fs.writeFileSync(main, 'require("./dep.mjs"); const n: number = 1; console.log(n);');
    fs.writeFileSync(dep, 'console.log("first"); export {};');
    const run = () => spawnCapture(process.execPath, ["--trace-require-module=all", "--trace-warnings", main], {
      env: { ...process.env, NODE_COMPILE_CACHE: path.join(root, "cache"), NODE_DEBUG_NATIVE: "COMPILE_CACHE" },
    });
    const cold = await run();
    expect(cold.stdout).toBe("first\n1\n");
    expect(cold.stderr).toContain("saving transpilation cache for StrippedTypeScript");
    const warm = await run();
    expect(warm.stdout).toBe(cold.stdout);
    expect(warm.stderr).toContain("retrieving transpile cache for StrippedTypeScript");
    expect(warm.stderr).toContain("skip persisting ESM");
    expect(warm.stderr).toContain("main.cts:1:1");
    fs.writeFileSync(dep, 'console.log("other"); export {};');
    expect((await run()).stdout).toBe("other\n1\n");
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

it("maps transformed TypeScript call sites while retaining the generated coordinates", async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-ts-maps-"));
  try {
    const file = path.join(root, "app.cts");
    fs.writeFileSync(file, [
      'const { getCallSites } = require("node:util");',
      "interface Data {",
      "  id: number;",
      "}",
      'const text = `x\n\ny`;',
      'const here = getCallSites()[0];',
      'const raw = getCallSites({sourceMap:false})[0];',
      'console.log(JSON.stringify([here.lineNumber, raw.lineNumber, text]));',
    ].join("\n"));
    const run = (...flags: string[]) => spawnCapture(process.execPath, ["--no-warnings", "--experimental-transform-types", ...flags, file], {
      env: { ...process.env, NODE_COMPILE_CACHE: path.join(root, "cache"), NODE_DEBUG_NATIVE: "COMPILE_CACHE" }
    });
    for (const warm of [false, true]) {
      const result = await run();
      expect(result.code).toBe(0);
      expect(JSON.parse(result.stdout)).toEqual([8, 6, "x\n\ny"]);
      if (warm) expect(result.stderr).toMatch(/retrieving transpile cache .*success/);
    }
    const withoutMaps = await run("--no-enable-source-maps");
    expect(withoutMaps.stderr).toMatch(/CommonJS .*app\.cts.*mismatch/);
    expect(JSON.parse(withoutMaps.stdout)).toEqual([5, 6, "x\n\ny"]);
    const restored = await run();
    expect(restored.stderr).toMatch(/retrieving transpile cache .*success/);
    expect(JSON.parse(restored.stdout)).toEqual([8, 6, "x\n\ny"]);
    fs.appendFileSync(file, '\nconsole.log("updated");');
    expect((await run()).stdout).toContain("updated");
  } finally { fs.rmSync(root, { recursive: true, force: true }); }
});

it("keeps duplicate condition order, requires full ESM subpaths and suggests the CJS file", async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-conditions-"));
  try {
    const dep = path.join(root, "node_modules", "pkg");
    fs.mkdirSync(dep, { recursive: true });
    fs.writeFileSync(path.join(dep, "package.json"),
      '{"exports":{"import":"./bad.js","default":"./bad.js","import":"./chosen.cjs"}}');
    fs.writeFileSync(path.join(dep, "chosen.cjs"), "module.exports = 7;");
    fs.writeFileSync(path.join(root, "lib.js"), "module.exports = 8;");
    const entry = path.join(root, "main.mjs");
    fs.writeFileSync(entry, `
      import assert from "node:assert/strict";
      import number from "pkg";
      assert.equal(number, 7);
      await assert.rejects(import("./lib"), error =>
        error.code === "ERR_MODULE_NOT_FOUND" && error.message.includes('"./lib.js"'));
      await assert.rejects(Promise.resolve("import('node:path')").then(eval),
        { code: "ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING" });
    `);
    expect(await spawnCapture(process.execPath, [entry])).toEqual({ code: 0, stdout: "", stderr: "" });
  } finally { fs.rmSync(root, { recursive: true, force: true }); }
});

it("keeps loader context across next calls and checks microtasks between port messages", async () => {
  const first = `
    import { isInternalThread, parentPort, workerData } from "node:worker_threads";
    if (!isInternalThread || parentPort !== null || workerData !== null) throw Error("thread");
    export function resolve(s, c, next) {
      if (s !== "virtual:thing") return next(s);
      return { url: c.route, format: "commonjs", shortCircuit: true };
    }
    export function load(url, ctx, next) {
      if (url !== "virtual:mapped") return next(url);
      return { then(ok) { ok({ format:ctx.format, shortCircuit:true, source:'exports["dash-key"]=42;' }) } };
    }
  `;
  const second = `
    let port;
    export function initialize(p) { port = p; port.postMessage("ready"); }
    export function resolve(s, ctx, next) {
      if (s !== "virtual:thing") return next(s);
      port.postMessage("resolved");
      return next(s, { route:"virtual:mapped" });
    }
  `;
  const code = `
    import { MessageChannel } from "node:worker_threads";
    import { register } from "node:module";
    import { once } from "node:events";
    import assert from "node:assert/strict";
    const { port1, port2 } = new MessageChannel();
    const timeout = setTimeout(() => process.exit(2), 4000);
    const delivery = once(port1, "message").then(([m]) => {
      assert.equal(m, "ready");
      return once(port1, "message");
    });
    register("data:text/javascript,"+encodeURIComponent(${JSON.stringify(second)}),{data:port2,transferList:[port2]});
    const lib = await import("virtual:thing");
    assert.equal(lib["dash-key"],42);
    assert.equal(lib.default,lib["module.exports"]);
    assert.deepEqual(await delivery,["resolved"]);
    port1.close();
    clearTimeout(timeout);
    assert.throws(() => register("data:text/javascript,const%200=1"), SyntaxError);
  `;
  const result = await spawnCapture(process.execPath,
    ["--no-warnings", "--loader", "data:text/javascript," + encodeURIComponent(first), "--input-type=module", "-e", code]);
  expect(result).toEqual({ code: 0, stdout: "", stderr: "" });
});

it("chooses the eval grammar before executing and respects explicit input types", async () => {
  const script = await spawnCapture(process.execPath, [
    "-e", "let require, module, exports; console.log(this === globalThis)",
  ]);
  expect(script).toEqual({ code: 0, stdout: "true\n", stderr: "" });
  const module = await spawnCapture(process.execPath, [
    "-e", "await Promise.resolve(); console.log(typeof import.meta.resolve, typeof require)",
  ]);
  expect(module).toEqual({ code: 0, stdout: "function undefined\n", stderr: "" });
  const invalid = await spawnCapture(process.execPath, ["--input-type=commonjs", "-e", "import.meta.url"]);
  expect(invalid.code).toBe(1);
  expect(invalid.stderr).toContain("Cannot use 'import.meta' outside a module");
});

it("warns for detected modules in a typeless package and allows detection to be disabled", async () => {
  const file = FIXTURES + "/typeless/esm-syntax.js";
  const detected = await spawnCapture(process.execPath, [file]);
  expect(detected.code).toBe(0);
  expect(detected.stderr.match(/MODULE_TYPELESS_PACKAGE_JSON/g)?.length).toBe(1);
  const disabled = await spawnCapture(process.execPath, ["--no-experimental-detect-module", file]);
  expect(disabled.code).toBe(1);
  expect(disabled.stderr).toContain("Unexpected token 'export'");
});

it("inherits parsed NODE_OPTIONS in workers and respects explicit replacements", async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "lexe worker options "));
  try {
    const file = path.join(root, "preload with space.cjs");
    fs.writeFileSync(file, "globalThis.inherited = true");
    const result = await spawnCapture(process.execPath, ["-e", `
      const { Worker } = require("node:worker_threads");
      const inherited = process.env.NODE_OPTIONS;
      delete process.env.NODE_OPTIONS;
      function load(opts) {
        return new Promise((resolve, reject) => new Worker(
          'require("node:worker_threads").parentPort.postMessage(!!globalThis.inherited)',
          { eval: true, ...opts }
        ).on("message", resolve).on("error", reject));
      }
      Promise.all([load({}), load({ env: {} }), load({ env: { NODE_OPTIONS: inherited } })])
        .then(values => console.log(JSON.stringify(values)));
    `], { env: { ...process.env, NODE_OPTIONS: "--require " + JSON.stringify(file) } });
    expect(result.code).toBe(0);
    expect(JSON.parse(result.stdout)).toEqual([true, false, true]);
  } finally { fs.rmSync(root, { recursive: true, force: true }); }
});

it("rejects an unknown extension for module package entries and imports before evaluation", async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-ext-"));
  try {
    fs.writeFileSync(path.join(root, "package.json"), '{"type":"module"}');
    fs.writeFileSync(path.join(root, "file.unknown"), 'console.log("ran");');
    fs.writeFileSync(path.join(root, "import.mjs"), 'import "./file.unknown";');
    for (const file of ["file.unknown", "import.mjs"]) {
      const result = await spawnCapture(process.execPath, [path.join(root, file)]);
      expect(result.code).toBe(1);
      expect(result.stdout).toBe("");
      expect(result.stderr).toContain("ERR_UNKNOWN_FILE_EXTENSION");
    }
  } finally {
    fs.rmSync(root, { force: true, recursive: true });
  }
});

it("reuses a synchronous module whose dependency finished top-level await", async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-tla-reuse-"));
  try {
    fs.writeFileSync(path.join(root, "leaf.mjs"), 'export const value = await Promise.resolve({});');
    fs.writeFileSync(path.join(root, "parent.mjs"), 'export { value } from "./leaf.mjs";');
    fs.writeFileSync(path.join(root, "other.mjs"), 'export { value } from "./parent.mjs";');
    const entry = path.join(root, "main.mjs");
    fs.writeFileSync(entry, [
      'import { value } from "./parent.mjs";',
      'const other = await import("./other.mjs");',
      'console.log(value === other.value);',
    ].join("\n"));
    const { code, stdout, stderr } = await spawnCapture(process.execPath, [entry]);
    expect({ code, stdout, stderr }).toEqual({ code: 0, stdout: "true\n", stderr: "" });
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

it("reports deprecated package path segments before normalization without warning twice for a trailing map", async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-package-maps-"));
  try {
    fs.writeFileSync(path.join(root, "package.json"), JSON.stringify({
      name: "mapped",
      imports: {
        "#match/*": "./file.cjs",
        "#missing/*": { import: "./absent/*", require: "./file.cjs" },
      },
      exports: {
        "./double": ".//file.cjs",
        "./prefix*": "./file.cjs",
        "./tail*": "./file.cjs",
      },
    }));
    fs.writeFileSync(path.join(root, "file.cjs"), "module.exports = 42;");
    const entry = path.join(root, "entry.cjs");
    fs.writeFileSync(entry, `
      const assert = require("node:assert/strict");
      const warnings = [];
      process.on("warning", warning => {
        assert.ok(warning.stack.includes(warning.message));
        warnings.push(warning.code);
      });
      for (const key of ["mapped/double", "mapped/prefix/value", "#match/x//y", "mapped/tail/"]) {
        assert.equal(require(key), 42);
      }
      require.resolve("mapped/tail/");
      assert.throws(() => require("#match/x/"), { code: "ERR_INVALID_MODULE_SPECIFIER" });
      assert.rejects(import("#missing//x"), error => {
        assert.equal(error.code, "ERR_MODULE_NOT_FOUND");
        assert.doesNotMatch(error.message, /Did you mean to import/);
        return true;
      });
      process.on("exit", () => console.log(warnings.join(",")));
    `);
    const result = await spawnCapture(process.execPath, ["--no-warnings", entry]);
    expect(result).toEqual({ code: 0, stdout: "DEP0166,DEP0166,DEP0166,DEP0155,DEP0166\n", stderr: "" });
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
