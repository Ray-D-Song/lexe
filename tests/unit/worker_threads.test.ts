import wtDefault, {
  MessageChannel,
  MessagePort,
  receiveMessageOnPort,
  getEnvironmentData,
  setEnvironmentData,
  isMainThread,
  threadId,
  markAsUncloneable,
  markAsUntransferable,
  isMarkedAsUntransferable,
} from "node:worker_threads";

describe("worker_threads MessageChannel", () => {
  it("exposes main-thread constants", () => {
    expect(isMainThread).toBe(true);
    expect(threadId).toBe(0);
  });

  it("checks identity marks and validates the entire graph before committing transfers", () => {
    const { port1, port2 } = new MessageChannel();
    const { port1: source, port2: peer } = new MessageChannel();
    try {
      const bytes = new ArrayBuffer(7);
      const privateData = Object.freeze({ value: 1 });
      markAsUncloneable(privateData);
      expect(() => structuredClone({ nested: [privateData] })).toThrow();
      expect(() => port1.postMessage({ source, privateData }, [bytes, source])).toThrow();
      expect(() => port1.postMessage({ source, get invalid() { throw Error("stop"); } }, [bytes, source])).toThrow("stop");
      expect(() => port1.postMessage(null, [bytes, port1])).toThrow();
      expect(bytes.byteLength).toBe(7);
      source.postMessage("still owned");
      expect(receiveMessageOnPort(peer)?.message).toBe("still owned");
      source.close();
      expect(() => port1.postMessage(null, [bytes, source])).toThrow();
      expect(bytes.byteLength).toBe(7);
      markAsUntransferable(bytes);
      expect(isMarkedAsUntransferable(bytes)).toBe(true);
      expect(isMarkedAsUntransferable(Object.create(bytes))).toBe(false);
      expect(() => port1.postMessage(bytes, [bytes])).toThrow();
      expect(bytes.byteLength).toBe(7);
      expect(structuredClone(bytes).byteLength).toBe(7);
    } finally {
      port1.close();
      port2.close();
      source.close();
      peer.close();
    }
  });

  it("leaves a port attached when its wrapper or target context is invalid", () => {
    const { port1, port2 } = new MessageChannel();
    try {
      for (const fake of [Object.create(port1), new Proxy(port1, {})]) {
        expect(() => structuredClone(fake, { transfer: [fake] })).toThrow();
      }
      expect(() => wtDefault.moveMessagePortToContext(port1, {})).toThrow();
      port1.postMessage("still owned");
      expect(receiveMessageOnPort(port2)?.message).toBe("still owned");
    } finally {
      port1.close();
      port2.close();
    }
  });

  it("delivers queued signals between immediate batches without starving timers", async () => {
    const { transferableAbortController } = await import("node:util");
    const { setImmediate: turn } = await import("node:timers/promises");
    const { port1, port2 } = new MessageChannel();
    const { signal } = transferableAbortController();
    let received = false;
    let count = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const done = new Promise<void>((resolve, reject) => {
        port1.on("message", data => {
          if (count++ === 0) {
            received = data instanceof AbortSignal;
            timer = setTimeout(resolve, 0);
          }
          if (count > 10000) reject(new Error("timer starved by postMessage"));
          else port2.postMessage(null);
        });
      });
      port2.postMessage(signal, [signal]);
      await turn();
      await turn();
      expect(received).toBe(true);
      await done;
    } finally {
      clearTimeout(timer);
      port1.close();
      port2.close();
    }
  });

  it("delivers structured clones (no reference pass-through)", async () => {
    const { port1, port2 } = new MessageChannel();
    const original = { n: 1, nested: { a: 2 } };
    const received = await new Promise<unknown>((resolve) => {
      port2.on("message", resolve);
      port1.postMessage(original);
    });
    expect(received).toStrictEqual(original);
    expect(received).not.toBe(original);
    (received as { nested: { a: number } }).nested.a = 99;
    expect(original.nested.a).toBe(2);
    port1.close();
    port2.close();
  });

  it("clones circular references, Map, Set, and typed arrays", async () => {
    const { port1, port2 } = new MessageChannel();
    const circular: { self?: unknown; m: Map<string, number>; s: Set<number>; ta: Uint8Array } =
      {
        m: new Map([["k", 1]]),
        s: new Set([1, 2, 3]),
        ta: new Uint8Array([9, 8, 7]),
      };
    circular.self = circular;

    const received = await new Promise<typeof circular>((resolve) => {
      port2.on("message", (v) => resolve(v as typeof circular));
      port1.postMessage(circular);
    });

    expect(received.self).toBe(received);
    expect(received.m).toBeInstanceOf(Map);
    expect(received.m.get("k")).toBe(1);
    expect(received.s).toBeInstanceOf(Set);
    expect([...received.s]).toEqual([1, 2, 3]);
    expect(received.ta).toBeInstanceOf(Uint8Array);
    expect([...received.ta]).toEqual([9, 8, 7]);
    received.ta[0] = 0;
    expect(circular.ta[0]).toBe(9);
    port1.close();
    port2.close();
  });

  it("throws DataCloneError for functions", () => {
    const { port1 } = new MessageChannel();
    expect(() => port1.postMessage(() => 1)).toThrow();
    try {
      port1.postMessage({ f: function bad() {} });
      throw new Error("expected throw");
    } catch (e: any) {
      expect(e?.name === "DataCloneError" || /clone/i.test(String(e?.message ?? e))).toBe(
        true
      );
    }
    port1.close();
  });

  it("stops delivery after close", async () => {
    const { port1, port2 } = new MessageChannel();
    let count = 0;
    port2.on("message", () => {
      count++;
    });
    port2.close();
    port1.postMessage({ a: 1 });
    await Promise.resolve();
    await Promise.resolve();
    expect(count).toBe(0);
    port1.close();
  });

  it("shares one FIFO between synchronous receive and late message listeners", async () => {
    const { port1, port2 } = new MessageChannel();
    try {
      expect(port2.hasRef()).toBe(false);
      port1.postMessage({ id: 1 });
      port1.postMessage(undefined);
      expect(receiveMessageOnPort(port2)).toEqual({ message: { id: 1 } });
      expect(receiveMessageOnPort(port2)).toEqual({ message: undefined });
      expect(receiveMessageOnPort(port2)).toBeUndefined();
      port1.postMessage(2);
      await new Promise(resolve => setImmediate(resolve));
      const results: unknown[] = [];
      const done = new Promise<void>(resolve => {
        port2.on("message", data => results.push(data));
        port2.addEventListener("message", event => {
          results.push([event.type, event.data]);
          if (event.data === 3) resolve();
        });
      });
      expect(port2.hasRef()).toBe(true);
      port1.postMessage(3);
      await done;
      expect(results).toEqual([2, ["message", 2], 3, ["message", 3]]);
      expect(receiveMessageOnPort(port2)).toBeUndefined();
    } finally {
      port1.close();
      port2.close();
    }
  });

  it("runs later listeners before reporting an uncaught message listener error", async () => {
    const { spawnSync } = await import("node:child_process");
    const child = spawnSync(process.execPath, ["-e", `
      const { port1, port2 } = new MessageChannel();
      const seen = [];
      process.once("uncaughtException", (err) => {
        console.log([...seen, err.message].join(","));
      });
      port2.on("message", () => {
        seen.push("first");
        throw new Error("listener boom");
      });
      port2.on("message", () => {
        seen.push("second");
        port1.close();
        port2.close();
      });
      port1.postMessage(1);
    `], { encoding: "utf8", timeout: 5000 });
    expect(child.status).toBe(0);
    expect(child.stdout.trim()).toBe("first,second,listener boom");
  });

  it("isolates environment data via clone on get", () => {
    const key = "lexe-env-test-key";
    const value = { x: 1, nested: { y: 2 } };
    setEnvironmentData(key, value);
    const a = getEnvironmentData(key) as typeof value;
    const b = getEnvironmentData(key) as typeof value;
    expect(a).toStrictEqual(value);
    expect(a).not.toBe(b);
    a.nested.y = 99;
    expect((getEnvironmentData(key) as typeof value).nested.y).toBe(2);
    // Mutations to original after set must not affect stored data.
    value.nested.y = 7;
    expect((getEnvironmentData(key) as typeof value).nested.y).toBe(2);
  });

  it("ref/unref return the port (API surface)", () => {
    const { port1 } = new MessageChannel();
    expect(port1.ref()).toBe(port1);
    expect(port1.unref()).toBe(port1);
    expect(port1).toBeInstanceOf(MessagePort);
    port1.close();
  });
});

