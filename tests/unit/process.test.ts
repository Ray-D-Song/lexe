import assert from "node:assert/strict";
import { parseEnv } from "node:util";
import { spawn } from "node:child_process";
import { once as eventOnce } from "node:events";
import process from "node:process";

import defaultImport from "node:process";
import legacyImport from "process";
import {
  chdir as namedChdir,
  cwd as namedCwd,
  id as namedId,
  pid as namedPid,
} from "node:process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { basename, join } from "node:path";
import { tmpdir } from "node:os";
import { spawnCapture } from "./test-utils";

it("applies --disable-proto in the main realm, vm contexts, and inherited workers", async () => {
  for (const mode of ["delete", "throw"]) {
    const run = await spawnCapture(process.execPath, ["--disable-proto=" + mode, "-e", `
      const { Worker } = require("node:worker_threads");
      function check() {
        if (!Object.hasOwn(Object.prototype, "__proto__")) return "delete";
        try { ({}).__proto__ = {}; } catch (err) {
          if (err.code === "ERR_PROTO_ACCESS") {
            try { return ({}).__proto__; } catch (read) { if (read.code === err.code) return "throw"; }
          }
        }
        throw Error("unexpected prototype access");
      }
      const expr = "(" + check + ")()";
      console.log(check(), require("node:vm").runInNewContext(expr));
      new Worker("require('worker_threads').parentPort.postMessage(" + expr + ")", { eval: true })
        .once("message", value => console.log(value));
    `]);
    expect(run).toEqual({ code: 0, stdout: `${mode} ${mode}\n${mode}\n`, stderr: "" });
  }
  expect((await spawnCapture(process.execPath, ["--disable-proto=invalid", "-e", ""])).code).toBe(9);
});

it("keeps frozen intrinsic methods immutable while allowing instance overrides", async () => {
  const run = await spawnCapture(process.execPath, ["--no-warnings", "--frozen-intrinsics", "-e", `
    "use strict";
    const assert = require("node:assert/strict");
    assert.ok(Object.isFrozen(Object.prototype.toString));
    assert.throws(() => { Object.prototype.toString = () => ""; }, TypeError);
    assert.throws(() => { globalThis.globalThis = null; }, TypeError);
    assert.throws(() => { console.log = null; }, TypeError);
    const x = {};
    x.toString = () => "own";
    assert.equal(String(x), "own");
    assert.deepEqual(Object.keys(x), ["toString"]);
  `]);
  expect(run).toEqual({ code: 0, stdout: "", stderr: "" });
});

it("separates CLI network defaults and Worker overrides", async () => {
  const run = await spawnCapture(process.execPath, [
    "--dns-result-order=ipv6first", "--no-network-family-autoselection",
    "--network-family-autoselection-attempt-timeout=123", "--no-experimental-websocket", "-e", `
      const { Worker } = require("node:worker_threads");
      function show() {
        const net = require("node:net");
        return [require("node:dns").getDefaultResultOrder(), require("node:dns/promises").getDefaultResultOrder(),
          net.getDefaultAutoSelectFamily(), net.getDefaultAutoSelectFamilyAttemptTimeout(),
          typeof WebSocket, typeof CloseEvent].join(" ");
      }
      new Worker("require('worker_threads').parentPort.postMessage((" + show + ")())", {
        eval: true, execArgv: ["--dns-result-order=ipv4first", "--network-family-autoselection-attempt-timeout=20"],
      }).once("message", value => { console.log(value); console.log(show()); });
    `,
  ]);
  expect(run).toEqual({ code: 0, stdout: "ipv4first ipv4first true 20 function function\nipv6first ipv6first false 123 undefined undefined\n", stderr: "" });
});

it("exits cleanly when the reader of --help closes its pipe early", async () => {
  const child = spawn(process.execPath, ["--help"]);
  const closed = eventOnce(child, "close");
  child.stdout.destroy();
  expect(await closed).toEqual([0, null]);
});

it("warns on late rejection handling with the original rejection ID unless a listener handles it", async () => {
  const run = await spawnCapture(process.execPath, ["--unhandled-rejections=warn", "--no-warnings", "-e", `
    process.on("warning", warning => {
      if (warning.message.includes("rejection id:"))
        console.log(warning.name, warning.message.match(/rejection id: (\\d+)/)[1]);
    });
    const first = Promise.reject(Symbol()), second = Promise.reject(42);
    setImmediate(() => {
      first.catch(() => {});
      setImmediate(() => {
        process.on("rejectionHandled", promise => console.log("handled", promise === second));
        second.catch(() => {});
      });
    });
  `]);
  expect(run).toEqual({ code: 0, stderr: "", stdout: [
    "UnhandledPromiseRejectionWarning 1", "UnhandledPromiseRejectionWarning 2",
    "PromiseRejectionHandledWarning 1", "handled true", "",
  ].join("\n") });
});

it("does not run pending callbacks after the synchronous exit event", async () => {
  const run = await spawnCapture(process.execPath, ["--expose-gc", "-e", `
    const registry = new FinalizationRegistry(() => console.log("cleanup"));
    process.on("exit", () => {
      console.log("exit");
      registry.register({});
      gc();
      process.nextTick(() => console.log("tick"));
      Promise.resolve().then(() => console.log("then"));
    });
  `]);
  expect(run).toEqual({ code: 0, stdout: "exit\n", stderr: "" });
});

it("node:process should be the same as process", () => {
  expect(defaultImport).toStrictEqual(legacyImport);
});

const {
  env,
  cwd,
  chdir,
  argv0,
  argv,
  platform,
  arch,
  hrtime,
  release,
  version,
  versions,
  exit,
  on,
  once,
  off,
  emit,
  pid,
  id,
} = defaultImport;

it("traces environment operations and call sites without printing their values", async () => {
  const script = [
    'process.env.LEXE_TRACE_CHECK = "hidden-value";',
    'void process.env.LEXE_TRACE_CHECK;',
    '"LEXE_TRACE_CHECK" in process.env;',
    'delete process.env.LEXE_TRACE_CHECK;',
  ].join("\n");
  const { code, stderr } = await spawnCapture(process.execPath, ["--trace-env-js-stack", "-e", script]);
  expect(code).toBe(0);
  for (const action of ["set", "get", "query", "delete"]) {
    expect(stderr).toContain(`[--trace-env] ${action} "LEXE_TRACE_CHECK"`);
  }
  expect(stderr).toContain("[eval]:2:18");
  expect(stderr).not.toContain("hidden-value");
});

it("should have a process env", () => {
  expect(env).toEqual(process.env);
});

it("should have a process cwd", () => {
  expect(cwd()).toEqual(process.cwd());
});

