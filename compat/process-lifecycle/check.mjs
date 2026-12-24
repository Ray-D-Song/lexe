// This harness owns process timeouts and exit assertions outside the runtime
// under test. Run with: node compat/process-lifecycle/check.mjs <lexe | node>
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { closeSync, mkdtempSync, openSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { after, test } from "node:test";

const runtime =
  process.argv[2] === "node" ? process.execPath : resolve(process.argv[2] || "target/debug/lexe");
const dir = mkdtempSync(join(tmpdir(), "lexe-process-"));
after(() => rmSync(dir, { recursive: true, force: true }));
const unix = { skip: process.platform === "win32" };

function fixture(name, source) {
  const file = join(dir, name);
  writeFileSync(file, source);
  return file;
}

function run(file, options = {}) {
  const result = spawnSync(runtime, [file], {
    cwd: dir,
    encoding: "utf8",
    timeout: 10000,
    killSignal: "SIGKILL",
    ...options,
  });
  assert.ifError(result.error);
  assert.equal(result.status, 0, [file, result.signal, result.stdout, result.stderr].join("\n"));
  return result.stdout.trim();
}

test("SIGTERM reaches the current listener exactly once with its name and number", unix, () => {
  const entry = fixture(
    "signal.cjs",
    `
    const keepAlive = setInterval(() => {}, 1000)
    process.on('SIGINT', () => { throw Error('wrong signal') })
    setTimeout(() => {
      process.once('SIGTERM', (name, number) => {
        console.log(name, number)
        clearInterval(keepAlive)
        setTimeout(() => console.log('clean'), 10)
      })
      process.kill(process.pid, 'SIGTERM')
    }, 40)
  `
  );
  assert.equal(run(entry), "SIGTERM 15\nclean");
});

test("a removed signal listener does not suppress default termination", unix, () => {
  const entry = fixture(
    "default.cjs",
    `
    const fn = () => console.log('unexpected')
    process.on('SIGTERM', fn)
    process.off('SIGTERM', fn)
    process.on('SIGINT', fn)
    process.kill(process.pid, 'SIGTERM')
    // No further event loop turns are available to handle the signal.
    while (true) {}
  `
  );
  const result = spawnSync(runtime, [entry], {
    encoding: "utf8",
    timeout: 10000,
    killSignal: "SIGKILL",
  });
  assert.ifError(result.error);
  assert.equal(result.stdout, "");
  assert.equal(result.signal, "SIGTERM", result.stderr);
});

test("file workers finish naturally after timers and do not abandon live parentPort listeners", () => {
  fixture(
    "worker.mjs",
    `
    import { parentPort, workerData } from 'node:worker_threads'
    if (workerData === 'once') {
      parentPort.once('message', (v) => parentPort.postMessage(v))
    } else if (workerData === 'on') {
      const echo = v => {
        parentPort.postMessage(v)
        parentPort.off('message', echo)
      }
      parentPort.on('message', echo)
    } else if (workerData === 'unref') {
      parentPort.on('message', () => {})
      parentPort.unref()
    }
    setTimeout(() => parentPort.postMessage('ready'), 10)
  `
  );
  const entry = fixture(
    "parent.mjs",
    `
    import { Worker } from 'node:worker_threads'
    for (const mode of ['single', 'once', 'on', 'unref']) {
      const worker = new Worker(new URL('./worker.mjs', import.meta.url), { workerData: mode })
      const seen = []
      worker.on('message', value => {
        seen.push(value)
        if (value === 'ready' && (mode === 'once' || mode === 'on')) {
          setTimeout(() => worker.postMessage('reply'), 30)
        }
      })
      const code = await new Promise((resolve,reject) => {
        worker.once('exit',resolve)
        worker.once('error',reject)
      })
      console.log(mode, seen.join(','), code)
    }
  `
  );
  assert.equal(run(entry), "single ready 0\nonce ready,reply 0\non ready,reply 0\nunref ready 0");
});

test("ticks run at callback boundaries while ESM finishes its microtasks first", () => {
  const order = `
    Promise.resolve().then(() => {
      console.log('promise')
      process.nextTick(() => console.log('from-promise'))
      queueMicrotask(() => console.log('nested-micro'))
    })
    process.nextTick(() => {
      console.log('tick')
      process.nextTick(() => console.log('nested-tick'))
    })
  `;
  const common = "tick\nnested-tick\npromise\nnested-micro\nfrom-promise";
  assert.equal(run(fixture("order.cjs", order)), common);
  assert.equal(run(fixture("order.mjs", order)), "promise\nnested-micro\ntick\nfrom-promise\nnested-tick");
  assert.equal(run(fixture("callback.cjs", `setTimeout(() => { ${order} }, 1)`)), common);
});

test("beforeExit repeats only when callbacks create referenced work", () => {
  const entry = fixture("before.cjs", `
    let n = 0
    process.on('beforeExit', () => {
      console.log(++n)
      if (n === 1) process.nextTick(() => setImmediate(() => console.log('task')))
      else process.nextTick(() => console.log('tick'))
    })
    process.on('exit', code => console.log('exit', code))
  `);
  assert.equal(run(entry), "1\ntask\n2\ntick\nexit 0");
});

test("unsettled entry and unhandled rejection stop without running later effects", () => {
  const cases = [
    ["stalled.mjs", "await new Promise(() => {})", 13, /unsettled top-level await/],
    ["reject.cjs", "Promise.reject(Error('rejected')); setTimeout(() => console.log('late'), 5)", 1, /rejected/],
    ["exit.cjs", "process.exitCode = 7; try { process.exit() } catch {} console.log('late')", 7, /^$/],
  ];
  for (const [file, source, status, diagnostic] of cases) {
    const result = spawnSync(runtime, [fixture(file, source)], { cwd: dir, encoding: "utf8", timeout: 5000 });
    assert.ifError(result.error);
    assert.equal(result.status, status, result.stderr);
    assert.equal(result.stdout, "");
    assert.match(result.stderr, diagnostic);
  }
  const handled = fixture("handled.cjs", `
    const promise = Promise.reject(Error('handled'))
    process.nextTick(() => promise.catch(() => console.log('caught')))
    process.once('uncaughtException', (e, origin) => console.log(origin, e.message))
    Promise.reject(Error('listener'))
    setTimeout(() => console.log('done'), 5)
  `);
  assert.equal(run(handled), "caught\nunhandledRejection listener\ndone");
});

test("a caught module evaluation error does not also trigger unhandledRejection", () => {
  fixture("throw.mjs", "throw Error('module error')");
  const entry = fixture("caught-import.mjs", `
    process.on('unhandledRejection', () => console.log('unexpected'))
    try { await import('./throw.mjs') } catch (err) { console.log(err.message) }
  `);
  assert.equal(run(entry), "module error");
});

test("worker exit, exitCode and chdir never affect the parent", () => {
  fixture("worker-exit.mjs", "process.exit(7)");
  const parent = fixture("worker-parent.mjs", `
    import { Worker } from 'node:worker_threads'
    const cwd = process.cwd()
    const run = (source, options) => new Promise((resolve, reject) => {
      const w = new Worker(source, options)
      w.on('message', msg => console.log(msg))
      w.on('error', reject)
      w.on('exit', code => {console.log('exit', code); resolve()})
    })
    await run(new URL('./worker-exit.mjs', import.meta.url))
    await run('process.exitCode = 5', {eval: true})
    await run("process.exitCode = '-2'; process.exit()", {eval: true})
    await run('setInterval(() => {}, 1000); setTimeout(() => process.exit(3), 5)', {eval: true})
    await run("try { process.chdir('..') } catch (e) { require('node:worker_threads').parentPort.postMessage(e.code) }", {eval:true})
    setTimeout(() => console.log('parent', process.cwd() === cwd), 5)
  `);
  assert.equal(run(parent), "exit 7\nexit 5\nexit -2\nexit 3\nERR_WORKER_UNSUPPORTED_OPERATION\nexit 0\nparent true");
});

test("worker exit releases a listening socket before the parent reuses its port", () => {
  const file = fixture("worker-port.cjs", `
    const { Worker } = require("node:worker_threads")
    const net = require("node:net")
    const worker = new Worker(\`
      const server = require('node:net').createServer()
      server.listen(0, '127.0.0.1', () => {
        require('node:worker_threads').parentPort.postMessage(server.address().port)
        setImmediate(() => process.exit(6))
      })
    \`, { eval: true })
    let port
    worker.on("message", value => { port = value })
    worker.on("exit", code => {
      if (!port) throw Error("missing worker port")
      const server = net.createServer()
      server.listen(port, "127.0.0.1", () => {
        console.log("rebound", code, server.address().port === port)
        server.close()
      })
    })
  `);
  assert.equal(run(file), "rebound 6 true");
});

test("node:test runs standalone and nested failures exactly once and reports them", () => {
  const file = fixture("negative.test.js", `
    const {test, describe, it} = require("node:test")
    const fail = name => { console.log('ran-' + name); throw Error('intentional failure') }
    test("top", () => fail("top"))
    describe("suite", { concurrency: false }, () => it("child", () => fail("child")))
  `);
  const check = (...args) => {
    const result = spawnSync(runtime, args, { cwd: dir, encoding: "utf8", timeout: 10000 });
    assert.ifError(result.error);
    assert.equal(result.status, 1, result.stdout + result.stderr);
    return result.stdout + result.stderr;
  };
  const output = check(file);
  for (const marker of ["ran-top", "ran-child"]) assert.equal(output.split(marker).length, 2, output);
  if (runtime === process.execPath) return;
  assert.match(check("test", "-d", dir, "negative.test"), /0 passed, 2 failed, 0 skipped, 2 tests/);
  fixture("empty.test.js", "void 0");
  assert.match(check("test", "-d", dir, "empty.test"), /No tests registered/);
  assert.match(check("test", "-d", dir, "no-match.test"), /No matching tests/);
});

test("standard descriptors support fstat, read and write without closing the originals", () => {
  const file = fixture(
    "fd.cjs",
    `
    const fs = require('node:fs')
    for (const fd of [0, 1, 2]) fs.fstatSync(fd)
    const first = Buffer.alloc(1)
    fs.readSync(0, first, 0, 1, null)
    fs.writeSync(1, first.toString() + fs.readFileSync(0, 'utf8'))
    console.log(':open')
  `
  );
  assert.equal(run(file, { input: "hello" }), "hello:open");
});

test("readable notifications keep the first chunk for stream consumers", () => {
  const file = fixture(
    "stdin.mjs",
    `
    import { once } from 'node:events'
    import { text } from 'node:stream/consumers'
    import { stdin } from 'node:process'
    import { Readable } from 'node:stream'
    if (!(Symbol.asyncIterator in stdin) || !('read' in stdin)) throw Error('missing stream methods')
    if (stdin !== process.stdin || !(stdin instanceof Readable)) throw Error('wrong stdin')
    await once(stdin, 'readable')
    if (stdin.readableLength) {
      await new Promise(resolve => setTimeout(resolve, 10))
      await once(stdin, 'readable')
    }
    const value = await text(process.stdin)
    console.log(JSON.stringify(value))
  `
  );
  const input = "first🌏" + "z".repeat(96 * 1024);
  assert.equal(run(file, { input }), JSON.stringify(input));
  assert.equal(run(file, { input: "" }), '""');
});

test("an idle, open stdin can be cancelled without pinning the process", async () => {
  const file = fixture(
    "cancel-stdin.mjs",
    `
    import { once } from 'node:events'
    try {
      await once(process.stdin, 'readable', { signal: AbortSignal.timeout(40) })
    } catch (err) {
      console.log(err.name)
      process.stdin.destroy()
    }
  `
  );
  const child = spawn(runtime, [file], {
    cwd: dir,
    stdio: ["pipe", "pipe", "pipe"],
    timeout: 10000,
    killSignal: "SIGKILL",
  });
  let out = "",
    err = "";
  child.stdout.on("data", (data) => (out += data));
  child.stderr.on("data", (data) => (err += data));
  const code = await new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("close", resolve);
  });
  assert.equal(code, 0, err);
  assert.equal(out.trim(), "AbortError");
});

