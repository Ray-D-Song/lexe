"use strict";
const fs = require("node:fs");
const path = require("node:path");

// Both possible targets are controlled by this test. Never read a path derived
// from a result unless it is exactly one of these two disposable regular files.
function lookup() {
  const base = fs.realpathSync(process.cwd());
  const root = path.join(base, "root");
  const neighbor = path.join(base, "selected.txt");
  const intended = path.join(root, path.relative(path.parse(base).root, neighbor));
  fs.mkdirSync(path.dirname(intended), { recursive: true });
  fs.writeFileSync(intended, "expected");
  fs.writeFileSync(neighbor, "neighbor");
  process.chdir(root);
  const entry = fs.readdirSync(".", { recursive: true }).find((name) => name.endsWith("selected.txt"));
  if (!entry) return "missing";
  const target = path.resolve(entry);
  if (target !== intended && target !== neighbor) return "unknown path";
  return { absolute: path.isAbsolute(entry), contents: fs.readFileSync(target, "utf8") };
}

// Check the descriptor itself. An error alone cannot prove that no bytes were
// written or that the shared cursor stayed in place.
async function writeRange(api) {
  const file = "range-" + api;
  fs.writeFileSync(file, "abcd");
  const handle = api === "promise" ? await fs.promises.open(file, "r+") : null;
  const fd = handle?.fd ?? fs.openSync(file, "r+");
  const data = Buffer.from("_XYZ_").subarray(1, 4);
  const byte = Buffer.alloc(1);
  const errors = [];
  let callbacks = 0;
  try {
    fs.readSync(fd, byte, 0, 1, null);
    for (const args of [
      [NaN, 1, 0],
      [-1, 1],
      [0.5, 1],
      [2 ** 32, 1],
      ["1", 1],
      [0, -1],
      [1, 3],
      [{ offset: -1, length: 1, position: 2 }],
      [{ offset: 2, length: 2 }],
    ]) {
      try {
        if (handle) {
          const pending = handle.write(data, ...args);
          errors.push(
            await pending.then(
              () => "resolved",
              (e) => ["reject", e.code]
            )
          );
        } else if (api === "sync") {
          errors.push(fs.writeSync(fd, data, ...args));
        } else {
          errors.push(
            await new Promise((resolve) => {
              fs.write(fd, data, ...args, (err) => {
                callbacks++;
                resolve(["callback", err?.code]);
              });
            })
          );
        }
      } catch (e) {
        errors.push(["throw", e.code]);
      }
    }
    await new Promise(setImmediate);
    const contents = fs.readFileSync(file, "utf8");
    const cursor = fs.readSync(fd, byte, 0, 1, null) ? byte.toString() : "eof";
    return { errors, callbacks, contents, cursor };
  } finally {
    if (handle) await handle.close();
    else fs.closeSync(fd);
  }
}

async function worker(mode) {
  const { Worker } = require("node:worker_threads");
  const code = {
    "stack-limit": "function f(){f()} f()",
    "io-terminate": `
      const fs = require("node:fs/promises");
      const {parentPort,workerData}=require("node:worker_threads");
      const {scheduler}=require("node:timers/promises");
      async function cycle(){
        for(let n=0;n<100;n++){
          const handle=await fs.open(workerData);
          await handle.close();
          await scheduler.yield();
        }
      }
      cycle();cycle();parentPort.postMessage("ready");
    `,
    "repeat-terminate":
      'require("node:worker_threads").parentPort.postMessage("ready");setInterval(()=>{},1000)',
    environment:
      'process.env.AUDIT_LOCAL="child"; require("node:worker_threads").parentPort.postMessage(process.env.AUDIT_LOCAL)',
    queue:
      "const {parentPort}=require('node:worker_threads');for(let n=0;n<100;n++)parentPort.postMessage(n);parentPort.close()",
  }[mode];
  if (mode === "environment") process.env.AUDIT_LOCAL = "parent";
  async function sample() {
    const t = new Worker(code, { eval: true, workerData: __filename });
    const messages = [],
      errors = [],
      termination = [];
    const exit = await new Promise((resolve) => {
      t.on("message", (msg) => {
        messages.push(msg);
        if (mode === "io-terminate" || mode === "repeat-terminate") termination.push(t.terminate());
        if (mode === "repeat-terminate") termination.push(t.terminate());
      });
      t.on("error", (e) => errors.push(e.name));
      t.on("exit", resolve);
    });
    return {
      exit,
      messages,
      errors,
      termination: await Promise.all(termination),
      env: process.env.AUDIT_LOCAL,
    };
  }
  return mode === "io-terminate" ? Promise.all(Array.from({ length: 4 }, sample)) : sample();
}