describe("process.pid", () => {
  it("is a positive integer equal to process.id", () => {
    expect(typeof process.pid).toBe("number");
    expect(Number.isInteger(process.pid)).toBeTruthy();
    expect(process.pid).toBeGreaterThan(0);
    expect(process.pid).toBe(process.id);
    expect(pid).toBe(process.pid);
    expect(id).toBe(process.id);
    expect(namedPid).toBe(process.pid);
    expect(namedId).toBe(process.id);
  });

  it("is enumerable, non-writable, configurable (Node-compatible descriptor)", () => {
    const desc = Object.getOwnPropertyDescriptor(process, "pid");
    expect(desc).toBeDefined();
    expect(desc!.enumerable).toBe(true);
    expect(desc!.writable).toBe(false);
    expect(desc!.configurable).toBe(true);
    const original = process.pid;
    try {
      // @ts-expect-error pid is readonly
      process.pid = original + 1;
    } catch {
      // Strict-mode / QuickJS throw TypeError on non-writable assignment.
    }
    expect(process.pid).toBe(original);
  });

  it("keeps process.id as a writable legacy data property", () => {
    const desc = Object.getOwnPropertyDescriptor(process, "id");
    expect(desc).toBeDefined();
    expect(desc!.writable).toBe(true);
    expect(desc!.enumerable).toBe(true);
    const original = process.id;
    process.id = original + 1;
    expect(process.id).toBe(original + 1);
    process.id = original;
    expect(process.id).toBe(original);
    // pid is independent of later id writes after init
    expect(process.pid).toBe(original);
  });
});

describe("process.chdir", () => {
  it("changes and restores the process cwd (absolute and relative)", () => {
    const original = process.cwd();
    const tempRoot = join(original, `.chdir-test-${process.pid}-${Date.now()}`);
    const child = join(tempRoot, "child");
    mkdirSync(child, { recursive: true });

    try {
      chdir(original);
      expect(cwd()).toBe(original);

      process.chdir(tempRoot);
      expect(process.cwd()).toBe(tempRoot);
      expect(namedCwd()).toBe(tempRoot);

      process.chdir("child");
      expect(process.cwd()).toBe(child);

      process.chdir("..");
      expect(process.cwd()).toBe(tempRoot);

      namedChdir(original);
      expect(process.cwd()).toBe(original);
    } finally {
      try {
        process.chdir(original);
      } catch {
        // ignore restore failure so cleanup still runs
      }
      rmSync(tempRoot, { recursive: true, force: true });
    }
  });

  it("throws ENOENT for missing paths with code/path/syscall", () => {
    const original = process.cwd();
    const missing = join(original, `.chdir-missing-${process.pid}-${Date.now()}`);
    try {
      process.chdir(missing);
      throw new Error("expected chdir to throw");
    } catch (err: any) {
      expect(err.code).toBe("ENOENT");
      expect(err.path).toBe(original);
      expect(err.dest).toBe(missing);
      expect(err.syscall).toBe("chdir");
      expect(String(err.message)).toContain("ENOENT");
      expect(String(err.message)).toContain("chdir");
    } finally {
      process.chdir(original);
    }
  });

  it("throws ENOTDIR when path is a file", () => {
    const original = process.cwd();
    const filePath = join(original, `.chdir-file-${process.pid}-${Date.now()}`);
    writeFileSync(filePath, "not-a-dir");
    try {
      process.chdir(filePath);
      throw new Error("expected chdir to throw");
    } catch (err: any) {
      // Node uses ENOTDIR; some platforms may report a related code.
      expect(["ENOTDIR", "ENOENT", "EINVAL", "UNKNOWN"]).toContain(err.code);
      expect(err.path).toBe(original);
      expect(err.dest).toBe(filePath);
      expect(err.syscall).toBe("chdir");
    } finally {
      try {
        process.chdir(original);
      } catch {
        // ignore
      }
      rmSync(filePath, { force: true });
    }
  });

  it("throws TypeError for non-string directory arguments", () => {
    const original = process.cwd();
    try {
      // @ts-expect-error intentional invalid arg
      expect(() => process.chdir(undefined)).toThrow(TypeError);
      // @ts-expect-error intentional invalid arg
      expect(() => process.chdir(42)).toThrow(TypeError);
      // @ts-expect-error intentional invalid arg
      expect(() => process.chdir({})).toThrow(TypeError);
      // @ts-expect-error intentional invalid arg
      expect(() => process.chdir()).toThrow(TypeError);
    } finally {
      process.chdir(original);
    }
  });
});

it("should have a process argv0", () => {
  expect(argv0).toEqual(process.argv0);
});

it("should have a process argv", () => {
  expect(argv).toEqual(process.argv);
});

it("should have a process platform", () => {
  expect(platform).toEqual(process.platform);
});

it("should have a process arch", () => {
  expect(arch).toEqual(process.arch);
});

it("should have a process hrtime", () => {
  expect(hrtime.bigint() > 0).toBeTruthy();
});

it("should have a process release", () => {
  expect(release).toEqual(process.release);
});

it("should have a process version", () => {
  expect(version).toEqual(process.version);
});

it("should have a process versions", () => {
  expect(versions).toEqual(process.versions);
});

it("should have a process exit", () => {
  expect(exit).toEqual(process.exit);
});

describe("Node compat identity", () => {
  it("should advertise Node 24.3.0 identity", () => {
    expect(process.version).toBe("v24.3.0");
    expect(process.versions.node).toBe("24.3.0");
    expect(typeof process.versions.lexe).toBe("string");
    expect(process.versions.lexe.length > 0).toBeTruthy();
    expect(process.release.name).toBe("lexe");
    expect(typeof process.versions.quickjs).toBe("string");
    const vars = process.config.variables;
    expect(vars.node_use_amaro).toBe(true);
    expect(process.versions.amaro).toBeUndefined();
    expect("node_builtin_shareable_builtins" in vars && Array.isArray(vars.node_builtin_shareable_builtins)).toBe(true);
    expect(Object.keys(process.versions)[0]).toBe("node");
    for (const prop of ["version", "versions", "release", "moduleLoadList"]) {
      const descriptor = Object.getOwnPropertyDescriptor(process, prop)!;
      expect(descriptor.writable).toBe(false);
      expect(descriptor.configurable).toBe(true);
    }
  });
});