test("text(stdin) works with an inherited file and a slow shell pipe", unix, () => {
  const file = fixture(
    "text.mjs",
    `
    import { fstatSync } from 'node:fs'
    import { text } from 'node:stream/consumers'
    const stat = fstatSync(0)
    console.log(stat.isFile(), stat.isFIFO(), await text(process.stdin))
  `
  );
  const fd = openSync(fixture("input.txt", "file contents"), "r");
  try {
    assert.equal(run(file, { stdio: [fd, "pipe", "pipe"] }), "true false file contents");
  } finally {
    closeSync(fd);
  }
  const result = spawnSync(
    "/bin/sh",
    ["-c", '(printf first; sleep 0.1; printf second) | "$1" "$2"', "sh", runtime, file],
    { encoding: "utf8", timeout: 10000, killSignal: "SIGKILL" }
  );
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout.trim(), "false true firstsecond");
});

test("fork delivers argv, replaces env, and captures all silent stdio before close", unix, () => {
  fixture(
    "child.cjs",
    `
    const { text } = require('node:stream/consumers')
    text(process.stdin).then(input => {
      process.stdout.write('got:' + input)
      process.stderr.write('diagnostic')
      process.send([process.argv[1], process.argv.slice(2), !!process.env.PARENT_ONLY, process.env.CHILD_ONLY], () => process.disconnect())
    })
  `
  );
  const file = fixture(
    "fork.cjs",
    `
    const { fork } = require('node:child_process')
    const child = fork('./child.cjs', ['A B', '--flag', ''], {silent:true, env:{CHILD_ONLY:'yes'}})
    let out = '', err = '', msg
    if (child.stdin !== child.stdio[0] || child.stdout !== child.stdio[1] || child.stderr !== child.stdio[2]) throw Error('wrong stdio')
    child.stdout.on('data', data => out += data)
    child.stderr.on('data', data => err += data)
    child.on('message', data => msg = data)
    child.on('close', code => console.log(JSON.stringify({code, out, err, msg})))
    child.stdin.end('input')
  `
  );
  const actual = JSON.parse(run(file, { env: { ...process.env, PARENT_ONLY: "yes" } }));
  assert.equal(actual.msg[0].split("/").pop(), "child.cjs");
  assert.deepEqual(actual.msg.slice(1), [["A B", "--flag", ""], false, "yes"]);
  assert.deepEqual([actual.code, actual.out, actual.err], [0, "got:input", "diagnostic"]);
});