describe("worker_threads Worker spawn", () => {
  it("transfers a stream and delivers repeated pulls without an extra live handle", async () => {
    const { Worker } = await import("node:worker_threads");
    const source = new ReadableStream({
      start(c) { c.enqueue(1); c.enqueue(2); c.close(); },
    });
    const worker = new Worker(`
      const { parentPort, workerData } = require("node:worker_threads");
      (async () => {
        const result = [];
        for await (const item of workerData) result.push(item);
        parentPort.postMessage(result);
      })();
    `, { eval: true, workerData: source, transferList: [source] });
    expect(source.locked).toBe(true);
    const messages: unknown[] = [];
    const exit = await new Promise<number>((resolve, reject) => {
      worker.on("message", data => messages.push(data));
      worker.once("error", reject);
      worker.once("exit", resolve);
    });
    expect(exit).toBe(0);
    expect(messages).toEqual([[1, 2]]);
  });

  it("keeps process.title writable and local to the worker", async () => {
    const { Worker } = await import("node:worker_threads");
    const parent = process.title;
    const worker = new Worker(`
      process.title = "worker title";
      require("node:worker_threads").parentPort.postMessage(process.title);
    `, { eval: true });
    const title = await new Promise((resolve, reject) => {
      worker.once("message", resolve);
      worker.once("error", reject);
    });
    expect(title).toBe("worker title");
    expect(process.title).toBe(parent);
  });

  it("keeps user argv separate and awaits preloads for module workers", async () => {
    const { Worker } = await import("node:worker_threads");
    const preload = "data:text/javascript,globalThis.preloaded=await%20Promise.resolve(7)";
    const execArgv = ["--import", preload];
    const argv = ["--no-addons", "value"];
    const run = (entry: string | URL, evalCode: boolean) => new Promise((resolve, reject) => {
      const worker = new Worker(entry, { eval: evalCode, execArgv, argv });
      worker.once("message", resolve);
      worker.once("error", reject);
    });
    const send = "parentPort.postMessage([globalThis.preloaded, process.execArgv, process.argv.slice(1)])";
    const source = 'import { parentPort } from "node:worker_threads";' + send;
    const moduleURL = new URL("data:text/javascript," + encodeURIComponent(source));
    expect(await run(moduleURL, false)).toEqual([7, execArgv, argv]);
    const code = 'const { parentPort } = require("node:worker_threads");' + send;
    expect(await run(code, true)).toEqual([undefined, execArgv, ["[worker eval]", ...argv]]);
    expect((globalThis as any).preloaded).toBeUndefined();
  });

  it("exchanges messages with workerData", async () => {
    const { Worker } = await import("node:worker_threads");
    const { join } = await import("node:path");
    const workerPath = join(
      process.cwd(),
      "tests/unit/worker_threads_worker.fixture.mjs"
    );
    const worker = new Worker(workerPath, { workerData: { tag: "hello" } });
    await new Promise<void>((resolve) => worker.once("online", resolve));
    const reply = new Promise<unknown>((resolve) => {
      worker.once("message", resolve);
    });
    worker.postMessage({ ping: 1 });
    expect(await reply).toEqual({ pong: 1, workerData: { tag: "hello" } });
    const exited = new Promise<number>((resolve) => worker.once("exit", resolve));
    const termination = worker.terminate();
    expect(termination).toBeInstanceOf(Promise);
    expect(await termination).toBe(await exited);
    expect(await worker.terminate()).toBeUndefined();
  });

  it("passes structured-clone payloads (Date, Map) across process IPC", async () => {
    const { Worker } = await import("node:worker_threads");
    const { join } = await import("node:path");
    const workerPath = join(
      process.cwd(),
      "tests/unit/worker_threads_worker.fixture.mjs"
    );
    const worker = new Worker(workerPath, { workerData: null });
    await new Promise<void>((resolve) => worker.once("online", resolve));
    const when = new Date("2020-01-02T03:04:05.000Z");
    const payload = { when, tags: new Map([["a", 1]]) };
    const reply = new Promise<unknown>((resolve) => {
      worker.once("message", resolve);
    });
    worker.postMessage({ type: "clone-check", payload });
    const got = (await reply) as { ok?: boolean; when?: string; mapSize?: number };
    expect(got.ok).toBe(true);
    expect(got.when).toBe(when.toISOString());
    expect(got.mapSize).toBe(1);
    worker.terminate();
    await new Promise<void>((resolve) => worker.once("exit", () => resolve()));
  });

  it("syncs environmentData to workers", async () => {
    const { Worker, setEnvironmentData, getEnvironmentData } = await import(
      "node:worker_threads"
    );
    const { join } = await import("node:path");
    setEnvironmentData("lexe-worker-env-key", { v: 42 });
    const workerPath = join(
      process.cwd(),
      "tests/unit/worker_threads_worker.fixture.mjs"
    );
    const worker = new Worker(workerPath, { workerData: { askEnv: true } });
    await new Promise<void>((resolve) => worker.once("online", resolve));
    const reply = new Promise<unknown>((resolve) => {
      worker.once("message", resolve);
    });
    worker.postMessage({ ping: 2 });
    expect(await reply).toEqual({ envV: 42 });
    worker.terminate();
    await new Promise<void>((resolve) => worker.once("exit", () => resolve()));
    expect(getEnvironmentData("lexe-worker-env-key")).toEqual({ v: 42 });
  });

  it("handles immediate results, FIFO signalling and deadlines for waitAsync", async () => {
    const data = new Int32Array(new SharedArrayBuffer(8));
    const wait = (Atomics as any).waitAsync;
    expect(Atomics.wait(data, 0, 0, 0)).toBe("timed-out");
    expect(wait(data, 0, 1)).toEqual({ async: false, value: "not-equal" });
    expect(wait(data, 0, 0, 0)).toEqual({ async: false, value: "timed-out" });
    const first = wait(data, 0, 0);
    const second = wait(data, 0, 0, 10);
    expect(first.async).toBe(true);
    expect(Atomics.notify(data, 1)).toBe(0);
    expect(Atomics.notify(data, 0, 1)).toBe(1);
    expect(await first.value).toBe("ok");
    const keepAlive = setTimeout(() => {}, 1000);
    try {
      expect(await second.value).toBe("timed-out");
      expect(Atomics.notify(data, 0)).toBe(0);
    } finally {
      clearTimeout(keepAlive);
    }
  });

  it("wakes a queued BigInt wait from a worker sharing the same byte address", async () => {
    const { Worker } = await import("node:worker_threads");
    const buffer = new SharedArrayBuffer(16);
    const waiter = (Atomics as any).waitAsync(new BigInt64Array(buffer), 1, 0n, 5000);
    const worker = new Worker(`
      const { workerData, parentPort } = require("node:worker_threads");
      parentPort.postMessage(Atomics.notify(new Int32Array(workerData, 8), 0));
    `, { eval: true, workerData: buffer });
    const result = await new Promise((resolve, reject) => {
      worker.once("message", resolve);
      worker.once("error", reject);
    });
    expect(result).toBe(1);
    expect(await waiter.value).toBe("ok");
  });

  it("shares SharedArrayBuffer and Atomics across workers", async () => {
    const { Worker } = await import("node:worker_threads");
    const { join } = await import("node:path");
    const workerPath = join(
      process.cwd(),
      "tests/unit/worker_threads_worker.fixture.mjs"
    );
    const sab = new SharedArrayBuffer(4);
    const view = new Int32Array(sab);
    view[0] = 0;
    const worker = new Worker(workerPath, { workerData: { sab } });
    await new Promise<void>((resolve) => worker.once("online", resolve));
    const reply = new Promise<unknown>((resolve) => {
      worker.once("message", resolve);
    });
    worker.postMessage({ type: "sab-add", delta: 5 });
    expect(await reply).toEqual({ sabOk: true, value: 5 });
    expect(view[0]).toBe(5);
    Atomics.add(view, 0, 2);
    expect(view[0]).toBe(7);
    worker.terminate();
    await new Promise<void>((resolve) => worker.once("exit", () => resolve()));
  });

  it("exposes global MessagePort/MessageChannel matching worker_threads and markAsUncloneable", () => {
    const g = globalThis as Record<string, any>;
    expect(g.MessagePort).toBe(MessagePort);
    expect(g.MessageChannel).toBe(MessageChannel);
    const ch = new g.MessageChannel();
    expect(ch.port1).toBeInstanceOf(MessagePort);
    expect(ch.port1).toBeInstanceOf(g.MessagePort);
    ch.port1.close();
    ch.port2.close();
    expect(typeof markAsUncloneable).toBe("function");
    expect(wtDefault.markAsUncloneable).toBe(markAsUncloneable);
    expect(() => markAsUncloneable({})).not.toThrow();
  });

  it("loads ES module data: URL workers (base64 and UTF-8)", async () => {
    const { Worker } = await import("node:worker_threads");

    const base64Code = `
      import { parentPort, workerData } from "node:worker_threads";
      parentPort.postMessage({ got: workerData.x + 1 });
    `;
    const base64Url = new URL(
      "data:text/javascript;base64," + Buffer.from(base64Code).toString("base64")
    );
    const w1 = new Worker(base64Url, { workerData: { x: 41 } });
    const exit1 = new Promise<number>((resolve) => w1.once("exit", resolve));
    const msg1 = await new Promise<unknown>((resolve, reject) => {
      w1.once("message", resolve);
      w1.once("error", reject);
    });
    expect(msg1).toEqual({ got: 42 });
    expect(await exit1).toBe(0);

    const textCode = `import{parentPort}from"node:worker_threads";parentPort.postMessage("ok-text");`;
    const textUrl = new URL("data:text/javascript," + encodeURIComponent(textCode));
    const w2 = new Worker(textUrl);
    const exit2 = new Promise<number>((resolve) => w2.once("exit", resolve));
    const msg2 = await new Promise<unknown>((resolve, reject) => {
      w2.once("message", resolve);
      w2.once("error", reject);
    });
    expect(msg2).toBe("ok-text");
    expect(await exit2).toBe(0);
  });

  it("shares WebAssembly.Module across worker_threads via workerData and postMessage", async () => {
    const { Worker } = await import("node:worker_threads");
    const addWasm = new Uint8Array([
      0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f,
      0x01, 0x7f, 0x03, 0x02, 0x01, 0x00, 0x07, 0x07, 0x01, 0x03, 0x61, 0x64, 0x64, 0x00, 0x00,
      0x0a, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b,
    ]);
    const mod = new WebAssembly.Module(addWasm);

    const code = `
      import { parentPort, workerData } from "node:worker_threads";
      const i1 = new WebAssembly.Instance(workerData.mod);
      parentPort.on("message", (msg) => {
        const i2 = new WebAssembly.Instance(msg.mod);
        parentPort.postMessage({
          a: i1.exports.add(20, 22),
          b: i2.exports.add(10, 5),
          isMod1: workerData.mod instanceof WebAssembly.Module,
          isMod2: msg.mod instanceof WebAssembly.Module,
        });
      });
    `;
    const url = new URL("data:text/javascript;base64," + Buffer.from(code).toString("base64"));
    const worker = new Worker(url, { workerData: { mod } });
    await new Promise<void>((resolve) => worker.once("online", resolve));
    const reply = new Promise<unknown>((resolve, reject) => {
      worker.once("message", resolve);
      worker.once("error", reject);
    });
    worker.postMessage({ mod });
    expect(await reply).toEqual({ a: 42, b: 15, isMod1: true, isMod2: true });
    worker.terminate();
    await new Promise<void>((resolve) => worker.once("exit", () => resolve()));
  });

  it("supports MessagePort.once() / parentPort.once() and handles uncaught worker errors cleanly", async () => {
    const { port1, port2 } = new MessageChannel();
    const seen: unknown[] = [];
    const first = new Promise<void>(resolve => port2.once("message", v => {
      seen.push(v);
      resolve();
    }));
    port1.postMessage("first");
    port1.postMessage("second");
    await first;
    expect(seen).toEqual(["first"]);
    expect(receiveMessageOnPort(port2)).toEqual({ message: "second" });
    port1.close();
    port2.close();

    const { Worker } = await import("node:worker_threads");
    const echoOnce = `import { parentPort } from "node:worker_threads";
      parentPort.once("message", (v) => parentPort.postMessage({ got: v }));`;
    const w1 = new Worker(
      new URL("data:text/javascript;base64," + Buffer.from(echoOnce).toString("base64"))
    );
    await new Promise<void>((resolve) => w1.once("online", resolve));
    const reply = new Promise<unknown>((resolve) => w1.once("message", resolve));
    w1.postMessage("ping");
    expect(await reply).toEqual({ got: "ping" });
    await w1.terminate();

    const throwing = `throw new Error("boom-worker");`;
    const w2 = new Worker(
      new URL("data:text/javascript;base64," + Buffer.from(throwing).toString("base64"))
    );
    const err = await new Promise<unknown>((resolve) => w2.once("error", resolve));
    expect(String((err as { message?: string })?.message ?? err)).toContain("boom-worker");
  });

  it("validates the entry and worker options before detaching transferables", async () => {
    const { Worker } = await import("node:worker_threads");
    const bytes = new Uint8Array([42]);
    const data = new URL("data:text/javascript,void%200");
    for (const [entry, options, expected] of [
      [{ toString: () => "./unused.cjs" }, {}, /filename/],
      [data, { eval: true }, /options.eval/],
      [data.href, {}, /Wrap data:/],
      ["worker.cjs", {}, /absolute path/],
      [new URL("https://example.org/"), {}, /scheme file/],
      ["", { eval: true, name: 42 }, /options.name/],
      ["", { eval: true, env: 42 }, /options.env/],
    ] as const) {
      expect(() => new Worker(entry as any, {
        ...options, workerData: bytes, transferList: [bytes.buffer],
      } as any)).toThrow(expected);
      expect(bytes[0]).toBe(42);
    }
    // Worker receives an array-like list, even if it has a custom iterator.
    const list = [bytes.buffer];
    list[Symbol.iterator] = () => [][Symbol.iterator]();
    const worker = new Worker(data, { workerData: bytes, transferList: list });
    expect(bytes.byteLength).toBe(0);
    expect(await new Promise<number>((resolve) => worker.once("exit", resolve))).toBe(0);
  });

  it("rejects invalid environment definitions before mutation", () => {
    const key = "LEXE_WT_INVALID_DEFINE";
    const previous = process.env[key];
    for (const desc of [{ value: "changed" }, { get: () => "changed" }]) {
      expect(() => Object.defineProperty(process.env, key, desc)).toThrow(TypeError);
      expect(process.env[key]).toBe(previous);
    }
  });

  it("supports SHARE_ENV and isolated env snapshots", async () => {
    const { Worker, SHARE_ENV } = await import("node:worker_threads");
    expect(typeof SHARE_ENV).toBe("symbol");

    process.env.LEXE_WT_SHARED_TEST = "from-main";
    const sharedCode = `
      import { parentPort } from "node:worker_threads";
      const seen = process.env.LEXE_WT_SHARED_TEST;
      process.env.LEXE_WT_SHARED_REPLY = "from-worker";
      parentPort.postMessage(seen);
    `;
    const wShared = new Worker(sharedCode, { eval: true, env: SHARE_ENV });
    const sharedExited = new Promise<void>((resolve) => wShared.once("exit", () => resolve()));
    const sharedSeen = await new Promise<unknown>((resolve, reject) => {
      wShared.once("message", resolve);
      wShared.once("error", reject);
    });
    expect(sharedSeen).toBe("from-main");
    await sharedExited;
    expect(process.env.LEXE_WT_SHARED_REPLY).toBe("from-worker");
    delete process.env.LEXE_WT_SHARED_TEST;
    delete process.env.LEXE_WT_SHARED_REPLY;

    process.env.LEXE_WT_ISO_TEST = "orig";
    const isoCode = `
      import { parentPort } from "node:worker_threads";
      const before = process.env.LEXE_WT_ISO_TEST;
      process.env.LEXE_WT_ISO_TEST = "mutated-in-worker";
      parentPort.postMessage({ before, custom: process.env.CUSTOM_K, after: process.env.LEXE_WT_ISO_TEST });
    `;
    const wIso = new Worker(isoCode, {
      eval: true,
      env: { ...process.env, CUSTOM_K: "custom-v" },
    });
    const isoExited = new Promise<void>((resolve) => wIso.once("exit", () => resolve()));
    const isoMsg = await new Promise<unknown>((resolve, reject) => {
      wIso.once("message", resolve);
      wIso.once("error", reject);
    });
    expect(isoMsg).toEqual({
      before: "orig",
      custom: "custom-v",
      after: "mutated-in-worker",
    });
    expect(process.env.LEXE_WT_ISO_TEST).toBe("orig");
    await isoExited;
    delete process.env.LEXE_WT_ISO_TEST;
  });

  it("resolves postMessageToThread only after a receiver handled the message", async () => {
    const { Worker, postMessageToThread, threadId } = await import("node:worker_threads");
    const worker = new Worker(`
      const { parentPort } = require("node:worker_threads");
      parentPort.once("message", () => {
        process.on("workerMessage", () => { throw new Error("handler failed"); });
        parentPort.postMessage("listening");
        parentPort.ref();
      });
      parentPort.postMessage("ready");
    `, { eval: true });
    try {
      const next = () => new Promise(resolve => worker.once("message", resolve));
      expect(await next()).toBe("ready");
      await expect(postMessageToThread(threadId, 1)).rejects.toMatchObject({
        code: "ERR_WORKER_MESSAGING_SAME_THREAD",
      });
      await expect(postMessageToThread(worker.threadId, 1)).rejects.toMatchObject({
        code: "ERR_WORKER_MESSAGING_FAILED",
      });
      const listening = next();
      worker.postMessage("listen");
      expect(await listening).toBe("listening");
      await expect(postMessageToThread(worker.threadId, 1)).rejects.toMatchObject({
        code: "ERR_WORKER_MESSAGING_ERRORED",
      });
    } finally {
      await worker.terminate();
    }
  });

  it("supports postMessageToThread and process 'workerMessage' events", async () => {
    const { Worker, postMessageToThread, threadId: callerThreadId } = await import(
      "node:worker_threads"
    );

    const seenOnMain: Array<{ value: unknown; source: number }> = [];
    const mainListener = (value: unknown, source: number) => {
      seenOnMain.push({ value, source });
    };
    process.on("workerMessage", mainListener);

    const code = `
      import { parentPort, postMessageToThread, threadId, workerData } from "node:worker_threads";
      // A process workerMessage listener alone does not keep Node alive.
      parentPort.ref();
      process.on("workerMessage", (value, source) => {
        postMessageToThread(workerData.replyTo, { echoed: value, from: source, me: threadId });
      });
      parentPort.postMessage("ready");
    `;
    const w = new Worker(code, { eval: true, workerData: { replyTo: callerThreadId } });
    try {
      const ready = await new Promise<unknown>((resolve, reject) => {
        w.once("message", resolve);
        w.once("error", reject);
      });
      expect(ready).toBe("ready");

      await postMessageToThread(w.threadId, { ping: 42 });
      await new Promise<void>((resolve) => {
        const check = () => {
          if (seenOnMain.length > 0) return resolve();
          setTimeout(check, 5);
        };
        check();
      });
      expect(seenOnMain).toEqual([
        {
          value: { echoed: { ping: 42 }, from: callerThreadId, me: w.threadId },
          source: w.threadId,
        },
      ]);
    } finally {
      process.off("workerMessage", mainListener);
      await w.terminate();
    }
    await expect(postMessageToThread(w.threadId, "gone")).rejects.toThrow();
  });

  it("exposes worker output streams by default and supports explicit stdio pipes", async () => {
    const { Worker } = await import("node:worker_threads");

    const wNull = new Worker(`export {}`, { eval: true });
    const wNullExited = new Promise<void>((resolve) => wNull.once("exit", () => resolve()));
    expect(wNull.stdin).toBeNull();
    expect(typeof wNull.stdout?.on).toBe("function");
    expect(typeof wNull.stderr?.on).toBe("function");
    await wNullExited;

    const code = `
      import { parentPort } from "node:worker_threads";
      let buf = "";
      process.stdin.on("data", (chunk) => {
        buf += Buffer.from(chunk).toString("utf8");
      });
      process.stdin.on("end", () => {
        console.log("OUT:" + buf.trim());
        console.error("ERR:" + buf.trim());
        parentPort.postMessage("done");
      });
    `;
    const w = new Worker(code, {
      eval: true,
      stdin: true,
      stdout: true,
      stderr: true,
    });
    const wExited = new Promise<void>((resolve) => w.once("exit", () => resolve()));
    const wOnline = new Promise<void>((resolve) => w.once("online", () => resolve()));
    expect(w.stdin).not.toBeNull();
    expect(w.stdout).not.toBeNull();
    expect(w.stderr).not.toBeNull();

    let out = "";
    let err = "";
    w.stdout!.on("data", (c: Uint8Array) => {
      out += Buffer.from(c).toString("utf8");
    });
    w.stderr!.on("data", (c: Uint8Array) => {
      err += Buffer.from(c).toString("utf8");
    });

    await wOnline;
    w.stdin!.write("hello-");
    w.stdin!.end("piped");

    const done = await new Promise<unknown>((resolve, reject) => {
      w.once("message", resolve);
      w.once("error", reject);
    });
    expect(done).toBe("done");
    await wExited;
    expect(out.trim()).toBe("OUT:hello-piped");
    expect(err.trim()).toBe("ERR:hello-piped");
  });

  it("reports an unavailable FileHandle realm and continues delivery", async () => {
    const vm = await import("node:vm");
    const { open } = await import("node:fs/promises");
    const { port1, port2 } = new MessageChannel();
    const receiver = wtDefault.moveMessagePortToContext(port2, vm.createContext()) as any;
    const file = await open(process.execPath);
    const results = [];
    try {
      const delivered = new Promise<void>((resolve) => {
        receiver.onmessageerror = ({ data }) => results.push(data.code);
        receiver.onmessage = ({ data }) => {
          results.push(data);
          resolve();
        };
      });
      receiver.start();
      port1.postMessage({ file }, [file]);
      expect(file.fd).toBe(-1);
      port1.postMessage("after");
      await delivered;
      expect(results).toEqual(["ERR_MESSAGE_TARGET_CONTEXT_UNAVAILABLE", "after"]);
    } finally {
      receiver.close();
      port1.close();
      if (file.fd !== -1) await file.close();
    }
  });

  it("supports moveMessagePortToContext across vm contexts", async () => {
    const { MessageChannel, MessagePort, moveMessagePortToContext } = await import(
      "node:worker_threads"
    );
    const vm = await import("node:vm");

    const ctx = vm.createContext({
      received: null as unknown,
      replyFromVm(port: MessagePort) {
        port.on("message", (msg: unknown) => {
          (this as { received: unknown }).received = msg;
          port.postMessage({ ack: msg });
        });
        port.start?.();
      },
    });

    const { port1, port2 } = new MessageChannel();
    const moved = moveMessagePortToContext(port1, ctx) as MessagePort;
    try {
      const isVmObject = (vm.runInContext("p => p instanceof Object", ctx) as (p: unknown) => boolean)(
        moved
      );
      expect(isVmObject).toBe(true);
      const checkError = vm.runInContext(`(port) => {
        try { port.postMessage(globalThis); }
        catch (error) {
          return error instanceof Error && error.name === "DataCloneError" &&
            error.constructor.name === "DOMException" && typeof DOMException === "undefined";
        }
      }`, ctx);
      expect(checkError(moved)).toBe(true);
      expect(moved instanceof MessagePort).toBe(false);
      expect(Object.getPrototypeOf(moved)?.constructor?.name).toBe("MessagePort");

      // Original port in host context is neutered/detached: moving again fails, and postMessage is a no-op.
      expect(() => moveMessagePortToContext(port1, ctx)).toThrow();
      port1.postMessage("ignored-after-move");

      (ctx as { replyFromVm: (p: unknown) => void }).replyFromVm(moved);
      const reply = new Promise<unknown>((resolve) => {
        port2.once("message", resolve);
      });
      port2.postMessage({ hello: "vm" });
      expect(await reply).toEqual({ ack: { hello: "vm" } });
      expect((ctx as { received: unknown }).received).toEqual({ hello: "vm" });
    } finally {
      port2.close();
      moved.close();
    }
  });

  it("rejects a zero heap budget before running user code and leaves the parent usable", async () => {
    const { Worker } = await import("node:worker_threads");
    const events: string[] = [];
    const worker = new Worker('require("worker_threads").parentPort.postMessage("ran")', {
      eval: true, resourceLimits: { maxOldGenerationSizeMb: 0, maxYoungGenerationSizeMb: 0 },
    });
    worker.on("message", message => events.push(message));
    worker.on("error", (error: any) => events.push(error.code));
    const status = await new Promise<number>(resolve => worker.once("exit", resolve));
    expect(events).toEqual(["ERR_WORKER_OUT_OF_MEMORY"]);
    expect(status).toBe(1);
    const sibling = new Worker("process.exitCode = 0", { eval: true });
    expect(await new Promise<number>(resolve => sibling.once("exit", resolve))).toBe(0);
  });

  it("exposes resourceLimits on main, worker, and Worker instance", async () => {
    const { Worker, resourceLimits } = await import("node:worker_threads");
    expect(resourceLimits).toEqual({});

    const code = `
      import { parentPort, resourceLimits } from "node:worker_threads";
      parentPort.postMessage(resourceLimits);
    `;
    const w = new Worker(code, {
      eval: true,
      resourceLimits: {
        maxOldGenerationSizeMb: 64,
        stackSizeMb: 2,
      },
    });
    const wExited = new Promise<void>((resolve) => w.once("exit", () => resolve()));
    expect(w.resourceLimits).toEqual({
      maxYoungGenerationSizeMb: 16,
      maxOldGenerationSizeMb: 64,
      codeRangeSizeMb: 0,
      stackSizeMb: 2,
    });
    const innerLimits = await new Promise<unknown>((resolve, reject) => {
      w.once("message", resolve);
      w.once("error", reject);
    });
    expect(innerLimits).toEqual({
      maxYoungGenerationSizeMb: 16,
      maxOldGenerationSizeMb: 64,
      codeRangeSizeMb: 0,
      stackSizeMb: 2,
    });
    await wExited;
    expect(w.resourceLimits).toEqual({});
  });
});