describe("EventEmitter methods", () => {
  it("should register, emit, and remove listeners with on/once/off/emit", () => {
    const seen: number[] = [];
    const listener = (n: number) => {
      seen.push(n);
    };

    process.on("compat-test", listener);
    process.emit("compat-test", 1);
    process.off("compat-test", listener);
    process.emit("compat-test", 2);
    expect(seen).toEqual([1]);
  });

  it("once should only fire once", () => {
    let count = 0;
    process.once("compat-once", () => {
      count += 1;
    });
    process.emit("compat-once");
    process.emit("compat-once");
    expect(count).toBe(1);
  });

  it("process.exit should emit exit synchronously before terminating", async () => {
    const { code, stderr } = await spawnCapture(process.argv[0], [
      "-e",
      `
        process.on("exit", (code) => {
          console.error("exit:" + code);
        });
        process.exit(42);
      `,
    ]);
    expect(code).toBe(42);
    expect(stderr).toContain("exit:42");
  });

  it("should not expose internal test helpers on process", () => {
    expect((process as any).__emitExit).toBeUndefined();
    expect(Object.keys(process).includes("__emitExit")).toBeFalsy();
  });

  it("EventEmitter methods should not be own enumerable properties", () => {
    expect(Object.prototype.hasOwnProperty.call(process, "on")).toBeFalsy();
    expect(Object.keys(process).includes("on")).toBeFalsy();
    expect(typeof process.on).toBe("function");
  });

  it("dynamic import should ignore user-added enumerable process fields", async () => {
    (process as any).userField = 123;
    try {
      const mod = await import("process");
      expect(mod.default).toBe(process);
      expect((mod as any).userField).toBeUndefined();
      expect(mod.on).toBe(process.on);
    } finally {
      delete (process as any).userField;
    }
  });

  it("global process and node:process should share event methods", () => {
    expect(process.on).toBe(on);
    expect(process.once).toBe(once);
    expect(process.off).toBe(off);
    expect(process.emit).toBe(emit);
    expect(defaultImport.on).toBe(process.on);
    expect(defaultImport).toBe(process);
    expect(globalThis.process).toBe(process);
  });
});

describe("unhandledRejection timing", () => {
  it("should not emit unhandledRejection when catch attaches in the same turn", async () => {
    let seen = 0;
    const listener = () => {
      seen += 1;
    };
    process.on("unhandledRejection", listener);
    try {
      const p = Promise.reject(new Error("handled"));
      p.catch(() => {});
      await new Promise((r) => setImmediate(r));
      expect(seen).toBe(0);
    } finally {
      process.off("unhandledRejection", listener);
    }
  });

  it("should emit unhandledRejection for truly unhandled rejections", async () => {
    let seen = 0;
    const listener = () => {
      seen += 1;
    };
    process.on("unhandledRejection", listener);
    try {
      Promise.reject(new Error("unhandled"));
      await new Promise((r) => setImmediate(r));
      expect(seen).toBe(1);
    } finally {
      process.off("unhandledRejection", listener);
    }
  });

  it("should not leak rejection tracker helpers on globalThis", () => {
    expect((globalThis as any).__lexeRejectionPending).toBeUndefined();
    expect((globalThis as any).__lexeRejectionSchedule).toBeUndefined();
  });
});

describe("process lifecycle drain", () => {
  it("emits exit on natural drain without process.exit", async () => {
    const { code, stderr } = await spawnCapture(process.argv[0], [
      "-e",
      `process.on("exit", (c) => { console.error("exit:" + c); });`,
    ]);
    expect(code).toBe(0);
    expect(stderr).toContain("exit:0");
  });

  it("emits beforeExit when the loop would otherwise drain", async () => {
    const { code, stderr } = await spawnCapture(process.argv[0], [
      "-e",
      `
        let sawBeforeExit = false;
        process.on("beforeExit", () => { sawBeforeExit = true; });
        process.on("exit", () => {
          console.error("beforeExit:" + sawBeforeExit);
        });
      `,
    ]);
    expect(code).toBe(0);
    expect(stderr).toContain("beforeExit:true");
  });

  it("waits for referenced timers before exit", async () => {
    const start = Date.now();
    const { code, stderr } = await spawnCapture(process.argv[0], [
      "-e",
      `
        process.on("exit", (c) => console.error("exit:" + c));
        setTimeout(() => {}, 80).ref();
      `,
    ]);
    expect(code).toBe(0);
    expect(stderr).toContain("exit:0");
    expect(Date.now() - start).toBeGreaterThanOrEqual(40);
  });
});