for (const serialization of ["json", "advanced"]) {
  test(`fork drains sends and exits after its last listener (${serialization})`, unix, () => {
    fixture(
      "once.cjs",
      `
      process.exitCode = 7
      require("node:fs").readFile(__filename, err => {
        if (err) throw err
        process.once("message", msg => {
          process.send({ reply: msg })
          process.send("done")
        })
        process.send("ready")
      })
    `
    );
    const file = fixture(
      "fork-once.cjs",
      `
      const child = require("node:child_process").fork("./once.cjs", { serialization: "${serialization}" })
      const messages = []
      child.on("message", data => {
        messages.push(data)
        if (data === "ready") setTimeout(() => child.send("ping"), 30)
      })
      child.on("close", (code, signal) => console.log(JSON.stringify({ code, signal, messages })))
    `
    );
    assert.deepEqual(JSON.parse(run(file)), {
      code: 7,
      signal: null,
      messages: ["ready", { reply: "ping" }, "done"],
    });
  });
}

test("an eval entry can handle a signal on the first turn", unix, () => {
  const source = `
    const hold = setInterval(() => {}, 5000)
    process.once("SIGTERM", name => { console.log(name); clearInterval(hold) })
    process.kill(process.pid, "SIGTERM")
  `;
  const result = spawnSync(runtime, ["-e", source], {
    encoding: "utf8",
    timeout: 10000,
    killSignal: "SIGKILL",
  });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout.trim(), "SIGTERM");
});