it("transfers iterable entries only after successful traversal", () => {
  const { port1, port2 } = new MessageChannel();
  try {
    const buffer = new ArrayBuffer(3);
    function* interrupted() {
      yield buffer;
      throw new Error("stop");
    }
    expect(() => port1.postMessage(buffer, { transfer: interrupted() } as any)).toThrow("stop");
    expect(buffer.byteLength).toBe(3);
    port1.postMessage(buffer, { transfer: new Set([buffer]) } as any);
    expect(buffer.byteLength).toBe(0);
    expect(receiveMessageOnPort(port2)?.message.byteLength).toBe(3);
  } finally {
    port1.close();
    port2.close();
  }
});

it("loads uncached worker builtins when the current directory cannot be resolved", async () => {
  if (process.platform === "win32") return;
  const fs = await import("node:fs");
  const path = await import("node:path");
  const os = await import("node:os");
  const { spawnSync } = await import("node:child_process");
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), "worker-cwd-"));
  try {
    // Force getcwd to fail without relying on a particular descriptor count
    // or the scheduling of workers contending for the last descriptor.
    const code = `
      require('node:fs').rmdirSync(${JSON.stringify(cwd)});
      const threads = require('worker_threads');
      console.log(threads.isMainThread, threads === require('node:worker_threads'));
    `;
    const child = spawnSync(process.execPath, ["-e", code], { cwd, encoding: "utf8" });
    expect(child.status).toBe(0);
    expect(child.stdout.trim()).toBe("true true");
  } finally {
    fs.rmSync(cwd, { recursive: true, force: true });
  }
});