describe("extended Node process APIs", () => {
  it("tracks each pending fs.open until its callback", async () => {
    const fs = require("node:fs");
    const count = () => process.getActiveResourcesInfo().filter(name => name === "FSReqCallback").length;
    const before = count();
    const pending = [1, 2, 3].map(() => new Promise<void>((resolve, reject) => {
      fs.open(process.execPath, "r", (err: Error | null, fd: number) => {
        if (err) return reject(err);
        fs.closeSync(fd);
        resolve();
      });
    }));
    expect(count()).toBe(before + pending.length);
    await Promise.all(pending);
    expect(count()).toBe(before);
  });

  it("exposes execPath, execArgv, ppid, uptime, title, config, features, allowedNodeEnvironmentFlags", async () => {
    expect(typeof process.execPath).toBe("string");
    expect(process.execPath.length).toBeGreaterThan(0);
    expect(Array.isArray(process.execArgv)).toBe(true);
    expect(typeof process.ppid).toBe("number");
    expect(process.ppid).toBeGreaterThanOrEqual(0);
    const ppidDesc = Object.getOwnPropertyDescriptor(process, "ppid");
    expect(ppidDesc?.enumerable).toBe(true);
    expect(ppidDesc?.writable).toBe(true);
    for (const key of ["platform", "arch", "argv0", "features", "config"] as const) {
      expect(Object.getOwnPropertyDescriptor(process, key)?.writable).toBe(false);
    }
    for (const key of ["stdout", "stderr", "stdin", "report", "allowedNodeEnvironmentFlags", "finalization"] as const) {
      const desc = Object.getOwnPropertyDescriptor(process, key);
      expect(desc?.get?.call(process)).toBe(process[key]);
    }

    expect(typeof process.uptime()).toBe("number");
    expect(process.uptime()).toBeGreaterThanOrEqual(0);

    const oldTitle = process.title;
    try {
      process.title = "lexe-test-title";
      expect(Object.getOwnPropertyDescriptor(process, "title")).toEqual({
        value: "lexe-test-title", writable: true, configurable: true, enumerable: true,
      });
      const child = Object.create(process);
      child.title = "child";
      expect(child.title).toBe("child");
      expect(process.title).toBe("lexe-test-title");
      Object.defineProperty(process, "title", { value: 42, writable: false });
      expect(process.title).toBe("42");
      expect(Reflect.set(process, "title", "ignored")).toBe(false);
    } finally {
      Object.defineProperty(process, "title", { value: oldTitle, writable: true });
    }

    expect(typeof process.config).toBe("object");
    expect(typeof process.config.variables).toBe("object");
    expect(Object.isFrozen(process.config)).toBe(true);
    expect(Object.isFrozen(process.config.variables)).toBe(true);
    expect(process.features.tls).toBe(true);
    expect(process.allowedNodeEnvironmentFlags instanceof Set).toBe(true);
    expect(process.allowedNodeEnvironmentFlags.has("--no-warnings")).toBe(true);
    expect(process.allowedNodeEnvironmentFlags.has("--permission")).toBe(true);

    const { code, stdout } = await spawnCapture(process.argv[0], [
      "--no-warnings",
      "--enable-source-maps",
      "-e",
      "console.log(JSON.stringify({ execArgv: process.execArgv, sm: process.sourceMapsEnabled }))",
    ]);
    expect(code).toBe(0);
    expect(JSON.parse(stdout.trim())).toEqual({
      execArgv: ["--no-warnings", "--enable-source-maps", "-e",
        "console.log(JSON.stringify({ execArgv: process.execArgv, sm: process.sourceMapsEnabled }))"],
      sm: true,
    });
  });

  it("keeps the TypeScript build capability when a flag disables stripping", async () => {
    const { code, stdout } = await spawnCapture(process.execPath, [
      "--no-experimental-strip-types", "-e",
      "console.log(process.config.variables.node_use_amaro, process.features.typescript, typeof require('node:module').stripTypeScriptTypes)",
    ]);
    expect(code).toBe(0);
    expect(stdout.trim()).toBe("true false function");
  });

  it("captures deprecation policy before dispatching warnings on the next tick", async () => {
    const { code, stdout, stderr } = await spawnCapture(process.argv[0], ["-e", `
      const seen = [];
      process.on("warning", w => seen.push([w.name, w.code, w.detail]));
      process.once("uncaughtException", err => seen.push(err.message));
      process.noDeprecation = true;
      process.emitWarning("hidden", "DeprecationWarning");
      process.noDeprecation = false;
      process.emitWarning("shown", { code: "TEST", detail: "details" });
      process.throwDeprecation = true;
      process.emitWarning("thrown", { type: "DeprecationWarning" });
      process.throwDeprecation = false;
      seen.push("sync");
      setImmediate(() => console.log(JSON.stringify(seen)));
    `]);
    expect(code).toBe(0);
    expect(stderr).not.toContain("hidden");
    expect(stderr).toContain("Warning: shown");
    expect(stderr).toContain("Use `" + basename(process.argv[0], ".exe") + " --trace-warnings ...`");
    expect(JSON.parse(stdout)).toEqual(["sync", ["Warning", "TEST", "details"], "thrown"]);
    expect(() => process.emitWarning(1 as any)).toThrow(TypeError);
  });

  it("reports memoryUsage(), memoryUsage.rss(), cpuUsage(), resourceUsage(), constrainedMemory(), availableMemory()", () => {
    const mem = process.memoryUsage();
    expect(mem.rss).toBeGreaterThan(0);
    expect(mem.heapTotal).toBeGreaterThan(0);
    expect(mem.heapUsed).toBeGreaterThan(0);
    expect(typeof mem.external).toBe("number");
    expect(typeof mem.arrayBuffers).toBe("number");
    expect(process.memoryUsage.rss()).toBeGreaterThan(0);

    const c1 = process.cpuUsage();
    expect(c1.user).toBeGreaterThanOrEqual(0);
    expect(c1.system).toBeGreaterThanOrEqual(0);
    const c2 = process.cpuUsage(c1);
    expect(c2.user).toBeGreaterThanOrEqual(0);
    expect(c2.system).toBeGreaterThanOrEqual(0);
    expect(() => process.cpuUsage("bad" as any)).toThrow();
    expect(() => process.cpuUsage({ user: -1, system: 0 })).toThrow();

    const ru = process.resourceUsage();
    for (const key of [
      "userCPUTime",
      "systemCPUTime",
      "maxRSS",
      "minorPageFault",
      "majorPageFault",
      "voluntaryContextSwitches",
      "involuntaryContextSwitches",
    ]) {
      expect(typeof (ru as any)[key]).toBe("number");
    }

    expect(typeof process.constrainedMemory()).toBe("number");
    expect(process.constrainedMemory()).toBeGreaterThanOrEqual(0);
    expect(typeof process.availableMemory()).toBe("number");
    expect(process.availableMemory()).toBeGreaterThanOrEqual(0);
  });

  it("supports umask(), ref/unref helpers, getActiveResourcesInfo(), and synced sourceMapsEnabled", () => {
    const origMask = process.umask();
    try {
      const prev1 = process.umask(0o027);
      expect(prev1).toBe(origMask);
      expect(process.umask()).toBe(0o027);
      const prev2 = process.umask("022");
      expect(prev2).toBe(0o027);
      expect(process.umask()).toBe(0o022);
    } finally {
      process.umask(origMask);
    }
    expect(() => process.umask("not-octal")).toThrow();

    let refCalls = 0;
    let unrefCalls = 0;
    const handle = {
      ref() {
        refCalls += 1;
      },
      unref() {
        unrefCalls += 1;
      },
    };
    process.ref(handle);
    process.unref(handle);
    process.ref(null);
    process.unref(123);
    expect(refCalls).toBe(1);
    expect(unrefCalls).toBe(1);

    const timer = setTimeout(() => {}, 5000);
    try {
      const active = process.getActiveResourcesInfo();
      expect(Array.isArray(active)).toBe(true);
      expect(active.length).toBeGreaterThan(0);
    } finally {
      clearTimeout(timer);
    }

    const req = createRequire(import.meta.url);
    const mod = req("node:module");
    const origSm = process.sourceMapsEnabled;
    try {
      process.setSourceMapsEnabled(true);
      expect(process.sourceMapsEnabled).toBe(true);
      expect({ ...mod.getSourceMapsSupport() }).toEqual({
        enabled: true, nodeModules: true, generatedCode: true,
      });
      mod.setSourceMapsSupport(false);
      expect(process.sourceMapsEnabled).toBe(false);
      expect(() => process.setSourceMapsEnabled("yes" as any)).toThrow();
    } finally {
      process.setSourceMapsEnabled(origSm);
    }
  });

  it("shares dotenv handling across parseEnv, loadEnvFile, and the CLI", async () => {
    const file = join(tmpdir(), `lexe-env-shared-${process.pid}-${Date.now()}.env`);
    const source = [
      "LEXE_DOT_EMPTY=",
      "LEXE_DOT_QUOTED=''",
      "LEXE_DOT_REFRESH=old",
      "LEXE_DOT_REFRESH=new#trailing",
      'export LEXE_DOT_MULTI="值\nline\\nend\\t"',
      'LEXE_DOT_INCOMPLETE="',
      "LEXE_DOT_LAST=value",
    ].join("\r\n");
    const expected = {
      LEXE_DOT_EMPTY: "", LEXE_DOT_QUOTED: "", LEXE_DOT_REFRESH: "new",
      LEXE_DOT_MULTI: "值\nline\nend\\t", LEXE_DOT_INCOMPLETE: '"', LEXE_DOT_LAST: "value",
    };
    writeFileSync(file, source);
    try {
      assert.deepEqual(parseEnv(source), expected);
      const run = await spawnCapture(process.execPath, ["--env-file", file, "-e",
        `console.log(JSON.stringify(${JSON.stringify(Object.keys(expected))}.map(key => process.env[key])))`,
      ]);
      expect(run.code).toBe(0);
      assert.deepEqual(JSON.parse(run.stdout), Object.values(expected));
      process.loadEnvFile(file);
      for (const [key, value] of Object.entries(expected)) expect(process.env[key]).toBe(value);
    } finally {
      for (const key of Object.keys(expected)) delete process.env[key];
      rmSync(file, { force: true });
    }
  });

  it("loads .env files without overwriting existing env vars and throws ENOENT when missing", () => {
    const envPath = join(tmpdir(), `lexe-env-${process.pid}-${Date.now()}.env`);
    writeFileSync(
      envPath,
      [
        "# leading comment",
        "LEXE_TEST_PLAIN=hello # inline comment",
        'export LEXE_TEST_EXPORTED="line1\\nline2"',
        "LEXE_TEST_SINGLE='literal # not comment'",
        "LEXE_TEST_EXISTING=from-file",
      ].join("\n")
    );
    process.env.LEXE_TEST_EXISTING = "already-set";
    try {
      process.loadEnvFile(envPath);
      expect(process.env.LEXE_TEST_PLAIN).toBe("hello");
      expect(process.env.LEXE_TEST_EXPORTED).toBe("line1\nline2");
      expect(process.env.LEXE_TEST_SINGLE).toBe("literal # not comment");
      expect(process.env.LEXE_TEST_EXISTING).toBe("already-set");
    } finally {
      delete process.env.LEXE_TEST_PLAIN;
      delete process.env.LEXE_TEST_EXPORTED;
      delete process.env.LEXE_TEST_SINGLE;
      delete process.env.LEXE_TEST_EXISTING;
      rmSync(envPath, { force: true });
    }

    let missingErr: any;
    try {
      process.loadEnvFile(envPath + ".missing");
    } catch (e) {
      missingErr = e;
    }
    expect(missingErr?.code).toBe("ENOENT");
    expect(missingErr?.syscall).toBe("open");
  });

  it("supports report.getReport() and report.writeReport()", () => {
    const reportObj = process.report.getReport(new Error("sample-err"));
    expect(reportObj.header.reportVersion).toBe(5);
    expect(reportObj.header.nodejsVersion).toBe(process.version);
    expect(reportObj.javascriptStack.message).toContain("sample-err");
    expect(typeof reportObj.resourceUsage.maxRSS).toBe("number");

    const outPath = join(tmpdir(), `lexe-report-${process.pid}-${Date.now()}.json`);
    try {
      const written = process.report.writeReport(outPath);
      expect(written).toBe(outPath);
      const parsed = JSON.parse(readFileSync(outPath, "utf8"));
      expect(parsed.header.trigger).toBe("WriteReport");
      expect(parsed.header.filename).toBe(outPath);
    } finally {
      rmSync(outPath, { force: true });
    }
  });

  it("supports setUncaughtExceptionCaptureCallback and finalization in subprocesses", async () => {
    expect(process.hasUncaughtExceptionCaptureCallback()).toBe(false);
    expect(() => process.setUncaughtExceptionCaptureCallback("bad" as any)).toThrow();
    const dummy = () => {};
    process.setUncaughtExceptionCaptureCallback(dummy);
    expect(process.hasUncaughtExceptionCaptureCallback()).toBe(true);
    let dupErr: any;
    try {
      process.setUncaughtExceptionCaptureCallback(() => {});
    } catch (e) {
      dupErr = e;
    }
    expect(dupErr?.code).toBe("ERR_UNCAUGHT_EXCEPTION_CAPTURE_ALREADY_SET");
    process.setUncaughtExceptionCaptureCallback(null);
    expect(process.hasUncaughtExceptionCaptureCallback()).toBe(false);

    const syncCap = await spawnCapture(process.argv[0], [
      "-e",
      `
        process.setUncaughtExceptionCaptureCallback((err) => {
          console.log("sync-captured:" + err.message);
        });
        throw new Error("boom-sync");
      `,
    ]);
    expect(syncCap.code).toBe(0);
    expect(syncCap.stdout.trim()).toBe("sync-captured:boom-sync");

    const asyncCap = await spawnCapture(process.argv[0], [
      "-e",
      `
        process.setUncaughtExceptionCaptureCallback((err) => {
          console.log("async-captured:" + err.message);
        });
        setTimeout(() => { throw new Error("boom-async"); }, 10);
      `,
    ]);
    expect(asyncCap.code).toBe(0);
    expect(asyncCap.stdout.trim()).toBe("async-captured:boom-async");

    const finRes = await spawnCapture(process.argv[0], [
      "-e",
      `
        const events = [];
        const a = { name: "a" };
        const b = { name: "b" };
        const c = { name: "c" };
        process.finalization.register(a, (t, ev) => events.push(t.name + ":" + ev));
        process.finalization.registerBeforeExit(b, (t, ev) => events.push(t.name + ":" + ev));
        process.finalization.register(c, (t, ev) => events.push(t.name + ":" + ev));
        process.finalization.unregister(c);
        process.on("exit", () => console.error("fin:" + events.join(",")));
      `,
    ]);
    expect(finRes.code).toBe(0);
    expect(finRes.stderr).toContain("fin:");
    expect(finRes.stderr).toContain("b:beforeExit");
    expect(finRes.stderr).not.toContain("b:exit");
    expect(finRes.stderr).toContain("a:exit");
    expect(finRes.stderr).not.toContain("c:");
  });

  it("exposes process.permission only under --permission and enforces fs/child restrictions", async () => {
    expect(process.permission).toBeUndefined();

    const dir = join(tmpdir(), `lexe-perm-${process.pid}-${Date.now()}`);
    mkdirSync(dir, { recursive: true });
    const allowedFile = join(dir, "ok.txt");
    const deniedFile = join(tmpdir(), `lexe-perm-denied-${process.pid}-${Date.now()}.txt`);
    writeFileSync(allowedFile, "allowed-content");
    writeFileSync(deniedFile, "denied-content");

    try {
      const { code, stdout } = await spawnCapture(process.argv[0], [
        "--permission",
        `--allow-fs-read=${dir}`,
        "-e",
        `
          const fs = require("node:fs");
          const cp = require("node:child_process");
          const out = {
            hasReadOk: process.permission.has("fs.read", ${JSON.stringify(allowedFile)}),
            hasReadDenied: process.permission.has("fs.read", ${JSON.stringify(deniedFile)}),
            hasWrite: process.permission.has("fs.write", ${JSON.stringify(allowedFile)}),
            hasChild: process.permission.has("child"),
            readOk: fs.readFileSync(${JSON.stringify(allowedFile)}, "utf8"),
            readDeniedCode: null,
            writeDeniedCode: null,
            childDeniedCode: null,
          };
          try { fs.readFileSync(${JSON.stringify(deniedFile)}, "utf8"); } catch (e) { out.readDeniedCode = e.code; }
          try { process.loadEnvFile(${JSON.stringify(deniedFile)}); } catch (e) { out.envDeniedCode = e.code; }
          try { fs.writeFileSync(${JSON.stringify(allowedFile)}, "nope"); } catch (e) { out.writeDeniedCode = e.code; }
          try { cp.spawn("echo", ["hi"]); } catch (e) { out.childDeniedCode = e.code; }
          const parent = Buffer.from(${JSON.stringify(tmpdir())});
          try { fs.readdirSync(parent); } catch (e) { out.listDeniedCode = e.code; }
          fs.readdir(parent, (err) => {
            out.listDeniedCallback = err?.code;
            console.log(JSON.stringify(out));
          });
        `,
      ]);
      expect(code).toBe(0);
      expect(JSON.parse(stdout.trim())).toEqual({
        hasReadOk: true,
        hasReadDenied: false,
        hasWrite: false,
        hasChild: false,
        readOk: "allowed-content",
        readDeniedCode: "ERR_ACCESS_DENIED",
        envDeniedCode: "ERR_ACCESS_DENIED",
        writeDeniedCode: "ERR_ACCESS_DENIED",
        listDeniedCode: "ERR_ACCESS_DENIED",
        listDeniedCallback: "ERR_ACCESS_DENIED",
        childDeniedCode: "ERR_ACCESS_DENIED",
      });
    } finally {
      rmSync(dir, { recursive: true, force: true });
      rmSync(deniedFile, { force: true });
    }
  });

  it("supports process.getBuiltinModule for ordinary, node:-prefixed, and missing modules", () => {
    const fsMod = process.getBuiltinModule("fs");
    const nodeFsMod = process.getBuiltinModule("node:fs");
    expect(typeof fsMod.readFileSync).toBe("function");
    expect(nodeFsMod).toBe(fsMod);
    const seaMod = process.getBuiltinModule("node:sea");
    expect(typeof seaMod.isSea).toBe("function");
    expect(process.getBuiltinModule("sea")).toBeUndefined();
    expect(process.getBuiltinModule("nonexistent-builtin")).toBeUndefined();
    assert.throws(() => process.getBuiltinModule(123 as any), { code: "ERR_INVALID_ARG_TYPE" });
  });
});

