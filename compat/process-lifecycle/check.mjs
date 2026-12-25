// This harness owns process timeouts and exit assertions outside the runtime
// under test. Run with: node compat/process-lifecycle/check.mjs <lexe | node>
import assert from "node:assert/strict";
import { execFile, spawn, spawnSync } from "node:child_process";
import { createServer } from "node:http";
import { promisify } from "node:util";
import { closeSync, mkdtempSync, openSync, rmSync, writeFileSync } from "node:fs";
import { constants, tmpdir } from "node:os";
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

test("SIGUSR1 dispatches to current listeners with the platform signal number", unix, () => {
  const entry = fixture("usr1.cjs", `
    const signal = 'SIGUSR1'
    const hold = setInterval(() => {}, 1000)
    process.on(signal, () => { throw Error('removed') })
    process.removeAllListeners(signal)
    process.once(signal, (name, number) => console.log(name, number))
    process.on(signal, () => { console.log('second'); clearInterval(hold) })
    process.kill(process.pid, signal)
  `);
  assert.equal(run(entry), `SIGUSR1 ${constants.signals.SIGUSR1}\nsecond`);
});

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

test("exit cannot restart timers after beforeExit has finished", () => {
  const body = `
    const timer = setTimeout(() => console.log('allowed'), 1)
    process.once('beforeExit', () => setImmediate(() => console.log('before')))
    process.on('exit', () => {
      console.log('exit')
      timer.refresh()
      setTimeout(() => console.log('late timer'), 0)
      setImmediate(() => console.log('late immediate'))
      Promise.resolve().then(() => setInterval(() => console.log('late interval'), 10))
    })
  `;
  assert.equal(run(fixture("natural-exit.cjs", body)), "allowed\nbefore\nexit");
  assert.equal(run(fixture("forced-exit.cjs", body + "process.exit(0)")), "exit");
});