it("accepts file names with a Unicode character crossing the data URL prefix boundary", async () => {
  const fs = await import("node:fs");
  const path = await import("node:path");
  const os = await import("node:os");
  const { spawnSync } = await import("node:child_process");
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), "worker-utf8-"));
  try {
    const filename = "./a中文.cjs";
    fs.writeFileSync(path.join(cwd, filename), 'require("node:worker_threads").parentPort.postMessage(42)');
    const code = 'new (require("node:worker_threads").Worker)("./a中文.cjs").on("message", console.log)';
    const child = spawnSync(process.execPath, ["-e", code], { cwd, encoding: "utf8" });
    expect(child.status).toBe(0);
    expect(child.stdout.trim()).toBe("42");
  } finally {
    fs.rmSync(cwd, { recursive: true, force: true });
  }
});

it("delivers a transfer-list port in MessageEvent.ports and drains messages before close", async () => {
  const { port1, port2 } = new MessageChannel();
  const inner = new MessageChannel();
  try {
    const received: unknown[] = [];
    const closed = new Promise<void>(resolve => port2.once("close", resolve));
    port2.onmessage = ({ data, ports }) => {
      received.push([data, ports.length]);
      if (ports.length) {
        ports[0].postMessage("from peer");
        ports[0].close();
      }
    };
    port1.postMessage(undefined, [inner.port1]);
    port1.postMessage(null);
    port1.close();
    await closed;
    expect(received).toEqual([[undefined, 1], [null, 0]]);
    expect(receiveMessageOnPort(inner.port2)?.message).toBe("from peer");
  } finally {
    port1.close();
    port2.close();
    inner.port1.close();
    inner.port2.close();
  }
});

