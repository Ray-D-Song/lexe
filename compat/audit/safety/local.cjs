"use strict";
// One child per input. The parent makes the fixtures and checks the files after exit.
const fs = require("node:fs");
const crypto = require("node:crypto");
const { finished } = require("node:stream/promises");
const { Worker } = require("node:worker_threads");
const { once } = require("node:events");
const [group, a, b, c] = process.argv[2].split("/");
const path = "sample";

async function options(op, api, style) {
  const array = [1, 2, 3, 4];
  const proxy = new Proxy(array, {});
  const value = { array, object: {}, proxy, nested: new Proxy(proxy, {}) }[style];
  const buf = Buffer.alloc(4, 46);
  const result = { error: null, callbacks: 0 };
  const handle = api === "handle" ? await fs.promises.open(path, "r") : null;
  const fd = handle?.fd ?? (op === "read" ? fs.openSync(path, "r") : null);
  const args = op === "read" ? [fd, buf, value] : [path, value];
  try {
    if (handle) result.bytes = (await handle.read(buf, value)).bytesRead;
    else if (api === "sync") result.bytes = fs[op + "Sync"](...args);
    else if (api === "promise") await fs.promises[op](...args);
    else {
      let sync = true;
      result.bytes = await new Promise((resolve, reject) => {
        fs[op](...args, (err, bytes) => {
          result.callbacks++;
          result.sync = sync;
          if (err) reject(err);
          else resolve(bytes);
        });
        sync = false;
      });
    }
  } catch (err) {
    result.error = err.code || err.name;
  }
  if (fd !== null) {
    const check = Buffer.alloc(1);
    fs.readSync(fd, check, 0, 1, null);
    result.next = check.toString();
    result.data = buf.toString();
    if (handle) await handle.close();
    else fs.closeSync(fd);
  }
  return result;
}

async function write(kind, mode) {
  let attempts = 0;
  const ops = { open: fs.open, close: fs.close };
  function size(n) {
    attempts++;
    if (mode === "stalled") return 0;
    return mode === "short" && attempts === 1 ? Math.min(n, 2) : n;
  }
  function io(fd, data, pos, cb) {
    const n = size(data.length);
    if (mode === "error" || (mode === "again" && attempts === 1)) {
      const code = mode === "again" ? "EAGAIN" : "EIO";
      return process.nextTick(cb, Object.assign(new Error(code), { code }), 0);
    }
    fs.write(fd, data, 0, n, pos, cb);
  }
  ops.write = (fd, buf, off, len, pos, cb) =>
    io(fd, buf.subarray(off, off + len), pos, (e, n) => cb(e, n, buf));
  if (kind === "writev") {
    ops.writev = (fd, vec, pos, cb) => io(fd, Buffer.concat(vec), pos, (e, n) => cb(e, n, vec));
  }
  let stream;
  if (kind === "handle") {
    const fd = await fs.promises.open(path, "w");
    const original = fd.write.bind(fd);
    fd.write = (buf, off = 0, len = buf.length - off, pos) => original(buf, off, size(len), pos);
    stream = fs.createWriteStream(null, { fd, start: 1 });
  } else {
    // Node 24.3 advances positional writev by the entire vector before its
    // retry. Compare the implicit cursor here. Unit tests also require the
    // correct byte layout for short positional writes.
    stream = fs.createWriteStream(path, { fs: ops, start: kind === "writev" ? undefined : 1 });
  }
  let error = null;
  const done = finished(stream);
  if (kind === "writev") {
    stream.cork();
    stream.write("abc");
    stream.write("def");
    stream.uncork();
    stream.end();
  } else stream.end("abcdef");
  try {
    await done;
  } catch (err) {
    error = err.code || err.name;
  }
  return { error, bytes: stream.bytesWritten, attempts };
}

async function init(limit) {
  const tasks = [];
  const errors = [];
  const record = (e) => errors.push(e.code || e.name);
  for (let n = 0; n < 12; n++) {
    try {
      const worker = new Worker(
        'require("node:worker_threads").parentPort.postMessage(1); setTimeout(() => {}, 160)',
        { eval: true }
      );
      tasks.push(
        new Promise((resolve) => {
          let ready = false;
          worker.on("message", (m) => {
            ready = m === 1;
          });
          worker.on("error", record);
          worker.on("exit", (code) => resolve(code === 0 && ready));
        })
      );
    } catch (e) {
      record(e);
    }
  }
  const success = (await Promise.all(tasks)).filter(Boolean).length;
  // The number of descriptors per worker is implementation specific.
  return {
    accounted: success + errors.length === 12,
    healthy: limit !== "128" || success === 12,
    unexpected: errors.filter(
      (code) => !["ERR_WORKER_INIT_FAILED", "EMFILE", "ENFILE", "ENOENT"].includes(code)
    ),
  };
}

