"use strict";
const { once } = require("node:events");
const stream = require("node:stream");
const { pipeline } = require("node:stream/promises");

async function streams({ family }, check) {
  await check(family, async () => {
    const source = stream.Readable.from([Buffer.from("ab"), Buffer.from("c"), Buffer.from("de")]);
    const upper = new stream.Transform({
      transform(b, enc, cb) {
        setImmediate(() => cb(null, b.toString().toUpperCase()));
      },
    });
    let out = "";
    const sink = new stream.Writable({
      highWaterMark: 1,
      write(b, enc, done) {
        out += b;
        setImmediate(done);
      },
    });
    switch (family) {
      case "transform":
        await pipeline(source, upper, sink);
        break;
      case "passthrough":
        await pipeline(source, new stream.PassThrough(), sink);
        break;
      case "pipeline":
        await pipeline(source, sink);
        break;
      case "web":
        await pipeline(stream.Readable.fromWeb(stream.Readable.toWeb(source)), sink);
        break;
      case "abort": {
        const c = new AbortController();
        c.abort();
        try {
          await pipeline(source, sink, { signal: c.signal });
        } catch (e) {
          return [e.code, out, source.destroyed, sink.destroyed];
        }
        break;
      }
      case "compose":
        await pipeline(source, stream.compose(upper, new stream.PassThrough()), sink);
        break;
    }
    return { out, ended: source.readableEnded, finished: sink.writableFinished };
  });
}

async function worker({ mode }, check) {
  const w = require("node:worker_threads");
  const source = {
    terminate: "require('node:worker_threads').parentPort.postMessage('ready');setInterval(()=>{},1000)",
    exit: "process.exitCode=7",
    failure: "throw Error('worker failure')",
    message:
      "const {parentPort}=require('node:worker_threads');for(let i=0;i<3;i++)parentPort.postMessage(i)",
    transfer:
      "const {parentPort,workerData}=require('node:worker_threads');parentPort.postMessage(new Uint8Array(workerData)[0]);",
    nested:
      "const {Worker,parentPort}=require('node:worker_threads');const w=new Worker(\"require('node:worker_threads').parentPort.postMessage('ready')\",{eval:true});w.on('message',m=>parentPort.postMessage(m));w.on('exit',code=>parentPort.postMessage(code))",
  }[mode];
  await check(mode, async () => {
    const buf = new Uint8Array([123]);
    const opts = { eval: true };
    if (mode === "transfer") Object.assign(opts, { workerData: buf.buffer, transferList: [buf.buffer] });
    const t = new w.Worker(source, opts);
    const msgs = [];
    let termination;
    const exit = await new Promise((resolve) => {
      t.on("message", (m) => {
        msgs.push(m);
        if (mode === "terminate") termination = t.terminate();
      });
      t.on("error", (e) => msgs.push(e.message));
      t.once("exit", resolve);
    });
    return [msgs, exit, t.threadId, await termination, buf.byteLength, w.isMainThread];
  });
}

async function child({ mode }, check) {
  const cp = require("node:child_process");
  await check(mode, async () => {
    if (mode === "fork") {
      const file = process.cwd() + "/child.cjs";
      require("node:fs").writeFileSync(file, "process.send('message');process.disconnect()");
      const f = cp.fork(file, [], { silent: true });
      const messages = [];
      f.on("message", (msg) => messages.push(msg));
      const [rc] = await once(f, "close");
      return [rc, messages];
    }
    if (mode === "timeout") {
      const r = cp.spawnSync(process.execPath, ["-e", "setInterval(()=>{},500)"], {
        timeout: 200,
        killSignal: "SIGKILL",
      });
      return [r.error?.code, r.status, r.signal];
    }
    if (mode === "missing") {
      const missing = cp.spawn(process.cwd() + "/no-such-program", []);
      const seen = [];
      missing.on("error", (e) => seen.push(e.code));
      await new Promise((r) => missing.on("close", r));
      return seen;
    }
    const pipe = mode !== "ok";
    const child = cp.spawn(process.execPath, [
      "-e",
      pipe
        ? "let n=0;process.stdin.on('data',b=>n+=b.length);process.stdin.on('end',()=>console.log(n))"
        : "console.log('out'); console.error('err');process.exitCode=3",
    ]);
    let stdout = "",
      stderr = "",
      saturated = false;
    child.stdout.on("data", (d) => (stdout += d));
    child.stderr.on("data", (d) => (stderr += d));
    const closed = once(child, "close");
    if (mode === "pipe") child.stdin.write("x".repeat(32768));
    const flow = {};
    if (mode === "backpressure") {
      // Keep a hard cap, including the writes submitted after the first false.
      Object.assign(flow, { callbacks: 0, drains: 0, finishes: 0 });
      child.stdin.on("finish", () => flow.finishes++);
      child.stdin.on("drain", () => flow.drains++);
      const buf = Buffer.alloc(256 * 1024, 46);
      for (let i = 0; i < 8; i++) {
        if (!child.stdin.write(buf, () => flow.callbacks++)) saturated = true;
      }
      flow.pending =
        child.stdin.writableNeedDrain && child.stdin.writableLength >= child.stdin.writableHighWaterMark;
      if (saturated) await once(child.stdin, "drain");
      flow.empty = !child.stdin.writableNeedDrain && child.stdin.writableLength === 0;
    }
    child.stdin.end();
    const [rc, sig] = await closed;
    return { rc, sig, saturated, stdout: stdout.trim(), stderr: stderr.trim(), ...flow };
  });
}
module.exports = (opts, check) => ({ streams, worker, child })[opts.group](opts, check);