test("fork honors explicit stdio and keeps a disconnect listener alive", unix, () => {
  fixture(
    "disconnect.cjs",
    `
    process.once("disconnect", () => console.log("disconnected", process.connected))
    process.send("ready")
  `
  );
  const file = fixture(
    "fork-stdio.cjs",
    `
    const { fork } = require("node:child_process")
    let error
    try { fork("./disconnect.cjs", {stdio: ["ignore", "ignore", "ignore"]}) }
    catch (e) { error = e.code }
    if (error !== "ERR_CHILD_PROCESS_IPC_REQUIRED") throw Error("missing ipc validation: " + error)
    const child = fork("./disconnect.cjs", {silent: true, stdio: ["ignore", "pipe", "ignore", "ipc"]})
    if (child.stdin || !child.stdout || child.stderr) throw Error("unexpected stdio")
    let output = ""
    child.stdout.on("data", data => output += data)
    child.once("message", value => {
      if (value !== "ready") throw Error("unexpected message")
      setTimeout(() => child.disconnect(), 30)
    })
    Promise.all([
      new Promise(resolve => child.stdout.once("end", resolve)),
      new Promise(resolve => child.once("exit", resolve))
    ]).then(([, code]) => console.log(code, output.trim()))
  `
  );
  assert.equal(run(file), "0 disconnected false");
});