async function fds(tracking, form) {
  const options = { eval: true };
  if (tracking !== "default") options.trackUnmanagedFds = tracking === "true";
  const source =
    'const fs=require("node:fs"), {parentPort}=require("node:worker_threads");' +
    (form === "sync"
      ? 'parentPort.postMessage(fs.openSync("sample","r"));'
      : 'fs.open("sample","r",(err, fd)=>{if(err) throw err; parentPort.postMessage(fd)});');
  const w = new Worker(source, options);
  const [[fd], [exit]] = await Promise.all([once(w, "message"), once(w, "exit")]);
  let open;
  try {
    open = fs.fstatSync(fd).isFile();
  } catch (err) {
    if (err.code !== "EBADF") throw err;
    open = false;
  }
  if (open) fs.closeSync(fd);
  const held =
    process.platform === "linux" &&
    fs.readdirSync("/proc/self/fd").some((name) => {
      try {
        return fs.readlinkSync("/proc/self/fd/" + name) === process.cwd() + "/sample";
      } catch {
        return false;
      }
    });
  return { exit, open, held };
}

async function budget(target, mode) {
  const vm = require("node:vm");
  const sandbox = { marks: [] };
  const loop = "const start = Date.now(); while (Date.now() - start < 120) {}";
  const code =
    mode === "microtask"
      ? "Promise.resolve().then(() => {" + loop + "; marks.push('late')})"
      : "Promise.resolve().then(() => marks.push('done'));" + (mode === "timeout" ? loop : "");
  const opts = { microtaskMode: "afterEvaluate", timeout: mode === "success" ? 1000 : 10 };
  let error = null;
  if (target === "context") vm.createContext(sandbox, opts);
  try {
    if (target === "context") vm.runInContext(code, sandbox, opts);
    else vm.runInNewContext(code, sandbox, opts);
  } catch (e) {
    error = e.code || e.name;
  }
  const atReturn = sandbox.marks.slice();
  await new Promise((resolve) => setTimeout(resolve, 20));
  return { error, atReturn, later: sandbox.marks.slice() };
}

const data = Buffer.from([0x41, 0, 0xff, 0x80, 0x42]);
function update(kind, enc) {
  const h = kind === "hash" ? crypto.createHash("sha256") : crypto.createHmac("sha256", "fixture");
  if (enc === "bytes") h.update(data);
  else h.update(data.toString(enc), enc);
  return { value: h.digest("hex") };
}

function rsa(enc) {
  const key = fs.readFileSync("public.pem");
  const privateKey = fs.readFileSync("private.pem");
  const encrypted =
    enc === "bytes"
      ? crypto.publicEncrypt(key, data)
      : crypto.publicEncrypt({ key: key.toString(enc), encoding: enc }, data.toString(enc));
  return { plaintext: crypto.privateDecrypt(privateKey, encrypted).toString("hex") };
}

async function snapshot(op, mode) {
  const { subtle } = crypto.webcrypto;
  const key = await subtle.importKey("raw", data, { name: "HMAC", hash: "SHA-256" }, false, [
    "sign",
    "verify",
  ]);
  const view = (buf) => {
    const offset = mode === "subview" ? 2 : 0;
    const raw = new Uint8Array(buf.length + 2 * offset);
    raw.set(buf, offset);
    return raw.subarray(offset, offset + buf.length);
  };
  const input = view(data);
  const sig = view(new Uint8Array(await subtle.sign("HMAC", key, data)));
  let pending;
  if (op === "digest") pending = subtle.digest("SHA-256", input);
  else if (op === "sign") pending = subtle.sign("HMAC", key, input);
  else pending = subtle.verify("HMAC", key, sig, input);
  if (mode !== "stable") (op === "signature" ? sig : input).fill(0);
  const result = await pending;
  return { value: typeof result === "boolean" ? result : Buffer.from(result).toString("hex") };
}

const probes = {
  "fs.options": options,
  "fs.write": write,
  "worker.init": init,
  "worker.fds": fds,
  "vm.budget": budget,
  "crypto.update": update,
  "crypto.rsa": rsa,
  "crypto.snapshot": snapshot,
};
Promise.resolve()
  .then(() => probes[group](a, b, c))
  .then(
    (value) => console.log("@@audit " + JSON.stringify(value)),
    (err) => {
      console.error(err);
      process.exitCode = 1;
    }
  );