describe("Node process contracts", () => {
  it("keeps an independent environment snapshot and rejects non-string keys", () => {
    const key = "LEXE_ENV_SNAPSHOT_" + process.pid;
    const symbol = Symbol("env");
    try {
      process.env[key] = "initial";
      const copy = structuredClone({ first: process.env, second: process.env });
      process.env[key] = "updated";
      expect(copy.first).toBe(copy.second);
      expect(copy.first[key]).toBe("initial");
      expect(process.env.hasOwnProperty).toBe(Object.prototype.hasOwnProperty);
      assert.throws(() => ((process.env as any)[symbol] = 1), TypeError);
      assert.throws(() => ((process.env as any)[key] = symbol), TypeError);
      assert.throws(() => structuredClone(new Proxy({}, {})), { name: "DataCloneError" });
    } finally {
      delete process.env[key];
    }
  });

  it("normalizes elapsed time, resource arguments and signal errors", () => {
    const start = process.hrtime();
    const elapsed = process.hrtime([start[0], 999_999_999]);
    expect(elapsed[1] >= 0 && elapsed[1] < 1e9).toBe(true);
    assert.throws(() => process.hrtime([] as any), { code: "ERR_OUT_OF_RANGE" });
    assert.throws(() => process.cpuUsage({ user: -1, system: 0 }), { code: "ERR_INVALID_ARG_VALUE" });
    assert.throws(() => process.kill(NaN, 0), { code: "ERR_INVALID_ARG_TYPE" });
    assert.throws(() => process.kill(process.pid, "invalid" as any), { code: "ERR_UNKNOWN_SIGNAL" });
    expect(process.kill(process.pid, 0)).toBe(true);
    if (process.platform !== "win32") {
      assert.throws(() => (process as any).setgroups([0, -1]), { code: "ERR_OUT_OF_RANGE" });
      assert.throws(() => (process as any).execve("", ["bad\0arg"]), { code: "ERR_INVALID_ARG_VALUE" });
    }
  });

  it("replaces only the child image and does not run exit handlers during execve", async () => {
    if (process.platform === "win32") return;
    const result = await spawnCapture(process.execPath, ["-e", `
      process.on("exit", () => console.log("old image"));
      process.execve(process.execPath, [process.execPath, "-e",
        "console.log(process.env.LEXE_EXEC_IMAGE)"], { LEXE_EXEC_IMAGE: "new image" });
    `]);
    expect(result.code).toBe(0);
    expect(result.stdout.trim()).toBe("new image");
  });

  it("distinguishes uncaught handlers that throw from a handled rejection", async () => {
    const failed = await spawnCapture(process.execPath, ["-e", `
      process.on("uncaughtException", () => { throw new Error("handler failed"); });
      process.nextTick(() => { throw new Error("original"); });
    `]);
    expect(failed.code).toBe(7);
    expect(failed.stderr).toContain("handler failed");
    const observed = await spawnCapture(process.execPath, ["-e", `
      process.on("uncaughtException", (e, origin) => console.log(origin, e.code));
      process.on("multipleResolves", (type, p, result) => console.log(type, p === promise, result));
      const promise = new Promise((resolve, reject) => { resolve(1); reject(2); resolve(3); });
      Promise.reject(null);
    `]);
    expect(observed.code).toBe(0);
    expect(observed.stdout).toContain("unhandledRejection ERR_UNHANDLED_REJECTION");
    expect(observed.stdout).toContain("reject true 2\nresolve true 3");
  });
});

