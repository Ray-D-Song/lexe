import defaultImport from "node:inspector";
import legacyImport from "inspector";
import promisesImport, { Session as PromisesSession } from "node:inspector/promises";
import Module from "node:module";
import { spawnCapture } from "./test-utils";

it("node:inspector should be the same as inspector", () => {
  expect(defaultImport).toStrictEqual(legacyImport);
});

it("url() returns undefined and named/default share the same function", () => {
  expect(typeof defaultImport.url).toBe("function");
  expect(defaultImport.url()).toBeUndefined();
  expect(defaultImport.url).toBe(legacyImport.url);
  expect(defaultImport.default?.url ?? defaultImport.url).toBe(defaultImport.url);
});

it("exposes heap and event domains without permitting evaluation", async () => {
  const session = new defaultImport.Session();
  session.connect();
  expect(() => session.connect()).toThrow("already connected");
  const error = await new Promise<any>((resolve) => session.post("Runtime.evaluate", resolve));
  expect(error.code).toBe("ERR_INSPECTOR_NOT_AVAILABLE");
  await expect(session.post("Runtime.evaluate")).rejects.toThrow("not available");
  const received: any[] = [];
  session.on("inspectorNotification", event => received.push(event));
  await session.post("Runtime.enable");
  await session.post("Network.enable");
  defaultImport.console.log("a", 2);
  promisesImport.Network.requestWillBeSent({ requestId: "req" });
  await session.post("Network.disable");
  defaultImport.Network.loadingFinished({ requestId: "req" });
  session.disconnect();
  defaultImport.console.warn("ignored");
  expect(received.map(e => e.method)).toEqual([
    "Runtime.executionContextCreated", "Runtime.consoleAPICalled", "Network.requestWillBeSent",
  ]);
  expect(received[1].params.args[1].value).toBe(2);
  expect(received[2].params.requestId).toBe("req");
  await expect(session.post("Runtime.enable")).rejects.toThrow("not connected");
});

it("binds only loopback and disposes the same endpoint through both modules", () => {
  const inspector = defaultImport;
  expect(() => inspector.waitForDebugger()).toThrow("not active");
  expect(() => inspector.open(0, "0.0.0.0")).toThrow(TypeError);
  expect(() => inspector.open(65536)).toThrow(RangeError);
  const lease = inspector.open(0, "localhost");
  try {
    const url = new URL(promisesImport.url()!);
    expect(url.hostname).toBe("127.0.0.1");
    expect(() => promisesImport.open(0)).toThrow("already activated");
    lease[Symbol.dispose]();
    expect(inspector.url()).toBeUndefined();
    inspector.open(+url.port);
    expect(new URL(inspector.url()!).port).toBe(url.port);
  } finally {
    promisesImport.close();
  }
  expect(inspector.url()).toBeUndefined();
});

it("Module.builtinModules includes inspector", () => {
  expect(Module.builtinModules).toContain("inspector");
  expect(Module.builtinModules).toContain("inspector/promises");
});

it("node:inspector/promises exposes promise-based Session and url()", async () => {
  const legacyPromises = require("inspector/promises");
  expect(promisesImport.url).toBe(defaultImport.url);
  expect(promisesImport.url()).toBeUndefined();
  expect(legacyPromises.Session).toBe(PromisesSession);

  const session = new PromisesSession();
  expect(session instanceof defaultImport.Session).toBe(true);
  session.connect();

  await expect(session.post("HeapProfiler.enable")).resolves.toEqual({});
  await expect((session.post as any)("Runtime.enable", () => {})).rejects.toMatchObject({
    code: "ERR_INVALID_ARG_TYPE",
  });
  await expect(session.post("Runtime.enable")).resolves.toEqual({});
  await expect(session.post("Runtime.evaluate")).rejects.toMatchObject({
    code: "ERR_INSPECTOR_NOT_AVAILABLE",
  });
  session.disconnect();
  await expect(session.post("HeapProfiler.enable")).rejects.toMatchObject({
    code: "ERR_INSPECTOR_NOT_CONNECTED",
  });
});