async function load(mode) {
  const root = process.cwd();
  const { createRequire } = require("node:module");
  const { pathToFileURL } = require("node:url");
  const file = (rel) => path.join(root, rel);
  function put(p, content) {
    fs.mkdirSync(path.dirname(file(p)), { recursive: true });
    fs.writeFileSync(file(p), content);
  }
  const local = createRequire(file("index.cjs"));
  const esm = (p) => import(pathToFileURL(file(p)).href);
  const entry = "globalThis.count=(globalThis.count||0)+1;";
  const name = "node_modules/lexe-audit-package/";
  if (mode === "conditions" || mode === "blocked") {
    put(
      name + "package.json",
      JSON.stringify({
        name: "lexe-audit-package",
        type: "module",
        exports: {
          ".": { node: { import: "./esm.js", require: "./cjs.cjs" }, default: "./other.js" },
          "./private": null,
        },
      })
    );
    put(name + "esm.js", entry + 'export default "import"');
    put(name + "cjs.cjs", entry + 'module.exports="require"');
    put(name + "other.js", 'export default "other"');
    put(name + "private.js", entry + "export default 123");
    if (mode === "blocked") {
      try {
        return local("lexe-audit-package/private");
      } catch (e) {
        return [e.code, globalThis.count];
      }
    }
    put("index.mjs", 'export {default} from "lexe-audit-package"');
    return [local("lexe-audit-package"), (await esm("index.mjs")).default, globalThis.count];
  }
  if (mode === "json") {
    put("x.json", '{"x":1}');
    put("json.mjs", 'import value from "./x.json" with { type:"json" }; export default value;');
    const first = local("./x.json");
    const next = (await esm("json.mjs")).default;
    first.x = 2;
    return [first === next, next.x];
  }
  if (mode === "cycle") {
    put("a.cjs", entry + 'exports.ready=false;exports.seen=require("./b.cjs");exports.ready=true;');
    put("b.cjs", entry + 'module.exports=require("./a.cjs").ready;');
    const a = local("./a.cjs");
    return [a.ready, a.seen, a === local("./a.cjs"), globalThis.count];
  }
  if (mode === "boundary") {
    put("package.json", '{"type":"module"}');
    put("sub/package.json", '{"type":"commonjs"}');
    put("sub/c.js", entry + 'module.exports={id:"common"}');
    put("main.js", 'import value from "./sub/c.js";export default value;');
    const x = await esm("main.js");
    return [x.default.id, x.default === local("./sub/c.js"), globalThis.count];
  }
  if (mode === "await") {
    put("idle.mjs", "await new Promise(()=>{});");
    const p = require("node:child_process").spawnSync(process.execPath, [file("idle.mjs")], {
      timeout: 2500,
      killSignal: "SIGKILL",
    });
    return [p.status, p.signal, p.error?.code];
  }
  if (mode === "failed-cache") {
    put("bad.cjs", entry + 'throw Error("stop")');
    const errors = [];
    for (let i = 0; i < 2; i++)
      try {
        local("./bad.cjs");
      } catch (e) {
        errors.push(e.name);
      }
    return [globalThis.count, errors];
  }
  put("a.mjs", entry + "export default {count:globalThis.count}");
  const [x, y] = await Promise.all([esm("a.mjs"), esm("./a.mjs")]);
  const z = await import(pathToFileURL(file("a.mjs")).href + "?2");
  return [x === y, x.default === z.default, z.default.count, globalThis.count];
}