it("buffers startup messages and forwards a failed worker entry before exit", async () => {
  const { Worker } = await import("node:worker_threads");
  const worker = new Worker(`
    const { parentPort } = require("node:worker_threads");
    parentPort.once("message", value => {
      parentPort.postMessage(value);
      throw Object.assign(new Error("worker failed"), { name: "StartupError", code: "ENTRY_FAILED" });
    });
  `, { eval: true });
  const events: unknown[] = [];
  worker.on("message", value => events.push(value));
  worker.on("error", (error: any) => events.push(error.name, error.code));
  const exit = new Promise<number>(resolve => worker.on("exit", resolve));
  worker.postMessage("early");
  expect(await exit).toBe(1);
  expect(events).toEqual(["early", "StartupError", "ENTRY_FAILED"]);
  await expect(worker.getHeapSnapshot()).rejects.toThrow("Worker instance not running");
});

it("reports the target isolate heap and rejects requests after worker exit", async () => {
  const { Worker } = await import("node:worker_threads");
  const worker = new Worker(`
    const { parentPort } = require("node:worker_threads");
    const v8 = require("node:v8");
    parentPort.on("message", size => {
      globalThis.retained = new Uint8Array(size);
      parentPort.postMessage(v8.getHeapStatistics().external_memory);
    });
  `, { eval: true });
  const allocate = (size: number) => new Promise<number>((resolve, reject) => {
    worker.once("error", reject);
    worker.once("message", resolve);
    worker.postMessage(size);
  });
  try {
    expect(Object.hasOwn(worker, "stdin")).toBe(false);
    expect(Object.keys(MessagePort.prototype)).toContain("postMessage");
    await allocate(0);
    const before = await worker.getHeapStatistics();
    const size = 4 * 1024 * 1024;
    const external = await allocate(size);
    const after = await worker.getHeapStatistics();
    expect(after.external_memory).toBeGreaterThanOrEqual(before.external_memory + size);
    expect(after.external_memory).toBe(external);
    expect(typeof after.does_zap_garbage).toBe("boolean");
    expect(Object.keys(after).sort()).toEqual(Object.keys(require("node:v8").getHeapStatistics()).sort());
  } finally {
    await worker.terminate();
  }
  await require("node:assert").rejects(worker.getHeapStatistics(), { code: "ERR_WORKER_NOT_RUNNING" });
});