test(
  "fork inherits current process.env and resolves a relative script in the requested cwd",
  unix,
  () => {
    const cwd = mkdtempSync(join(dir, "cwd-"));
    writeFileSync(
      join(cwd, "child.cjs"),
      `
    process.send([process.env.UPDATED, process.argv.slice(2), process.env.NODE_CHANNEL_FD === undefined])
  `
    );
    const file = fixture(
      "fork-inherit.cjs",
      `
    process.env.UPDATED = 'in JS'
    const child = require('node:child_process').fork('./child.cjs', {cwd:${JSON.stringify(cwd)}})
    if (child.stdin || child.stdout || child.stderr) throw Error('expected inherited stdio')
    child.on('message', data => console.log(JSON.stringify(data)))
  `
    );
    assert.deepEqual(JSON.parse(run(file)), ["in JS", [], true]);
  }
);

test("workerData and postMessage preserve circular collections, aliasing and transferred views", () => {
  fixture(
    "graph-worker.mjs",
    `
    import { parentPort, workerData } from 'node:worker_threads'
    const { key, map, set, view, bytes } = workerData
    if (map.get(key) !== set || !set.has(map) || !set.has(set) || !set.has(key)) throw Error('collection references lost')
    if (view.buffer !== bytes || view.byteOffset !== 2 || view.length !== 2 || view[0] !== 1000) throw Error('view lost')
    view[1] = 2000
    workerData.shared = new SharedArrayBuffer(12)
    workerData.words = new Int32Array(workerData.shared, 4, 2)
    Atomics.store(workerData.words, 0, 42)
    parentPort.postMessage(workerData, [bytes])
  `
  );
  const file = fixture(
    "graph-parent.mjs",
    `
    import { Worker } from 'node:worker_threads'
    const key = {}, set = new Set([key]), map = new Map([[key,set]])
    set.add(map).add(set)
    const bytes = new ArrayBuffer(12), view = new Uint16Array(bytes,2,2)
    view[0] = 1000
    const worker = new Worker(new URL('./graph-worker.mjs',import.meta.url), {
      workerData:{key,set,map,view,bytes}, transferList:[bytes]
    })
    if (bytes.byteLength) throw Error('buffer not detached')
    worker.once('online', () => console.log('online'))
    let received
    worker.on('message', data => {
      received = data
      const {key,set,map,view,bytes} = data
      console.log(map.get(key) === set, set.has(key), set.has(set), set.has(map),
        view.buffer === bytes, view.byteOffset, view.length, view[0], view[1])
    })
    worker.on('exit', code => {
      const {shared, words} = received
      console.log('exit', code, words.buffer === shared, words.byteOffset, Atomics.load(words, 0))
    })
  `
  );
  assert.equal(run(file), "online\ntrue true true true true 2 2 1000 2000\nexit 0 true 4 42");
});
