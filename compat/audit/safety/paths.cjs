// The Node parent owns every fixture and inspects it after the child exits.
// A successful rename of "a%20x" instead of "a x" must be observable.
"use strict";
const fs = require("node:fs");
const { pathToFileURL } = require("node:url");

const pairs = ["rename", "copyFile", "cp", "link", "symlink"];
const singles = ["unlink", "chmod", "rm", "truncate", "writeFile", "appendFile", "open", "mkdir"];
const times = ["utimes", "lutimes"];
const cases = [];
for (const method of [...pairs, ...singles, ...times]) {
  for (const form of ["sync", "callback", "promise"]) {
    for (const path of ["string", "url", "fake", "slice", "view"]) {
      cases.push({ method, form, path, dir: "d" + cases.length });
    }
    if (times.includes(method)) {
      for (const invalid of ["nonfinite", "text", "object"]) {
        cases.push({ method, form, path: "string", invalid, dir: "d" + cases.length });
      }
    }
  }
}

// The result includes the byte count even for graceful close. The controller
// separately checks the original, the second descriptor and the path fallback.
const streams = [
  ["getter", "ok"],
  ["throwing", "EOPTIONS"],
  ["provider", "ERR_METHOD_NOT_IMPLEMENTED"],
  ["offset", "ERR_OUT_OF_RANGE"],
  ["null", "ERR_INVALID_ARG_TYPE"],
  ["signal", "ERR_INVALID_ARG_TYPE"],
];
for (const method of ["createReadStream", "createWriteStream"]) {
  const extra =
    method === "createReadStream"
      ? [
          ["end", "ERR_OUT_OF_RANGE"],
          ["range", "ERR_OUT_OF_RANGE"],
        ]
      : [
          ["flags", "ok"],
          ["readonly", "EBADF"],
          ["encoding", "ERR_UNKNOWN_ENCODING"],
          ["close", "ok"],
          ["cork", "ok"],
          ["explicit", "ok"],
          ["handle", "ok"],
          ["handleEnd", "ok"],
        ];
  for (const [form, expected] of [...streams, ...extra])
    cases.push({ method, form, expected, dir: "d" + cases.length });
}

async function streamCase(method, form, dir) {
  const path = dir + "/b y";
  const fds = [];
  let handle,
    stream,
    gets = 0,
    data = "";
  const options = {
    offset: { start: 2 ** 53 },
    null: { start: null },
    end: { end: 2 ** 53 },
    range: { start: 3, end: 1 },
    signal: { signal: {} },
    encoding: { defaultEncoding: "unknown" },
    readonly: { flags: null },
    flags: {
      get flags() {
        return ++gets === 1 ? "a" : "w";
      },
    },
    throwing: {
      get fd() {
        throw Object.assign(new Error("stop"), { code: "EOPTIONS" });
      },
    },
    explicit: { autoClose: false },
  };
  try {
    if (form === "getter") {
      for (const name of ["a x", "a%20x"]) fds.push(fs.openSync(dir + "/" + name, "r+"));
      options.getter = {
        get fd() {
          return fds[gets++ ? 1 : 0];
        },
        autoClose: false,
      };
    }
    if (["provider", "handle", "handleEnd"].includes(form)) {
      handle = await fs.promises.open(path, "r+");
      options[form] = form === "provider" ? { fd: handle, fs } : { fd: handle };
    }
    stream = fs[method](path, options[form]);
    const read = method === "createReadStream";
    await new Promise((resolve, reject) => {
      stream.on("error", reject);
      stream.once(form === "getter" ? (read ? "end" : "finish") : "close", resolve);
      if (read) {
        stream.on("data", (chunk) => (data += chunk.toString()));
        return;
      }
      if (form === "cork") stream.cork();
      stream.write("a");
      stream.write("bc");
      if (["cork", "close", "explicit"].includes(form)) stream.close();
      else if (form !== "handle") stream.end();
      if (form === "handle" || form === "handleEnd") handle.close().catch(reject);
    });
    return { code: "ok", gets, data, count: read ? stream.bytesRead : stream.bytesWritten };
  } catch (err) {
    return { code: err.code || err.name };
  } finally {
    if (handle) await handle.close();
    for (const fd of fds) fs.closeSync(fd);
  }
}

function argument(name, path) {
  if (path === "url") return pathToFileURL(name);
  if (path === "fake") return { href: pathToFileURL(name).href };
  if (path === "string") return name;
  const bytes = Buffer.from("*" + name + "*").subarray(1, -1);
  return path === "slice" ? bytes : new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
}

async function child() {
  const results = [];
  for (const { method, form, path, dir, invalid, expected } of cases) {
    if (expected) {
      if (dir === process.argv[3]) results.push(await streamCase(method, form, dir));
      continue;
    }
    if (process.argv[3]) continue;
    const args = [argument(dir + "/b y", path)];
    if (pairs.includes(method)) args.unshift(argument(dir + "/a x", path));
    if (method === "chmod") args.push("600");
    if (times.includes(method)) {
      const values = { nonfinite: NaN, text: "2000-01-02", object: { getTime: () => 42000 } };
      args.push(120, invalid ? values[invalid] : new Date(240000));
    }
    if (["open", "writeFile", "appendFile"].includes(method)) args.push("w");
    try {
      let result;
      if (form === "sync") result = fs[method + "Sync"](...args);
      else if (form === "promise") result = await fs.promises[method](...args);
      else
        result = await new Promise((resolve, reject) =>
          fs[method](...args, (err, value) => (err ? reject(err) : resolve(value)))
        );
      if (method === "open") {
        if (form === "promise") await result.close();
        else fs.closeSync(result);
      }
      results.push("ok");
    } catch (error) {
      results.push(error.code || error.name);
    }
  }
  console.log(JSON.stringify(results));
}