it("keeps a shared WebAssembly memory alive after its creating worker exits", async () => {
  const { Worker } = await import("node:worker_threads");
  const worker = new Worker(`
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true });
    new Uint8Array(memory.buffer)[1] = 12;
    require('node:worker_threads').parentPort.postMessage(memory);
  `, { eval: true });
  const exit = new Promise<number>(resolve => worker.on("exit", resolve));
  const memory = await new Promise<{ buffer: SharedArrayBuffer }>((resolve, reject) => {
    worker.on("message", resolve);
    worker.on("error", reject);
  });
  expect(await exit).toBe(0);
  expect(memory.buffer).toBeInstanceOf(SharedArrayBuffer);
  const alias = structuredClone(memory);
  expect(new Uint8Array(alias.buffer)[1]).toBe(12);
  new Uint8Array(memory.buffer)[1]++;
  expect(new Uint8Array(alias.buffer)[1]).toBe(13);
});

it("invalidates cached worker directories when the parent changes cwd", async () => {
  const { spawnSync } = await import("node:child_process");
  const worker = `
    const { parentPort } = require("worker_threads");
    const cwd = process.cwd;
    parentPort.once("message", () => parentPort.postMessage([cwd(), process.cwd()]));
    parentPort.postMessage(cwd());
  `;
  const child = spawnSync(process.execPath, ["-e", `
    const assert = require("node:assert/strict");
    const { Worker } = require("worker_threads");
    const original = process.cwd();
    const w = new Worker(${JSON.stringify(worker)}, { eval: true, execArgv: ["--heapsnapshot-near-heap-limit=1"] });
    w.once("message", cwd => {
      assert.equal(cwd, original);
      process.chdir("..");
      w.once("message", dirs => {
        assert.deepEqual(dirs, [process.cwd(), process.cwd()]);
        console.log("ok");
      });
      w.postMessage(null);
    });
  `], { encoding: "utf8", timeout: 5000 });
  if (child.status !== 0) throw new Error(child.stderr + child.stdout);
  expect(child.stdout.trim()).toBe("ok");
});

