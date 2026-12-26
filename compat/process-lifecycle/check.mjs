// This harness owns process timeouts and exit assertions outside the runtime
// under test. Run with: node compat/process-lifecycle/check.mjs <lexe | node>
import assert from "node:assert/strict";
import { execFile, spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:http";
import { connect as connectHttp2 } from "node:http2";
import { createConnection } from "node:net";
import { createInterface } from "node:readline";
import { connect as connectTls } from "node:tls";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs";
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

test("a peer disconnect releases an HTTP handler before or during the response", () => {
  for (const streaming of [false, true]) {
    const entry = fixture("http-disconnect.cjs", `
    const http = require("node:http")
    const net = require("node:net")
    const streaming = ${streaming}
    let client
    function disconnect() {
      client.destroy()
      server.close(() => console.log("server"))
    }
    const server = http.createServer((req, res) => {
      res.on("close", () => console.log("response"))
      if (!streaming) return disconnect()
      const block = Buffer.alloc(65536)
      for (let i = 0; i < 256; i++) res.write(block)
      res.end()
    })
    server.listen(0, "127.0.0.1", () => {
      client = net.connect(server.address().port, "127.0.0.1", () => {
        client.write("GET / HTTP/1.1\\r\\nHost: 127.0.0.1\\r\\n\\r\\n")
      })
      if (streaming) client.once("data", disconnect)
    })
    `);
    assert.deepEqual(run(entry).split(/\r?\n/).sort(), ["response", "server"]);
  }
});

test("a proxy can pipe an upstream response after the client has disconnected", () => {
  const entry = fixture("http-late-pipe.cjs", `
    const http = require("node:http")
    let url
    const server = http.createServer((req, res) => {
      if (req.url === "/data") return res.end("hello")
      res.once("close", () => {
        console.log("target", res.destroyed)
        http.get(url + "/data", { agent: false }, source => {
          server.close(() => console.log("server"))
          let body = ""
          source.on("data", chunk => { body += chunk })
          source.on("end", () => console.log("end", body))
          source.pipe(res)
        })
      })
      res.destroy()
    })
    server.listen(0, "127.0.0.1", () => {
      url = "http://127.0.0.1:" + server.address().port
      http.get(url).on("error", err => console.log(err.code))
    })
  `);
  assert.deepEqual(run(entry).split(/\r?\n/).sort(), ["ECONNRESET", "end hello", "server", "target true"]);
});

test("an HTTP pipe releases only its own backpressure on close", () => {
  for (const another of [false, true]) {
    const entry = fixture("http-pipe-drain.cjs", `
      const http = require("node:http")
      const { EventEmitter } = require("node:events")
      let finish
      const server = http.createServer((req, res) => {
        finish = () => res.end("b")
        res.write("a")
      })
      server.listen(0, "127.0.0.1", () => {
        http.get("http://127.0.0.1:" + server.address().port, { agent: false }, source => {
          server.close()
          const dropped = new EventEmitter()
          const slow = new EventEmitter()
          dropped.write = () => {
            setImmediate(() => {
              dropped.emit("close")
              console.log("paused", source.isPaused())
              slow.emit("drain")
              finish()
            })
            return false
          }
          slow.write = chunk => chunk.toString() === "b"
          let body = ""
          source.on("data", chunk => { body += chunk })
          source.on("end", () => console.log("end", body))
          source.pipe(dropped, { end: false })
          if (${another}) source.pipe(slow, { end: false })
        })
      })
    `);
    assert.deepEqual(run(entry).split(/\r?\n/), [`paused ${another}`, "end ab"]);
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

test("socket reads distinguish a peer reset from an already requested local destroy", async () => {
  const file = fixture("accepted-reset.cjs", `
    const fs = require("node:fs")
    const kind = process.argv[2]
    const http = kind === "http" || kind === "lenient"
    const server = http
      ? require("node:http").createServer({ insecureHTTPParser: kind === "lenient" })
      : require("node:net").createServer()
    server.on("clientError", e => console.log("clientError", e.code, e.syscall))
    server.on("connection", socket => {
      socket.on("error", e => console.log("socket", e.code, e.syscall))
      socket.on("close", hadError => {
        console.log("close", hadError)
        server.close(() => console.log("closed"))
      })
      function waitForReset() {
        fs.writeSync(1, "accepted " + socket.remotePort + " " + socket.localPort + "\\n")
        // Wait until the parent has sent RST. In the data callback both
        // destroy and the pending read will be ready on the next poll.
        fs.readFileSync(0)
        if (kind === "local") socket.destroy()
      }
      if (kind === "local") socket.once("data", waitForReset)
      else waitForReset()
    })
    server.listen(0, "127.0.0.1", () => fs.writeSync(1, server.address().port + "\\n"))
  `);
  for (const kind of ["net", "http", "lenient", "local"]) {
    const child = spawn(runtime, [file, kind], { cwd: dir, timeout: 10000, killSignal: "SIGKILL" });
    const closed = once(child, "close");
    const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
    let stderr = "";
    child.stderr.on("data", data => stderr += data);
    let client;
    try {
      const port = Number((await lines.next()).value);
      client = createConnection(port, "127.0.0.1");
      await once(client, "connect");
      if (kind === "local") client.write("read");
      const accepted = (await lines.next()).value;
      const local = client.localPort;
      const reset = once(client, "close");
      client.resetAndDestroy();
      await reset;
      child.stdin.end();
      assert.equal(accepted, `accepted ${local} ${port}`, kind);
      const events = [];
      for await (const line of lines) events.push(line);
      assert.deepEqual(await closed, [0, null], kind + " " + stderr);
      const expected = kind === "local"
        ? ["close false", "closed"]
        : ["socket ECONNRESET read", "close true", "closed"];
      if (kind === "http" || kind === "lenient") expected.unshift("clientError ECONNRESET read");
      assert.deepEqual(events, expected, kind);
    } finally {
      client?.destroy();
      if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
      await closed;
    }
  }
});

const certs = fileURLToPath(new URL("../../libs/lexe_test_tls/data/", import.meta.url));

async function observeServer(file, args, check) {
  const child = spawn(runtime, [file, ...args], { cwd: certs, timeout: 10000, killSignal: "SIGKILL" });
  const closed = once(child, "close");
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  let stderr = "";
  child.stderr.on("data", chunk => stderr += chunk);
  try {
    const port = Number((await lines.next()).value);
    assert.ok(port > 0, args.join(" ") + " " + stderr);
    await check(port);
    const events = [];
    for await (const line of lines) events.push(line);
    assert.deepEqual(await closed, [0, null], args.join(" ") + " " + stderr);
    return events;
  } finally {
    if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
    await closed;
  }
}

test("TLS servers distinguish an encrypted connection from a verified client", async () => {
  const file = fixture("server-identity.cjs", `
    const read = require("node:fs").readFileSync
    const [mode, anchor] = process.argv.slice(2)
    const opts = { key: read("server.key"), cert: read("server.pem"), ca: read(anchor) }
    if (anchor === "intermediate.pem") opts.allowPartialTrustChain = true
    if (mode !== "default") {
      opts.requestCert = true
      opts.rejectUnauthorized = mode === "strict"
    }
    const server = require("node:tls").createServer(opts, socket => {
      console.log("accepted", socket.authorized, Boolean(socket.authorizationError),
        socket.getPeerCertificate().subject?.CN || "-")
      socket.end("ok")
      server.close()
    })
    server.on("tlsClientError", () => {
      console.log("rejected")
      server.close()
    })
    server.listen(0, "127.0.0.1", () => console.log(server.address().port))
  `);
  // The same client certificate chains to root.pem directly. It cannot
  // chain to the intermediate that signed the separate chain_leaf fixture.
  for (const [mode, sendCert, anchor, expected] of [
    ["default", false, "root.pem", "accepted false false -"],
    ["default", true, "root.pem", "accepted false false -"],
    ["optional", false, "root.pem", "accepted false true -"],
    ["optional", true, "intermediate.pem", "accepted false true test-client"],
    ["optional", true, "root.pem", "accepted true false test-client"],
    ["strict", false, "root.pem", "rejected"],
    ["strict", true, "intermediate.pem", "rejected"],
    ["strict", true, "root.pem", "accepted true false test-client"],
  ]) {
    const label = [mode, sendCert, anchor].join(" ");
    let body = "";
    const events = await observeServer(file, [mode, anchor], async port => {
      const client = connectTls({
        host: "127.0.0.1", port, servername: "localhost",
        ca: readFileSync(join(certs, "root.pem")),
        ...(sendCert && {
          cert: readFileSync(join(certs, "client.pem")),
          key: readFileSync(join(certs, "client.key")),
        }),
      });
      client.on("data", chunk => body += chunk);
      const error = await new Promise(resolve => {
        let failure;
        client.on("error", e => failure = e);
        client.on("close", () => resolve(failure));
      });
      if (expected !== "rejected") assert.ifError(error);
    });
    assert.deepEqual(events, [expected], label);
    assert.equal(body, expected === "rejected" ? "" : "ok", label);
  }
});

test("HTTP/2 closes the listener without discarding streams on the active session", async () => {
  const file = fixture("h2-listener-close.cjs", `
    const http2 = require("node:http2")
    const read = require("node:fs").readFileSync
    const server = process.argv[2] === "https"
      ? http2.createSecureServer({ key: read("server.key"), cert: read("server.pem") })
      : http2.createServer()
    const streams = []
    server.on("stream", stream => {
      streams.push(stream)
      if (streams.length !== 2) return
      for (const s of streams) {
        const n = s.id
        s.on("finish", () => console.log("finish", n))
        s.respond({ ":status": 200 })
        s.end(Buffer.alloc(139837, n))
      }
      server.close(() => console.log("closed"))
    })
    server.listen(0, "127.0.0.1", () => console.log(server.address().port))
  `);
  for (const scheme of ["http", "https"]) {
    const events = await observeServer(file, [scheme], async port => {
      const client = connectHttp2(scheme + "://127.0.0.1:" + port, scheme === "https"
        ? { servername: "localhost", ca: readFileSync(join(certs, "root.pem")) }
        : {});
      try {
        await Promise.all([1, 3].map(async n => {
          const req = client.request();
          const finished = once(req, "close");
          const chunks = [];
          req.on("data", chunk => chunks.push(chunk));
          req.end();
          await finished;
          assert.equal(req.rstCode, 0, scheme + " stream " + n);
          const body = Buffer.concat(chunks);
          assert.equal(body.length, 139837);
          assert.ok(body.equals(Buffer.alloc(139837, n)));
        }));
        client.close();
      } catch (err) {
        client.destroy();
        throw err;
      }
    });
    assert.equal(events.pop(), "closed");
    assert.deepEqual(events.sort(), ["finish 1", "finish 3"]);
  }
});

test("HTTP/2 drains a paused upload after the client receives an early response", () => {
  const entry = fixture("http2-upload.cjs", `
    const fs = require("node:fs")
    const http2 = require("node:http2")
    const { Writable } = require("node:stream")
    const expected = Buffer.alloc(49151)
    for (let i = 0; i < expected.length; i++) expected[i] = i % 251
    const server = http2.createServer()
    server.on("stream", stream => {
      // Leave DATA in the transport queue as well as the JS readable queue.
      if (process.env.SINK !== "buffered") stream._readableState.highWaterMark = 1
      const dest = new Writable({
        highWaterMark: 1,
        write(chunk, _, done) {
          fs.appendFileSync("upload", chunk)
          setTimeout(done, 20)
        }
      })
      dest.on("finish", () => console.log("saved", fs.readFileSync("upload").equals(expected)))
      stream.on("end", () => console.log("end"))
      stream.on("close", () => console.log("close", stream.rstCode))
      stream.session.on("close", () => console.log("session"))
      if (process.env.SINK === "paused") {
        stream.pause()
        setTimeout(() => { stream.pipe(dest); stream.resume() }, 20)
      } else {
        stream.pipe(dest)
      }
      stream.respond()
      stream.end()
    })
    server.listen(0, "127.0.0.1", () => {
      const client = http2.connect("http://127.0.0.1:" + server.address().port)
      client.on("close", () => server.close())
      const req = client.request({ ":method": "POST" })
      req.on("close", () => client.close())
      req.resume()
      req.end(expected)
    })
  `);
  for (const SINK of ["blocked", "buffered", "paused"]) {
    rmSync(join(dir, "upload"), { force: true });
    const events = run(entry, { env: { ...process.env, SINK } }).split(/\r?\n/);
    assert.deepEqual(events.filter(e => e !== "saved true"), ["end", "close 0", "session"]);
    assert.equal(events.filter(e => e === "saved true").length, 1);
  }
});

test("HTTP/2 delivers bursts of small writes and their callbacks in order in both directions", () => {
  const entry = fixture("http2-small-writes.cjs", `
    const assert = require("node:assert/strict")
    const http2 = require("node:http2")
    const blocks = Array.from({ length: 4000 }, (_, i) => Buffer.alloc(6, i % 251))
    const expected = Buffer.concat([...blocks, Buffer.from("tail")])
    function write(stream, side) {
      const acks = []
      for (const [i, chunk] of blocks.entries()) {
        if (i % 400 === 0) stream.write(chunk, err => { assert.ifError(err); acks.push(i) })
        else stream.write(chunk)
      }
      stream.end("tail", () => {
        assert.deepEqual(acks, Array.from({ length: 10 }, (_, i) => i * 400))
        console.log(side, "sent")
      })
    }
    function read(stream, side, done) {
      const chunks = []
      stream.on("data", chunk => chunks.push(chunk))
      stream.on("end", () => {
        assert.ok(Buffer.concat(chunks).equals(expected))
        console.log(side, "received")
        done()
      })
    }
    const server = http2.createServer()
    server.on("stream", stream => read(stream, "server", () => write(stream, "server")))
    server.listen(0, "127.0.0.1", () => {
      const client = http2.connect("http://127.0.0.1:" + server.address().port)
      const stream = client.request({ ":method": "POST" })
      read(stream, "client", () => { client.close(); server.close() })
      write(stream, "client")
    })
  `);
  assert.deepEqual(run(entry).split(/\r?\n/).sort(), [
    "client received", "client sent", "server received", "server sent",
  ]);
});

test("HTTP/2 resets settle pending writes without a successful finish in either direction", () => {
  const file = fixture("h2-cancel.cjs", `
    const h2 = require("node:http2")
    const { SIDE: side, ACTION: action } = process.env
    const server = h2.createServer()
    let client, received = 0, events = []
    function send(s) {
      s.on("finish", () => events.push("finish"))
      s.on("error", e => events.push(e.code))
      s.on("close", () => {
        events.push("close " + s.rstCode + " " + s.writableFinished)
        client.close()
        server.close()
      })
      const body = Buffer.alloc(2 * 1024 * 1024, 42)
      if (action !== "2") s.write(body, e => events.push("write " + (e?.code || "ok")))
      s.end(action === "2" ? body : undefined, e => events.push("end " + (e?.code || "ok")))
    }
    function read(s) {
      s.on("error", () => {})
      s.on("data", chunk => {
        if (!received && action !== "full") s.close(Number(action))
        received += chunk.length
      })
    }
    server.on("stream", s => {
      if (side === "response") {
        s.respond({ ":status": 200 })
        send(s)
      } else {
        read(s)
        if (action === "full") s.on("end", () => { s.respond({ ":status": 200 }); s.end("done") })
      }
    })
    server.listen(0, "127.0.0.1", () => {
      client = h2.connect("http://127.0.0.1:" + server.address().port)
      if (side === "response") {
        const s = client.request()
        read(s)
        s.end()
      } else {
        const s = client.request({ ":method": "POST" })
        s.resume()
        send(s)
      }
    })
    process.on("exit", () => console.log(JSON.stringify([received, ...events])))
  `);
  for (const SIDE of ["request", "response"]) {
    for (const [ACTION, expected] of [
      ["full", ["write ok", "end ok", "finish", "close 0 true"]],
      ["8", ["close 8 false", "write ECANCELED", "end ECANCELED"]],
      ["2", ["ERR_HTTP2_STREAM_ERROR", "close 2 false", "end ERR_HTTP2_STREAM_ERROR"]],
    ]) {
      const output = run(file, { env: { ...process.env, SIDE, ACTION } });
      const [bytes, ...events] = JSON.parse(output);
      if (ACTION === "full") assert.equal(bytes, 2 * 1024 * 1024);
      else assert.ok(bytes > 0 && bytes < 2 * 1024 * 1024);
      assert.deepEqual(events, expected, SIDE + " " + ACTION);
    }
  }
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

test("worker process.exit runs synchronous exit listeners but no pending callbacks", () => {
  const modes = ["entry", "timer", "promise", "io", "port", "dns", "channel", "broadcast", "nested"];
  const entry = fixture("worker-exit-jobs.cjs", `
    const { Worker, isMainThread, parentPort, workerData, MessageChannel, BroadcastChannel } =
      require("node:worker_threads")
    const fs = require("node:fs")
    if (isMainThread) {
      ;(async () => {
        for (const mode of ${JSON.stringify(modes)}) {
          const messages = []
          const w = new Worker(__filename, { workerData: mode })
          w.on("message", value => messages.push(value))
          const code = await new Promise((resolve, reject) => {
            w.once("error", reject)
            w.once("exit", resolve)
            if (mode === "port") w.postMessage("quit")
          })
          console.log(mode, code, messages.join(","))
        }
      })().catch(error => { console.error(error); process.exitCode = 1 })
    } else {
      function mark(value) {
        fs.appendFileSync("worker-effects", workerData + " " + value + "\\n")
        parentPort.postMessage(value)
      }
      process.once("beforeExit", () => mark("beforeExit"))
      let exiting = false
      function quit() {
        if (exiting) return mark("late")
        exiting = true
        process.once("exit", code => {
          mark("exit" + code)
          queueMicrotask(() => mark("exitJob"))
          fs.promises.stat(".").then(() => mark("exitPromise"))
        })
        process.nextTick(() => mark("tick"))
        Promise.resolve().then(() => mark("reaction"))
        fs.stat(".", () => mark("callback"))
        setTimeout(() => mark("timer"), 0)
        process.exit(9)
        mark("after")
      }
      if (workerData === "entry") quit()
      if (workerData === "timer") setTimeout(quit, 0)
      if (workerData === "promise") Promise.resolve().then(quit)
      if (workerData === "io") fs.stat(".", quit)
      if (workerData === "port") parentPort.once("message", quit)
      if (workerData === "channel") {
        const { port1, port2 } = new MessageChannel()
        port1.on("message", quit)
        for (let i = 0; i < 16; i++) port2.postMessage(i)
      }
      if (workerData === "broadcast") {
        const sender = new BroadcastChannel(__filename)
        const receiver = new BroadcastChannel(__filename)
        receiver.onmessage = quit
        for (let i = 0; i < 16; i++) sender.postMessage(i)
      }
      if (workerData === "nested") {
        const child = new Worker(\`
          const { parentPort } = require("node:worker_threads")
          for (let i = 0; i < 16; i++) parentPort.postMessage(i)
          Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0)
        \`, { eval: true })
        child.on("message", quit)
        child.on("exit", () => mark("childExit"))
      }
      if (workerData === "dns") {
        // Exit after the query is actually in flight. Never send a response.
        const server = require("node:dgram").createSocket("udp4")
        server.once("message", quit)
        server.bind(0, "127.0.0.1", () => {
          const resolver = new (require("node:dns").Resolver)({ timeout: 1000, tries: 1 })
          resolver.setServers(["127.0.0.1:" + server.address().port])
          resolver.resolve4("pending.test", () => mark("dns"))
        })
      }
    }
  `);
  assert.equal(run(entry), modes.map(mode => mode + " 9 exit9").join("\n"));
  assert.equal(readFileSync(join(dir, "worker-effects"), "utf8"),
    modes.map(mode => mode + " exit9\n").join(""));
});

test("uncaught deferred errors stop the failing isolate and respect exception handlers", () => {
  for (const source of ["queueMicrotask(fail)", "fs.stat('.', fail)"]) {
    const body = `
      const fs = require("node:fs")
      if (!require("node:worker_threads").isMainThread) {
        process.once("exit", code => {
          fs.appendFileSync("deferred-exit", code + "/" + process.exitCode)
          process.exitCode = 82
        })
      }
      function fail() {
        setTimeout(() => fs.appendFileSync("deferred-effects", "later"), 5)
        throw Error("deferred-failure")
      }
      ${source}
    `;
    const entry = fixture("deferred-error.cjs", body);
    const result = spawnSync(runtime, [entry], { cwd: dir, encoding: "utf8", timeout: 10000 });
    assert.ifError(result.error);
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, /deferred-failure/);
    const parent = fixture("deferred-parent.cjs", `
      const { Worker } = require("node:worker_threads")
      const w = new Worker("./deferred-error.cjs")
      w.on("error", error => console.log("error", error.message))
      w.on("exit", code => console.log("exit", code))
    `);
    assert.equal(run(parent), "error deferred-failure\nexit 82");
    assert.equal(readFileSync(join(dir, "deferred-exit"), "utf8"), "1/1");
    rmSync(join(dir, "deferred-exit"));
    assert.throws(() => readFileSync(join(dir, "deferred-effects")), { code: "ENOENT" });

    const handled = fixture("deferred-listener.cjs", `
      process.once("uncaughtException", error => console.log("handled", error.message))
      ${body}
    `);
    assert.equal(run(handled), "handled deferred-failure");
    assert.equal(readFileSync(join(dir, "deferred-effects"), "utf8"), "later");
    rmSync(join(dir, "deferred-effects"));
  }
});

test("retaining exited Workers does not retain their I/O descriptors", {
  skip: !["linux", "darwin"].includes(process.platform),
}, () => {
  const entry = fixture("worker-descriptors.cjs", `
    const { Worker } = require("node:worker_threads")
    const { once } = require("node:events")
    const fs = require("node:fs")
    const dir = process.platform === "linux" ? "/proc/self/fd" : "/dev/fd"
    const retained = []
    async function batch() {
      for (let i = 0; i < 4; i++) {
        const w = new Worker("require('node:worker_threads').parentPort.postMessage('ready')", { eval: true })
        retained.push(w)
        const [[message], [code]] = await Promise.all([once(w, "message"), once(w, "exit")])
        if (message !== "ready" || code !== 0) throw Error("worker failed")
      }
      await new Promise(resolve => setImmediate(resolve))
      return fs.readdirSync(dir).length
    }
    ;(async () => {
      // Warm up the parent's own worker support before comparing counts.
      const before = await batch()
      const after = await batch()
      console.log(retained.length, before, after)
    })()
  `);
  const [workers, before, after] = run(entry).split(" ").map(Number);
  assert.equal(workers, 8);
  assert.ok(before > 0 && after <= before, `descriptor count grew from ${before} to ${after}`);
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

test("a file size limit returns EFBIG after a short write and leaves the process usable", unix, () => {
  const kinds = ["sync", "append", "promise", "callback", "handle", "stream", "vector", "fd", "writev"];
  const file = fixture("file-size-limit.cjs", `
    const fs = require("node:fs")
    const data = Buffer.alloc(65536)
    for (let i = 0; i < data.length; i++) data[i] = i % 251
    async function write(kind, result) {
      switch (kind) {
        case "sync": return fs.writeFileSync(kind, data)
        case "append": return fs.appendFileSync(kind, data)
        case "promise": return fs.promises.writeFile(kind, data)
        case "callback":
          return new Promise((resolve, reject) => {
            fs.writeFile(kind, data, err => err ? reject(err) : resolve())
          })
        case "handle": {
          const handle = await fs.promises.open(kind, "w")
          try { await handle.writeFile(data) } finally { await handle.close() }
          return
        }
        case "stream":
        case "vector":
          return new Promise((resolve, reject) => {
            const stream = fs.createWriteStream(kind)
            stream.once("error", err => {
              result.written = stream.bytesWritten
              reject(err)
            })
            stream.once("finish", () => { result.finished = true; resolve() })
            if (kind === "stream") return stream.end(data)
            stream.cork()
            stream.write(data.subarray(0, 256))
            stream.write(data.subarray(256))
            stream.end()
          })
        default: {
          const fd = fs.openSync(kind, "w")
          try {
            result.written = kind === "fd"
              ? fs.writeSync(fd, data)
              : fs.writevSync(fd, [data.subarray(0, 256), data.subarray(256)])
            fs.writeSync(fd, data.subarray(result.written))
          } finally { fs.closeSync(fd) }
        }
      }
    }
    ;(async () => {
      const results = []
      for (const kind of ${JSON.stringify(kinds)}) {
        const result = { kind }
        try { await write(kind, result) }
        catch (err) { result.code = err.code; result.syscall = err.syscall }
        results.push(result)
      }
      setImmediate(() => console.log(JSON.stringify(results)))
    })()
  `);
  function observe(exe) {
    const cwd = mkdtempSync(join(dir, "limit-"));
    for (const kind of kinds) writeFileSync(join(cwd, kind), "base");
    // The shell's limit unit is platform-dependent. Isolate it to the child
    // and compare the actual prefix on disk with the local Node control.
    const child = spawnSync("/bin/sh", ["-c", 'ulimit -f 1 && exec "$@"', "limited", exe, file], {
      cwd, encoding: "utf8", timeout: 10000, killSignal: "SIGKILL",
    });
    assert.ifError(child.error);
    assert.equal(child.signal, null, child.stderr);
    assert.equal(child.status, 0, child.stderr);
    const results = JSON.parse(child.stdout);
    assert.deepEqual(results.map(r => r.kind), kinds);
    return results.map(result => {
      assert.equal(result.code, "EFBIG", result.kind);
      assert.equal(result.syscall, "write");
      assert.equal(result.finished, undefined);
      const bytes = readFileSync(join(cwd, result.kind));
      assert.ok(bytes.length > 4 && bytes.length < 65536);
      if ("written" in result) assert.equal(result.written, bytes.length);
      return { result, bytes };
    });
  }
  const control = observe(process.execPath);
  if (runtime !== process.execPath) assert.deepEqual(observe(runtime), control);
});

test("a thrown execFile callback reaches the parent exception handler without keeping it alive", () => {
  const file = fixture("throw-callback.cjs", `
    const { execFile } = require("node:child_process")
    if (process.argv[2]) process.on("uncaughtException", err => console.log("caught", err.message))
    execFile(process.execPath, ["-e", "0"], err => {
      if (err) throw err
      console.log("callback")
      throw Error("callback failure")
    })
  `);
  for (const handled of [false, true]) {
    const child = spawnSync(runtime, handled ? [file, "catch"] : [file], {
      cwd: dir, encoding: "utf8", timeout: 10000, killSignal: "SIGKILL",
    });
    assert.ifError(child.error);
    assert.equal(child.signal, null, child.stderr);
    assert.equal(child.status, handled ? 0 : 1, child.stderr);
    assert.equal(child.stdout.trim(), handled ? "callback\ncaught callback failure" : "callback");
    if (!handled) assert.match(child.stderr, /Error: callback failure/);
  }
});

test("redirected stdin runs as a script, with and without an explicit dash", () => {
  for (const args of [[], ["-", "--value"]]) {
    const result = spawnSync(runtime, args, {
      cwd: dir,
      input: 'setImmediate(() => console.log(__filename, require("path").basename("a/b"), process.argv[2] || "none"))',
      encoding: "utf8",
      timeout: 10000,
      killSignal: "SIGKILL",
    });
    assert.ifError(result.error);
    assert.equal(result.signal, null, result.stderr);
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.stderr, "");
    assert.equal(result.stdout.trim(), `[stdin] b ${args[1] || "none"}`);
  }
});

test("pausing stdin a second time permits exit while the parent still holds the pipe", async () => {
  const file = fixture("pause-stdin.cjs", `
    process.stdin.resume()
    setImmediate(() => {
      process.stdin.pause()
      setImmediate(() => {
        process.stdin.resume()
        setImmediate(() => {
          process.stdin.pause()
          console.log("paused")
        })
      })
    })
  `);
  const child = spawn(runtime, [file], { timeout: 10000, killSignal: "SIGKILL" });
  let output = "";
  child.stdout.on("data", chunk => output += chunk);
  const [code, signal] = await new Promise((resolve, reject) => {
    child.on("error", reject);
    child.on("close", (code, signal) => resolve([code, signal]));
  });
  assert.equal(signal, null);
  assert.equal(code, 0);
  assert.equal(output.trim(), "paused");
});

for (const mode of ["sized", "paused"]) {
  test(`child stdout delivers every byte before end and close (${mode})`, () => {
    const producer = fixture("produce.cjs", `
      const bytes = Buffer.alloc(262145)
      for (let i = 0; i < bytes.length; i++) bytes[i] = i % 251
      process.stdout.write(bytes)
    `);
    const reader = fixture("consume.cjs", `
      const child = require("child_process").spawn(${JSON.stringify(process.execPath)}, [${JSON.stringify(producer)}])
      const out = child.stdout
      let received = 0
      function consume(bytes) {
        for (const byte of bytes) {
          if (byte !== received % 251) throw Error("wrong byte at " + received)
          received++
        }
      }
      if (${JSON.stringify(mode)} === "sized") {
        out.on("readable", () => {
          let data
          while ((data = out.read(131072)) !== null) consume(data)
        })
      } else {
        out.on("data", data => {
          consume(data)
          out.pause()
          setTimeout(() => out.resume(), 12)
        })
      }
      out.on("end", () => console.log("end", received))
      child.on("close", (code, signal) => console.log("close", received, code, signal))
    `);
    assert.deepEqual(run(reader).split(/\r?\n/), ["end 262145", "close 262145 0 null"]);
  });
}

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
