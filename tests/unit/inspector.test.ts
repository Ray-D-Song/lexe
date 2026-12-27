import defaultImport from "node:inspector";
import legacyImport from "inspector";
import promisesImport, { Session as PromisesSession } from "node:inspector/promises";
import Module from "node:module";

it("node:inspector should be the same as inspector", () => {
  expect(defaultImport).toStrictEqual(legacyImport);
});

it("url() returns undefined and named/default share the same function", () => {
  expect(typeof defaultImport.url).toBe("function");
  expect(defaultImport.url()).toBeUndefined();
  expect(defaultImport.url).toBe(legacyImport.url);
  expect(defaultImport.default?.url ?? defaultImport.url).toBe(defaultImport.url);
});

it("exposes a Session shim that reports the unavailable Inspector protocol", async () => {
  expect(typeof defaultImport.Session).toBe("function");
  const session = new defaultImport.Session();
  session.connect();
  const error = await new Promise<any>((resolve) => session.post("Runtime.enable", resolve));
  expect(error.code).toBe("ERR_INSPECTOR_NOT_AVAILABLE");
  await expect(session.post("Runtime.enable")).rejects.toThrow("not available");
  session.disconnect();
  await expect(session.post("Runtime.enable")).rejects.toThrow("not connected");
  expect(defaultImport.open).toBeUndefined();
  expect(defaultImport.close).toBeUndefined();
  expect(defaultImport.waitForDebugger).toBeUndefined();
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
  await expect(session.post("Runtime.enable")).rejects.toMatchObject({
    code: "ERR_INSPECTOR_NOT_AVAILABLE",
  });
  session.disconnect();
  await expect(session.post("HeapProfiler.enable")).rejects.toMatchObject({
    code: "ERR_INSPECTOR_NOT_CONNECTED",
  });
});

it("serves live heap statistics over an opt-in loopback inspector socket", async () => {
  const { spawnCapture } = await import("./test-utils");
  const result = await spawnCapture(process.execPath, ["--inspect=0", "-e", `
    const assert = require("node:assert/strict");
    const url = require("node:inspector").url();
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