it("shares fixed-length arrays by identity across workers only when opted in", async () => {
  expect(typeof (globalThis as any).SharedArray).toBe("undefined");
  const { spawnSync } = await import("node:child_process");
  const entry = String.raw`
    "use strict";
    const assert = require("node:assert/strict");
    const { Worker } = require("node:worker_threads");
    const a = new SharedArray(5), b = new SharedArray(2);
    a[0] = "\ud800🐦\u0000";
    a[1] = b;
    b[1] = a;
    assert(Object.isSealed(a));
    assert(SharedArray.isSharedArray(a) && !SharedArray.isSharedArray({ length: 5 }));
    assert.throws(() => a[5] = 1, TypeError);
    assert.throws(() => a[4] = {}, TypeError);
    assert.equal(Reflect.deleteProperty(a, "1"), false);
    assert.equal(Atomics.compareExchange(a, 2, undefined, NaN), undefined);
    assert(Number.isNaN(Atomics.compareExchange(a, 2, NaN, 2)));
    assert.equal(Atomics.exchange(a, 2, -0), 2);
    assert(Object.is(Atomics.compareExchange(a, 2, 0, 13), -0));
    assert(Object.is(Atomics.load(a, 2), -0));
    const buf = new Int32Array(new SharedArrayBuffer(4));
    Atomics.store(buf, 0, 1);
    assert.equal(Atomics.load(buf, 0), 1);

    const w = new Worker("(" + function () {
      const { workerData: a, parentPort } = require("node:worker_threads");
      const assert = require("node:assert/strict");
      assert.equal(a[0], "\ud800🐦\u0000");
      assert.equal(a[1][1], a);
      Atomics.store(a, 3, "nested");
      a[1][0] = 4;
      a[4] = new SharedArray(1);
      a[4][0] = a;
      parentPort.postMessage([a, a[1], a[4]]);
    } + ")()", { eval: true, workerData: a });

    w.once("message", ([same, child, nested]) => {
      assert.equal(a, same);
      assert.equal(child, b);
      assert.equal(nested, a[4]);
      assert.equal(nested[0], a);
      assert.equal(a[3], "nested");
      assert.equal(b[0], 4);
      console.log("roundtrip");
    });
  `;
  const child = spawnSync(process.execPath, ["--harmony-struct", "-e", entry], {
    encoding: "utf8", timeout: 5000,
  });
  if (child.status !== 0) throw new Error(child.stderr + child.stdout);
  expect(child.stdout.trim()).toBe("roundtrip");
});
