"use strict";
// Invoked by fs.mjs in a disposable directory, once per API / input pair.
const fs = require("node:fs");
const [api, key] = process.argv.slice(2);
const method = api.split(".").pop();
const useHandle = api.startsWith("handle.");
const promise = useHandle || api.startsWith("promises.");
const vector = /(?:read|write)v/.test(method);
const file = "target";

function parameters(fd, views) {
  const value = {
    numericString: "2",
    string: "bad",
    null: null,
    false: false,
    fraction: 1.5,
    nan: NaN,
    valid: 2,
    mixed: 2,
    nonArray: 2,
    bigint: 2n,
    offset: 2.5,
    zero: 0.5,
    multiple: 2.5,
  }[key];
  const mode = {
    octal: "0o644",
    fraction: 1.5,
    overflow: 2 ** 32,
    nan: NaN,
    valid: 0o644,
  }[key];
  if (vector) return [...(useHandle ? [] : [fd]), views, value];
  if (method.includes("truncate")) {
    const target = method.startsWith("f") ? fd : file;
    return [
      ...(useHandle ? [] : [target]),
      ...(key === "omitted" ? [] : [value]),
    ];
  }
  if (method.startsWith("rm"))
    return [
      file,
      {
        empty: {},
        directory: {},
        force: { force: true },
        file: { force: "x" },
        maxRetries: { recursive: true, maxRetries: -1 },
        retryDelay: { recursive: true, retryDelay: "x" },
        recursive: { recursive: "yes" },
        invalidForce: { recursive: true, force: "x" },
        valid: { recursive: true },
      }[key],
    ];
  if (method.startsWith("cp"))
    return [
      "source",
      file,
      {
        force: { force: "false" },
        filter: { filter: "no" },
        mode: { mode: "0" },
        recursive: { recursive: 1 },
        incompatible: { dereference: true, verbatimSymlinks: true },
        keep: { force: false },
        overwrite: { force: true },
      }[key],
    ];
  if (method.startsWith("open")) return [file, "w", mode];
  return [
    file,
    "X",
    key === "encoding"
      ? { encoding: "xxx" }
      : key === "signal"
        ? { signal: {} }
        : { mode },
  ];
}

async function run() {
  const handle = useHandle && (await fs.promises.open(file, "r+"));
  const fd = handle
    ? handle.fd
    : vector || method.includes("truncate")
      ? fs.openSync(file, "r+")
      : undefined;
  async function readByte() {
    const buf = Buffer.alloc(1);
    const n = handle
      ? (await handle.read(buf, 0, 1, null)).bytesRead
      : fs.readSync(fd, buf, 0, 1, null);
    return n ? buf[0] : null;
  }
  if (fd !== undefined && (await readByte()) !== 97)
    throw Error("Failed to position fixture");
  const x = Buffer.from("X");
  const views =
    key === "mixed"
      ? [x, {}]
      : key === "nonArray"
        ? false
        : key === "multiple"
          ? [x, Buffer.from("Y")]
          : [x];
  const args = parameters(fd, views);
  const result = { phase: "throw", callbacks: 0 };
  const recordError = (e) => {
    result.error = [e.name, e.code];
  };
  let returned;
  try {
    if (promise) {
      const p = (handle || fs.promises)[method](...args);
      result.phase = "reject";
      returned = await p;
      result.phase = "resolve";
    } else if (method.endsWith("Sync")) {
      returned = fs[method](...args);
      result.phase = "return";
    } else {
      await new Promise((done) => {
        let sync = true;
        fs[method](...args, (error, value) => {
          result.callbacks++;
          result.phase = sync ? "inline" : "callback";
          if (error) recordError(error);
          returned = value;
          done();
        });
        sync = false;
      });
    }
  } catch (e) {
    recordError(e);
  }
  if (method.startsWith("open") && returned != null) {
    if (promise) await returned.close();
    else fs.closeSync(returned);
  }
  if (vector) {
    result.bytes = promise
      ? (returned?.bytesRead ?? returned?.bytesWritten)
      : returned;
    result.views =
      views &&
      views.map((v) => (Buffer.isBuffer(v) ? v.toString("hex") : null));
  }
  if (fd !== undefined) {
    result.next = await readByte();
    if (handle) await handle.close();
    else fs.closeSync(fd);
  }
  process.on("exit", () => fs.writeSync(1, JSON.stringify(result)));
}
run().catch((e) => {
  console.error(e);
  process.exitCode = 1;
});