test("unsettled entry and unhandled rejection stop without running later effects", () => {
  const cases = [
    ["stalled.mjs", "await new Promise(() => {})", 13, /unsettled top-level await/],
    ["stalled-parent.mjs", "import './stalled.mjs'", 13, /unsettled top-level await/],
    ["stalled-import.mjs", "await import('./stalled.mjs')", 13, /unsettled top-level await/],
    ["reject.cjs", "Promise.reject(Error('rejected')); setTimeout(() => console.log('late'), 5)", 1, /rejected/],
    ["exit.cjs", "process.exitCode = 7; try { process.exit() } catch {} console.log('late')", 7, /^$/],
  ];
  for (const [file, source, status, diagnostic] of cases) {
    const result = spawnSync(runtime, [fixture(file, source)], { cwd: dir, encoding: "utf8", timeout: 5000 });
    assert.ifError(result.error);
    assert.equal(result.signal, null, [file, result.signal, result.stderr].join("\n"));
    assert.equal(result.status, status, [file, result.stderr].join("\n"));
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

test("require rejects an asynchronous module graph before evaluation and import can run it", () => {
  fixture("data.txt", "payload");
  fixture("read.mjs", `
    import { readFile } from 'node:fs/promises'
    console.log('started')
    export default await readFile('data.txt', 'utf8')
  `);
  fixture("parent-esm.mjs", "export { default } from './read.mjs'");
  const entry = fixture("require-graph.mjs", `
    import { createRequire } from 'node:module'
    const load = createRequire(import.meta.url)
    const attempt = () => {
      try { load('./parent-esm.mjs') } catch (err) { console.log(err.code) }
    }
    attempt()
    console.log((await import('./parent-esm.mjs')).default)
    attempt()
  `);
  assert.equal(run(entry), "ERR_REQUIRE_ASYNC_MODULE\nstarted\npayload\nERR_REQUIRE_ASYNC_MODULE");
});

test("ESM URLs keep search and hash in the cache key and validate attributes on cache hits", () => {
  fixture("with space.mjs", "export default import.meta.url");
  fixture("config.json", '{"n":1}');
  fixture("other.json", '{"n":2}');
  const entry = fixture("urls.mjs", `
    import { createRequire } from 'node:module'
    const load = createRequire(import.meta.url)
    try { createRequire('relative.js') } catch (err) { console.log(err.code) }
    const url = './with%20space.mjs?v=1#part'
    const a = await import(url)
    console.log(a.default === import.meta.resolve(url), a === await import('./with space.mjs?v=1#part'),
      a !== await import('./with%20space.mjs?v=2#part'), a !== await import('./with%20space.mjs?v=1#other'))
    const json = { with: { type: 'json' } }
    const config = (await import('./config.json', json)).default
    console.log(config === load('./config.json'), load('./other.json') === (await import('./other.json', json)).default,
      config !== (await import('./config.json?copy', json)).default)
    try { await import('./config.json') } catch (err) { console.log(err.code) }
    try { await import(url, json) } catch (err) { console.log(err.code) }
  `);
  assert.equal(run(entry), [
    "ERR_INVALID_ARG_VALUE", "true true true true", "true true true",
    "ERR_IMPORT_ATTRIBUTE_MISSING", "ERR_IMPORT_ATTRIBUTE_TYPE_INCOMPATIBLE",
  ].join("\n"));
});

test("a caught module evaluation error does not also trigger unhandledRejection", () => {
  fixture("throw.mjs", "throw Error('module error')");
  const entry = fixture("caught-import.mjs", `
    process.on('unhandledRejection', () => console.log('unexpected'))
    try { await import('./throw.mjs') } catch (err) { console.log(err.message) }
  `);
  assert.equal(run(entry), "module error");
});

test("an idle HTTP agent does not wait for the peer's keep-alive timeout", async () => {
  const server = createServer((_req, res) => res.end("ok"));
  server.keepAliveTimeout = 60000;
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const entry = fixture("keep-alive.cjs", `
    const http = require('node:http')
    const agent = new http.Agent({keepAlive:true})
    const options = { host:'127.0.0.1', port:${server.address().port}, agent }
    http.get(options, res => {
      let data = ''
      res.on('data', chunk => data += chunk)
      res.on('end', () => console.log(data))
    })
  `);
  try {
    const { stdout } = await promisify(execFile)(runtime, [entry], { timeout: 8000, killSignal: "SIGKILL" });
    assert.equal(stdout.trim(), "ok");
  } finally {
    server.closeAllConnections();
    server.close();
  }
});

test("destroying a session releases a backpressured HTTP/2 reader without resuming it", () => {
  const entry = fixture("http2-stop.cjs", `
    const http2 = require('node:http2')
    const server = http2.createServer()
    server.on('stream', stream => {
      stream.on('error', () => {})
      stream.respond()
      stream.end(Buffer.alloc(512 * 1024))
    })
    server.listen(0, '127.0.0.1', () => {
      const session = http2.connect('http://127.0.0.1:' + server.address().port)
      const req = session.request()
      req.on('aborted', () => console.log('unexpected abort'))
      req.on('close', () => console.log('stream'))
      session.on('close', () => { console.log('session'); server.close() })
      req.once('readable', function check() {
        if (req.readableLength < req.readableHighWaterMark) return setImmediate(check)
        session.destroy()
      })
      req.end()
    })
  `);
  assert.equal(run(entry), "stream\nsession");
});

test("an HTTP/2 handler exception reaches uncaughtException and resets only the failed stream", () => {
  const entry = fixture("http2-throw.cjs", `
    const http2 = require('node:http2')
    const server = http2.createServer()
    let failed
    process.once('uncaughtException', (err, origin) => {
      console.log(origin, err.message)
      if (err.message !== 'handler failed') process.exit(2)
      // Node 24.3 delegates recovery to the application. Record this explicitly
      // so the baseline can finish and a missing Lexe reset still fails.
      if (!failed.closed && !failed.destroyed) {
        console.log('application reset')
        failed.close(http2.constants.NGHTTP2_INTERNAL_ERROR)
      }
    })
    server.on('stream', (stream, headers) => {
      if (headers[':path'] === '/bad') {
        failed = stream
        stream.on('error', err => { if (err.code !== 'ERR_HTTP2_STREAM_ERROR') throw err })
        throw Error('handler failed')
      }
      stream.end('recovered')
    })
    server.listen(0, '127.0.0.1', () => {
      const client = http2.connect('http://127.0.0.1:' + server.address().port)
      const bad = client.request({ ':path': '/bad' })
      bad.on('error', err => console.log(err.code))
      bad.once('close', () => {
        const next = client.request()
        next.on('data', chunk => console.log(chunk.toString()))
        next.on('end', () => { client.close(); server.close() })
        next.end()
      })
      bad.end()
    })
  `);
  const recovery = runtime === process.execPath ? "application reset\n" : "";
  assert.equal(run(entry), `uncaughtException handler failed\n${recovery}ERR_HTTP2_STREAM_ERROR\nrecovered`);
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

test("terminate interrupts a blocked worker and releases its port before one exit", () => {
  const entry = fixture("terminate-worker.mjs", `
    import { Worker, postMessageToThread } from "node:worker_threads"
    import { createServer } from "node:net"
    import { once } from "node:events"
    const w = new Worker(\`
      const { parentPort } = require("node:worker_threads")
      // Removing a VM timeout must leave the worker termination hook installed.
      require("node:vm").runInThisContext("1 + 1", {timeout: 1000})
      const server = require("node:net").createServer()
      server.listen(0, "127.0.0.1", () => {
        parentPort.postMessage(server.address().port)
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0)
        while (true) {}
      })
    \`, {eval: true})
    const exits = []
    w.on("exit", (...args) => exits.push(args))
    const [port] = await once(w, "message")
    try { await postMessageToThread(w.threadId, 1, 25) }
    catch (e) { console.log(e.code) }
    const result = await w.terminate()
    const server = createServer().listen(port, "127.0.0.1")
    await once(server, "listening")
    console.log(result, w.threadId, JSON.stringify(exits), server.address().port === port)
    server.close()
  `);
  assert.equal(run(entry), "ERR_WORKER_MESSAGING_TIMEOUT\n1 -1 [[1]] true");
});

test("worker stack limits produce one typed error and leave the parent usable", () => {
  const entry = fixture(
    "worker-overflow.mjs",
    `
    import { Worker } from "node:worker_threads"
    async function run(code, resourceLimits) {
      const worker = new Worker(code, { eval: true, resourceLimits })
      const events = []
      worker.on("error", error => events.push([error.constructor.name, error.message]))
      worker.on("message", value => events.push(value))
      worker.on("exit", code => events.push(code))
      await new Promise(resolve => worker.once("exit", resolve))
      await new Promise(resolve => setImmediate(resolve))
      console.log(JSON.stringify(events))
    }
    for (const limits of [undefined, { stackSizeMb: 0.5 }, { stackSizeMb: 2 }]) {
      await run("function recur() { recur() } recur()", limits)
    }
    await run("process.nextTick(() => { throw new TypeError('async worker') })")
    await run("require('node:worker_threads').parentPort.postMessage('alive')")
  `
  );
  const overflow = [["RangeError", "Maximum call stack size exceeded"], 1];
  assert.deepEqual(
    run(entry)
      .split("\n")
      .map((line) => JSON.parse(line)),
    [overflow, overflow, overflow, [["TypeError", "async worker"], 1], ["alive", 0]]
  );
});

test("worker termination between file I/O and continuation delivery releases the runtime", () => {
  const child = fixture(
    "worker-io.cjs",
    `
    const { parentPort, workerData } = require("node:worker_threads")
    const { open } = require("node:fs/promises")
    const { scheduler } = require("node:timers/promises")
    function barrier(stage) {
      if (workerData !== stage) return
      parentPort.postMessage(stage)
      // Hold this exact turn until terminate() interrupts it. No sleeps
      // or assumptions about relative thread speeds.
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0)
    }
    const pending = open(__filename)
    barrier("submitted")
    pending.then(file => file.close()).then(() => {
      queueMicrotask(() => {
        scheduler.yield().then(() => parentPort.postMessage("unexpected"))
        barrier("delivered")
      })
      barrier("queued")
    })
  `
  );
  const entry = fixture(
    "terminate-io.mjs",
    `
    import { Worker } from "node:worker_threads"
    import { once } from "node:events"
    for (const stage of ["submitted", "queued", "delivered"]) {
      const worker = new Worker(${JSON.stringify(child)}, { workerData: stage })
      const events = []
      worker.on("message", msg => events.push(msg))
      worker.on("error", error => events.push(error.name))
      worker.on("exit", code => events.push(code))
      await once(worker, "message")
      const statuses = await Promise.all([worker.terminate(), worker.terminate()])
      await new Promise(resolve => setImmediate(resolve))
      console.log(JSON.stringify([events, statuses]))
    }
  `
  );
  assert.deepEqual(
    run(entry)
      .split("\n")
      .map((line) => JSON.parse(line)),
    ["submitted", "queued", "delivered"].map((stage) => [
      [stage, 1],
      [1, 1],
    ])
  );
});

test("nested workers deliver queued port messages and release listeners on natural exit", () => {
  const entry = fixture("worker-tree.cjs", `
    const { Worker, parentPort, MessageChannel, isMainThread, workerData } = require("node:worker_threads")
    const { once } = require("node:events")
    if (isMainThread) {
      const refs = []
      async function start() {
        const captured = new Uint8Array(256 * 1024)
        const worker = new Worker(__filename, { workerData: 1 })
        refs.push(new WeakRef(captured), new WeakRef(worker))
        worker.on("message", value => { captured[0] = value })
        const [exit] = await once(worker, "exit")
        console.log(exit, captured[0])
      }
      ;(async () => {
        const { Session } = require("node:inspector/promises")
        const session = new Session()
        session.connect()
        try {
          await start()
          for (let i = 0; i < 2; i++) {
            await new Promise(resolve => setImmediate(resolve))
            await session.post("HeapProfiler.collectGarbage")
          }
          console.log(refs.filter(ref => ref.deref() !== undefined).length)
        } finally {
          session.disconnect()
        }
      })()
    } else if (workerData === 1) {
      const { port1, port2 } = new MessageChannel()
      port1.postMessage(42)
      const child = new Worker(__filename, { workerData: port2, transferList: [port2] })
      port1.once("message", data => { parentPort.postMessage(data); port1.close() })
      child.once("error", err => { throw err })
    } else {
      workerData.once("message", value => {
        workerData.postMessage(value)
        workerData.close()
      })
    }
  `);
  assert.equal(run(entry), "0 42\n0");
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

test("node:test.run executes the requested files and reports failures without failing the caller", () => {
  fixture("mixed.cjs", `
    const {test} = require('node:test')
    process.stdout.write('partial output')
    test.only("first", () => {})
    test("broken", () => { throw Error("intentional") })
  `);
  fixture("next.mjs", `
    import {test, skip} from 'node:test'
    test("planned", t => { t.plan(2); t.assert.ok(true) })
    skip("later")
  `);
  const file = fixture("runner.cjs", `
    const {run} = require('node:test')
    const stream = run({files: ['mixed.cjs', 'next.mjs'], concurrency: false})
    const failed = [], passed = [], events = []
    let counts, success, output = ''
    stream.on('test:fail', e => failed.push([e.name, e.details.error.code]))
    stream.on('test:pass', e => passed.push(e.name))
    stream.on('test:stdout', e => { output += e.message })
    stream.on('test:summary', e => { counts = e.counts; success = e.success })
    stream.on('data', e => { if (e.type === 'test:start') events.push(e.data.name) })
    stream.on('end', () => console.log(JSON.stringify({failed, passed, events, counts, success, output})))
  `);
  const { failed, passed, events, counts, success, output } = JSON.parse(run(file));
  assert.deepEqual(failed, [["broken", "ERR_TEST_FAILURE"], ["planned", "ERR_TEST_FAILURE"]]);
  assert.deepEqual(passed, ["first", "later"]);
  assert.deepEqual(events, ["first", "broken", "planned", "later"]);
  assert.equal(success, false);
  assert.deepEqual([counts.tests, counts.passed, counts.failed, counts.skipped], [4, 1, 2, 1]);
  assert.equal(output, "partial output");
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