it("sets the inspector port without implicitly opening a listener", async () => {
  const child = await spawnCapture(process.execPath, ["--inspect-port", "127.0.0.1:0", "-e", `
    const assert = require("node:assert/strict");
    const inspector = require("node:inspector");
    assert.equal(process.debugPort, 0);
    assert.equal(inspector.url(), undefined);
    inspector.open();
    assert.ok(process.debugPort > 0);
    assert.equal(process.debugPort, Number(new URL(inspector.url()).port));
    inspector.close();
  `]);
  expect(child.code).toBe(0);
  const denied = await spawnCapture(process.execPath, ["--inspect-port=0.0.0.0:0", "-e", "process.exit(0)"]);
  expect(denied.code).toBe(9);
  expect(denied.stderr).toContain("loopback");
});

it("serves live heap statistics over an opt-in loopback inspector socket", async () => {
  const { spawnCapture } = await import("./test-utils");
  const result = await spawnCapture(process.execPath, ["--inspect=0", "-e", `
    const assert = require("node:assert/strict");
    const url = require("node:inspector").url();
    assert.equal(process.debugPort, Number(new URL(url).port));
    const timer = setTimeout(() => process.exit(2), 5000);
    const socket = new (require("node:http").WebSocket)(url);
    socket.onopen = () => socket.send(JSON.stringify({id:1,method:"Runtime.getHeapUsage"}));
    socket.onmessage = ({data}) => {
      const response = JSON.parse(data);
      if (response.id === 1) {
        assert.ok(response.result.usedSize > 0);
        socket.send(JSON.stringify({id:2,method:"Runtime.evaluate"}));
      } else {
        assert.equal(response.id, 2);
        assert.equal(response.error.code, -32601);
        clearTimeout(timer);
        socket.close();
        console.log("ok");
      }
    };
  `]);
  expect(result.stderr).toMatch(/listening on ws:\/\/127\.0\.0\.1:\d+\//);
  expect(result.code).toBe(0);
  expect(result.stdout).toBe("ok\n");
});

it("services heap requests before and after resuming a blocked Worker", async () => {
  const { spawnCapture } = await import("./test-utils");
  const result = await spawnCapture(process.execPath, ["-e", `
    const assert = require("node:assert/strict");
    const { Worker } = require("node:worker_threads");
    const worker = new Worker(\`
      const { parentPort } = require("node:worker_threads");
      const inspector = require("node:inspector");
      inspector.open(0);
      parentPort.once("message", () => inspector.close());
      parentPort.postMessage(inspector.url());
      inspector.waitForDebugger();
      inspector.Network.loadingFinished({ requestId: "worker" });
    \`, { eval: true });
    const timer = setTimeout(() => process.exit(2), 5000);
    worker.once("message", url => {
      const socket = new WebSocket(url);
      let resumed = false;
      let usage = false;
      socket.onopen = () => {
        socket.send(JSON.stringify({ id: 1, method: "Network.enable" }));
        socket.send(JSON.stringify({ id: 2, method: "Runtime.getHeapUsage" }));
      };
      socket.onmessage = ({data}) => {
        const { id, result, method, params } = JSON.parse(data);
        if (id === 2) {
          assert.ok(result.usedSize > 0);
          socket.send(JSON.stringify({ id: 3, method: "Runtime.runIfWaitingForDebugger" }));
        }
        if (method === "Network.loadingFinished") {
          resumed = params.requestId === "worker";
          socket.send(JSON.stringify({ id: 4, method: "Runtime.getHeapUsage" }));
        }
        if (id === 4) usage = result.usedSize > 0;
        if (usage && resumed) {
          socket.close();
          worker.postMessage("done");
        }
      };
    });
    worker.once("exit", code => {
      assert.equal(code, 0);
      clearTimeout(timer);
      console.log("ok");
    });
  `]);
  if (result.code !== 0) throw new Error(result.stderr || String(result.code));
  expect(result.stdout).toBe("ok\n");
}, 10000);

it("reserves SIGPROF only while the inspector is listening on Unix", async () => {
  if (process.platform === "win32") return;
  const run = await spawnCapture(process.execPath, ["--no-warnings", "-e", `
    const inspector = require("node:inspector");
    process.on("warning", w => console.log(w.message));
    const listen = () => {
      process.on("SIGPROF", () => {});
      process.removeAllListeners("SIGPROF");
    };
    listen();
    inspector.open(0);
    listen();
    inspector.close();
    listen();
  `]);
  expect(run.code).toBe(0);
  expect(run.stdout).toBe("process.on(SIGPROF) is reserved while debugging\n");
});