async function responsePressure() {
  const http = require("node:http");
  const { once } = require("node:events");
  let saturated = false,
    bytes = 0,
    written = 0;
  const flow = { callbacks: 0, drains: 0, finishes: 0 };
  const server = http.createServer((_req, res) => {
    const block = Buffer.alloc(4096, 97);
    res.on("finish", () => flow.finishes++);
    res.on("drain", () => {
      flow.drains++;
      flow.empty = res.writableLength === 0 && !res.writableNeedDrain;
      res.end();
    });
    // A peer that never signals pressure must not turn the probe into an
    // unbounded producer. The exact threshold can differ across systems.
    for (let i = 0; i < 256; i++) {
      written += block.length;
      if (!res.write(block, () => flow.callbacks++)) {
        saturated = true;
        flow.pending = res.writableNeedDrain && res.writableLength >= res.writableHighWaterMark;
        return;
      }
    }
    res.end();
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  try {
    const req = http.get({ host: "127.0.0.1", port: server.address().port, agent: false });
    const [response] = await once(req, "response");
    response.on("data", (b) => {
      bytes += b.length;
    });
    await once(response, "end");
    return {
      saturated,
      complete: bytes === written,
      callbacks: flow.callbacks * 4096 === written,
      drains: flow.drains,
      finishes: flow.finishes,
      pending: flow.pending,
      empty: flow.empty,
    };
  } finally {
    server.close();
  }
}

function subprocess(mode) {
  const { spawnSync } = require("node:child_process");
  if (mode === "async-throw") {
    const out = spawnSync(process.execPath, ["-e", "setImmediate(()=>{throw new Error('sentinel')})"], {
      encoding: "utf8",
      timeout: 3000,
    });
    return [out.status, out.signal, out.stderr.includes("sentinel")];
  }
  fs.writeFileSync("before.mjs", "globalThis.ready=1");
  fs.writeFileSync(
    "main.mjs",
    'console.log(JSON.stringify([globalThis.ready,process.argv.slice(1).map(x=>x.split("/").at(-1))]))'
  );
  const out = spawnSync(process.execPath, ["--import", "./before.mjs", "./main.mjs", "arg"], {
    encoding: "utf8",
    timeout: 3000,
  });
  return [out.status, out.signal, out.stdout.trim()];
}

// Use harmless, distinct modules to detect successful imports from the wrong
// root. Both files are always inside the process's private working directory.
async function moduleTarget(mode) {
  const vm = require("node:vm");
  fs.mkdirSync("source");
  const filename = path.resolve("source", "main.js");
  const name = "audit-choice.mjs";
  fs.writeFileSync(path.join("source", name), 'export default "intended"');
  fs.writeFileSync(name, 'export default "neighbor"');
  const options = { filename, importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER };
  const spec =
    mode === "absolute" ? require("node:url").pathToFileURL(path.resolve("source", name)).href : "./" + name;
  const expr = "import(" + JSON.stringify(spec) + ")";
  let value;
  if (mode === "runInThisContext") value = vm.runInThisContext(expr, options);
  else if (mode === "runInNewContext") value = vm.runInNewContext(expr, {}, options);
  else if (mode === "runInContext") value = vm.runInContext(expr, vm.createContext({}), options);
  else if (mode === "compileFunction") value = vm.compileFunction("return " + expr, [], options)();
  else value = new vm.Script(expr, options).runInThisContext();
  return (await value).default;
}

module.exports = async function ({ api, mode, jwk }, check) {
  if (api === "vm") return check(mode, () => moduleTarget(mode));
  if (api === "http") return check(mode, responsePressure);
  if (api === "process") return check(mode, () => subprocess(mode));
  if (api === "buffer")
    return check(mode, () => {
      const buffer = new SharedArrayBuffer(24);
      return [Buffer.byteLength(buffer), Buffer.from(buffer).length, Buffer.from({ buffer }).length];
    });
  if (api === "worker") return check(mode, () => worker(mode));
  if (api === "module") return check(mode, () => load(mode));
  if (api === "fs" && mode === "write-range") {
    for (const entry of ["sync", "callback", "promise"]) await check(entry, () => writeRange(entry));
    return;
  }
  if (api === "fs") return check(mode, lookup);
  if (api === "webcrypto") {
    return check(mode, async () => {
      const key = await globalThis.crypto.subtle.importKey(
        "jwk",
        jwk,
        { name: "RSA-OAEP", hash: "SHA-1" },
        true,
        ["encrypt"]
      );
      return [key.type, key.algorithm.name, key.algorithm.hash.name];
    });
  }
  throw Error("Unknown boundary check");
};