describe("Node CLI execution phases", () => {
  it("awaits imports after CommonJS preloads and checks syntax without evaluating the entry or dependencies", async () => {
    const dir = mkdtempSync(join(tmpdir(), "lexe-preload-"));
    try {
      const req = join(dir, "setup.cjs");
      const esm = join(dir, "ready.mjs");
      const main = join(dir, "main.mjs");
      const touched = join(dir, "side-effect");
      writeFileSync(req, "console.log(module.parent.id, module.isPreloading)");
      writeFileSync(esm, "await new Promise(resolve => setTimeout(resolve, 10)); console.log('ready')");
      writeFileSync(main, `import 'missing-dependency'; import fs from 'node:fs'; fs.writeFileSync(${JSON.stringify(touched)}, 'bad')`);
      const check = await spawnCapture(process.execPath, ["--import",esm,"-r",req,"--check",main]);
      expect(check.code).toBe(0);
      expect(check.stdout.trim()).toBe("internal/preload true\nready");
      expect(existsSync(touched)).toBe(false);
      writeFileSync(main, "console.log('entry', import.meta.main)");
      const run = await spawnCapture(process.execPath, ["--import",esm,main],{env:{...process.env,NODE_OPTIONS:`--require="${req}"`}});
      expect(run.code).toBe(0);
      expect(run.stdout.trim()).toBe("internal/preload true\nready\nentry true");
      writeFileSync(main, "const = ;");
      expect((await spawnCapture(process.execPath, ["-c",main])).code).toBe(1);
    } finally {rmSync(dir,{recursive:true,force:true});}
  });

  it("authorizes entry files separately and checks restricted operations before side effects", async () => {
    const root = realpathSync(mkdtempSync(join(tmpdir(), "lexe-permissions-")));
    const entry = join(root, "entry.cjs");
    const allowed = join(root, "data");
    const sibling = join(root, "data-old");
    const report = join(root, "denied.json");
    try {
      mkdirSync(allowed);
      mkdirSync(sibling);
      const denied = join(sibling, "secret.txt");
      writeFileSync(denied, "unchanged");
      writeFileSync(entry, `
        const assert = require("node:assert/strict");
        const fs = require("node:fs");
        const path = require("node:path");
        const { Worker } = require("node:worker_threads");
        const { WASI } = require("node:wasi");
        const cp = require("node:child_process");
        const [allowed, denied, report] = process.argv.slice(2);
        const { has } = process.permission;
        assert.ok(fs.readFileSync(__filename).length > 0);
        assert.equal(has("fs.read", __dirname), false);
        assert.equal(has("fs.read", Buffer.from(allowed)), true);
        assert.equal(has("fs.read", denied), false);
        assert.equal(has("fs.write", path.join(allowed, "..", "data-old")), false);
        assert.throws(() => has("fs", {}), { code: "ERR_INVALID_ARG_TYPE" });
        const deniedOp = (fn, permission, resource) => {
          const err = { code: "ERR_ACCESS_DENIED", permission };
          if (resource !== undefined) err.resource = resource;
          assert.throws(fn, err);
        };
        deniedOp(() => new Worker("0", { eval: true }), "WorkerThreads");
        deniedOp(() => new WASI({ version: "preview1" }), "WASI");
        deniedOp(() => cp.spawnSync(process.execPath), "ChildProcess", process.execPath);
        deniedOp(() => process.report.writeReport(report), "FileSystemWrite", report);
        deniedOp(() => fs.statSync(denied), "FileSystemRead");
        deniedOp(() => fs.existsSync(denied), "FileSystemRead");
        deniedOp(() => fs.chmod(denied, 0o777, () => {}), "FileSystemWrite");
        deniedOp(() => fs.utimes(denied, 0, 0, () => {}), "FileSystemWrite");
        deniedOp(() => fs.writeFileSync(denied, "wrong"), "FileSystemWrite");
        assert.throws(() => fs.symlinkSync("../secret", path.join(allowed, "link")),
                      { code: "ERR_ACCESS_DENIED" });
        const safe = path.join(allowed, "ok");
        fs.writeFileSync(safe, "allowed");
        process.chdir(allowed);
        assert.equal(fs.readFileSync("ok", "utf8"), "allowed");
        let counts = 0;
        for (const fn of [fs.stat, fs.open, fs.access, fs.readFile]) {
          fn(denied, err => {
            assert.equal(err.code, "ERR_ACCESS_DENIED");
            assert.equal(err.permission, "FileSystemRead");
            if (++counts === 4) console.log("done");
          });
        }
      `);
      const grant = join(allowed, "*");
      const run = await spawnCapture(process.execPath, [
        "--permission", "--no-warnings", "--allow-fs-read=" + grant,
        "--allow-fs-write=" + grant, entry, allowed, denied, report,
      ]);
      assert.equal(run.code, 0, run.stderr);
      expect(run.stdout.trim()).toBe("done");
      expect(existsSync(report)).toBe(false);
      expect(readFileSync(denied, "utf8")).toBe("unchanged");
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });

  it("keeps compile cache writes inside the permission grants, including NODE_COMPILE_CACHE", async () => {
    const dir = mkdtempSync(join(tmpdir(), "lexe-denied-cache-"));
    const denied = join(dir, "denied");
    try {
      const run = await spawnCapture(process.execPath,[
        "--permission","--allow-fs-read=*","--allow-fs-write="+join(dir,"allowed"),"-e",
        `const m=require('node:module'); const result=m.enableCompileCache(${JSON.stringify(denied)});
         console.log(result.status===m.constants.compileCacheStatus.FAILED,m.getCompileCacheDir());`,
      ],{env:{...process.env,NODE_COMPILE_CACHE:denied,NODE_DISABLE_COMPILE_CACHE:""}});
      expect(run.code).toBe(0);
      expect(run.stdout.trim()).toBe("true undefined");
      expect(existsSync(denied)).toBe(false);
    } finally {rmSync(dir,{recursive:true,force:true});}
  });
});

it("observes new local time zones without changing earlier formatters or the startup locale", async () => {
  const child = await spawnCapture(process.execPath, ["-e", `
    const assert = require("node:assert/strict");
    const formatter = new Intl.DateTimeFormat();
    assert.equal(formatter.resolvedOptions().locale, "fr-FR");
    process.env.LANG = "en_US.UTF-8";
    process.env.TZ = "Asia/Kathmandu";
    assert.equal(new Date("2020-01-01T00:00:00Z").getTimezoneOffset(), -345);
    assert.equal(new Date("2020-01-01T05:45:00").toISOString(), "2020-01-01T00:00:00.000Z");
    assert.equal(formatter.resolvedOptions().timeZone, "UTC");
    assert.equal(new Intl.DateTimeFormat().resolvedOptions().locale, "fr-FR");
    process.env.TZ = "America/New_York";
    assert.equal(new Date(2024, 2, 10, 2, 30).getHours(), 3);
    const summer = new Date("2024-07-01T00:00:00Z");
    assert.ok(summer.toString().endsWith("GMT-0400 (Eastern Daylight Time)"));
    const winter = new Date("2024-01-01T00:00:00Z");
    assert.ok(winter.toLocaleTimeString("en", { timeZoneName: "long" }).endsWith("Eastern Standard Time"));
    process.env.TZ = "Europe/Dublin";
    assert.ok(summer.toTimeString().endsWith("GMT+0100 (Irish Standard Time)"));
    process.env.TZ = "America/New_York";
    const { Worker } = require("node:worker_threads");
    new Worker('process.env.TZ="Europe/Berlin"', {eval:true}).once("exit", code => {
      assert.equal(code, 0);
      assert.equal(new Date("2024-07-01T00:00:00Z").getTimezoneOffset(), 240);
      console.log("ok");
    });
  `], { env: { ...process.env, LC_ALL: "fr_FR.UTF-8", TZ: "UTC" } });
  expect(child.code).toBe(0);
  expect(child.stdout).toBe("ok\n");
});

it("reports parsed isolation and Unicode warning options in the current isolate", async () => {
  const child = await spawnCapture(process.execPath, [
    "--expose-internals", "--no-warnings", "--test-isolation=none", "-e",
    'const { getOptionValue } = require("internal/options");' +
      'console.log(getOptionValue("--test-isolation"), getOptionValue("--redirect-warnings"));',
  ], { env: { ...process.env, NODE_OPTIONS: "--redirect-warnings=警告.log" } });
  assert.equal(child.code, 0, child.stderr);
  expect(child.stdout.trim()).toBe("none 警告.log");
});

it("scopes exposed internal modules to Worker arguments while sharing engine flags", async () => {
  const child = await spawnCapture(process.execPath, ["--expose-internals", "--expose-gc", "-e", `
    const { Worker } = require("node:worker_threads");
    const { once } = require("node:events");
    const assert = require("node:assert/strict");
    const code = [
      'const { parentPort } = require("node:worker_threads")',
      'let option',
      'try { option = require("internal/options").getOptionValue } catch (err) { if (err.code !== "MODULE_NOT_FOUND") throw err }',
      'parentPort.postMessage([typeof gc, !!option, option?.("--no-warnings")])',
    ].join(";");
    (async () => {
      for (const [execArgv, expected] of [
        [undefined, ["function", true, false]],
        [[], ["function", false, undefined]],
        [["--expose-internals", "--no-warnings"], ["function", true, true]],
      ]) {
        const worker = new Worker(code, { eval: true, execArgv });
        const [message] = await once(worker, "message");
        assert.deepEqual(message, expected);
      }
      assert.throws(() => new Worker(code, { eval: true, execArgv: ["--expose-gc"] }),
                    err => err.code === "ERR_WORKER_INVALID_EXEC_ARGV" && String(err).includes("[ERR_WORKER_INVALID_EXEC_ARGV]"));
      console.log("ok");
    })();
  `]);
  assert.equal(child.code, 0, child.stderr);
  expect(child.stdout).toBe("ok\n");
});

it("keeps a closed standard descriptor unavailable inside its isolate", async () => {
  if (process.platform === "win32") return;
  const child = await spawnCapture(process.execPath, ["--expose-internals", "-e", `
    const { internalBinding } = require("internal/test/binding");
    const fs = require("node:fs");
    const assert = require("node:assert/strict");
    internalBinding("process_methods").resetStdioForTesting();
    fs.closeSync(1);
    assert.throws(() => fs.closeSync(1), {code:"EBADF"});
    assert.throws(() => fs.writeSync(1, "closed"), {code:"EBADF"});
    assert.equal(process.stdout.constructor.name, "Writable");
    process.stdout.write("ignored");
    process.stderr.write("ok");
  `]);
  expect(child.code).toBe(0);
  expect(child.stdout).toBe("");
  expect(child.stderr).toBe("ok");
});

it("preserves the original parser diagnostic for ambiguous eval input", async () => {
  const run = await spawnCapture(process.execPath, ["-p", "function f() { await task() }"]);
  expect(run.code).toBe(1);
  expect(run.stderr).toContain("               ^^^^^\nawait isn't allowed in non-async function");
  expect(run.stderr).toContain("SyntaxError: await is only valid");
});

it("honors the current Error stack data properties without invoking accessors on capture", () => {
  const limit = Object.getOwnPropertyDescriptor(Error, "stackTraceLimit")!;
  const prepare = Object.getOwnPropertyDescriptor(Error, "prepareStackTrace")!;
  expect(limit.writable).toBe(true);
  expect(prepare.value).toBeTypeOf("function");
  expect(prepare.enumerable).toBe(false);
  let reads = 0;
  let frames = -1;
  try {
    Object.defineProperty(Error, "stackTraceLimit", { value: 1 });
    (Error as any).prepareStackTrace = (_e, stack) => { frames = stack.length; return "custom"; };
    const stack = new Error("probe").stack;
    expect(stack).toBe("custom");
    expect(frames).toBe(1);
    Object.defineProperty(Error, "stackTraceLimit", { get() { reads++; return 2; } });
    void new Error("safe").stack;
    delete (Error as any).prepareStackTrace;
    void new Error("default").stack;
  } finally {
    Object.defineProperty(Error, "stackTraceLimit", limit);
    Object.defineProperty(Error, "prepareStackTrace", prepare);
  }
  expect(reads).toBe(0);
});

it("only warns on user access to deprecated module, env and zlib APIs", async () => {
  const root = mkdtempSync(join(tmpdir(), "lexe-deprecations-"));
  try {
    const entry = join(root, "entry.cjs");
    writeFileSync(entry, `
      const codes = [];
      process.on("warning", warning => codes.push(warning.code));
      require("node:fs");
      const zlib = require("node:zlib");
      for (let i = 0; i < 2; i++) {
        void module.parent;
        process.env.LEXE_TEST_COERCION = {};
        zlib.Gzip().destroy();
      }
      process.on("exit", () => console.log(codes.join(",")));
    `);
    const result = await spawnCapture(process.execPath, ["--no-warnings", "--pending-deprecation", entry]);
    expect(result).toEqual({ code: 0, stdout: "DEP0144,DEP0104,DEP0184\n", stderr: "" });
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

it("preserves the error heading if captureStackTrace filters every frame", () => {
  const error = new TypeError("probe");
  Error.captureStackTrace(error, function absent() {});
  expect(error.stack).toBe("TypeError: probe");
});