function parent(executable) {
  const assert = require("node:assert/strict");
  const { spawnSync } = require("node:child_process");
  const { tmpdir } = require("node:os");
  const { join, resolve } = require("node:path");
  const { isDeepStrictEqual } = require("node:util");
  assert.equal(process.version, "v24.3.0");
  assert.equal(cases.length, 265);
  function run(bin) {
    const cwd = fs.realpathSync(fs.mkdtempSync(join(tmpdir(), "lexe-paths-")));
    try {
      for (const { dir, method } of cases) {
        const root = join(cwd, dir);
        fs.mkdirSync(root);
        fs.writeFileSync(join(root, "a x"), "source");
        fs.writeFileSync(join(root, "a%20x"), "decoy");
        if (!["link", "symlink", "mkdir"].includes(method)) {
          fs.writeFileSync(join(root, "b y"), "old");
          fs.writeFileSync(join(root, "b%20y"), "other");
          if (times.includes(method)) {
            for (const name of ["b y", "b%20y"]) fs.utimesSync(join(root, name), 60, 60);
          }
        }
      }
      // A late I/O exception in one stream must not mask later observations.
      function invoke(...args) {
        const result = spawnSync(bin, [__filename, "--child", ...args], {
          cwd,
          encoding: "utf8",
          timeout: args.length ? 5000 : 30000,
          killSignal: "SIGKILL",
          maxBuffer: 65536,
        });
        if (result.status !== 0 || result.stderr || !result.stdout.trim()) {
          return [
            {
              exit: result.status,
              failure: String(result.error || result.signal || result.stderr || "missing output").slice(
                0,
                512
              ),
            },
          ];
        }
        return JSON.parse(result.stdout);
      }
      const outcomes = invoke();
      assert.equal(outcomes.length, cases.filter((t) => !t.expected).length, JSON.stringify(outcomes[0]));
      for (const test of cases) {
        if (!test.expected) continue;
        const result = invoke(test.dir);
        assert.equal(result.length, 1, test.dir);
        outcomes.push(result[0]);
      }
      assert.equal(outcomes.length, cases.length);
      assert.deepEqual(fs.readdirSync(cwd).sort(), cases.map((t) => t.dir).sort());
      return cases.map(({ dir, method }, i) => {
        const root = join(cwd, dir);
        const files = fs
          .readdirSync(root)
          .sort()
          .map((name) => {
            const file = join(root, name);
            const stat = fs.lstatSync(file);
            if (stat.isSymbolicLink()) return [name, "link", fs.readlinkSync(file).replace(cwd + "/", "")];
            if (stat.isDirectory()) return [name, "dir", stat.mode & 511, fs.readdirSync(file)];
            assert.ok(stat.isFile() && stat.size < 64);
            const fileTimes =
              times.includes(method) && name.startsWith("b") ? [stat.atimeMs, stat.mtimeMs] : [];
            return [name, stat.mode & 511, stat.nlink, fs.readFileSync(file, "hex"), ...fileTimes];
          });
        return { result: outcomes[i], files };
      });
    } finally {
      fs.rmSync(cwd, { recursive: true, force: true });
    }
  }
  const control = run(process.execPath);
  const actual = run(resolve(executable));
  let failures = 0;
  for (const [i, test] of cases.entries()) {
    const valid =
      !test.invalid &&
      !["fake", "view"].includes(test.path) &&
      !(test.method === "cp" && test.path === "slice" && test.form !== "sync");
    if (test.expected) {
      const result = control[i].result;
      assert.equal(result.code, test.expected, JSON.stringify(test));
      if (test.expected === "ok") {
        const read = test.method === "createReadStream";
        assert.equal(result.count, read ? 6 : 3);
        assert.equal(result.gets, ["getter", "flags"].includes(test.form) ? 1 : 0);
        if (read) assert.equal(result.data, "source");
        else {
          const getter = test.form === "getter";
          const hex = control[i].files.find(([name]) => name === (getter ? "a x" : "b y"))[3];
          assert.equal(
            Buffer.from(hex, "hex").toString(),
            getter ? "abcrce" : test.form === "flags" ? "oldabc" : "abc"
          );
        }
      }
    } else {
      assert.equal(control[i].result, valid ? "ok" : "ERR_INVALID_ARG_TYPE", JSON.stringify(test));
    }
    if (times.includes(test.method)) {
      const observed = control[i].files.find(([name]) => name === "b y").slice(-2);
      assert.deepEqual(observed, valid ? [120000, 240000] : [60000, 60000], JSON.stringify(test));
    }
    if (!isDeepStrictEqual(control[i], actual[i])) {
      console.error(JSON.stringify({ test, expected: control[i], actual: actual[i] }));
      failures++;
    }
  }
  console.log(JSON.stringify({ paths: cases.length, failures }));
  if (failures) process.exitCode = 1;
}

if (process.argv[2] === "--child")
  child().catch((err) => {
    console.error(err);
    process.exitCode = 1;
  });
else parent(process.argv[2]);
