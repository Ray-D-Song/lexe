"use strict";
const fs = require("node:fs");
const { once } = require("node:events");
const util = require("node:util");
const vm = require("node:vm");
const type = (v) => typeof v;
const code = (e) => e.code ?? e.name;
const api = {
  async "http-close"(check) {
    await check(
      "getConnections.close",
      () =>
        new Promise((resolve, reject) => {
          const server = require("node:http").createServer();
          server.on("error", reject);
          server.listen(0, "127.0.0.1", () => {
            let sync = true;
            server.getConnections((err, n) => {
              if (err) reject(err);
              const inside = sync;
              server.close(() => resolve([n, inside]));
            });
            sync = false;
          });
        })
    );
  },
  async "exit-timer"(check) {
    await check("timer", () => {
      const cp = require("node:child_process");
      const code =
        "process.on('exit',()=>{setTimeout(()=>console.log('unexpected'),0);const start=Date.now();while(Date.now()-start<10){}})";
      const r = cp.spawnSync(process.execPath, ["-e", code], { timeout: 2500, encoding: "utf8" });
      return [r.status, r.stdout, r.signal];
    });
  },
  async "brotli-flow"(check) {
    const z = require("node:zlib");
    await check("paused", async () => {
      const source = Buffer.alloc(1024 * 1024, 97);
      const s = z.createBrotliDecompress({ readableHighWaterMark: 16384 });
      const ready = once(s, "readable");
      s.end(z.brotliCompressSync(source));
      await ready;
      await new Promise((r) => setTimeout(r, 40));
      const queued = s.readableLength;
      let bytes = 0;
      for await (const chunk of s) bytes += chunk.length;
      return { bounded: queued <= 32768, bytes };
    });
  },
  async dns(check) {
    const dns = require("node:dns");
    await check("identity", () => dns.promises === require("node:dns/promises"));
    for (const [mode, m] of [
      ["cb", dns],
      ["promise", dns.promises],
    ]) {
      for (const args of [
        ["127.0.0.1"],
        ["::1"],
        ["127.0.0.1", "::1"],
        ["::1", "127.0.0.1"],
        ["::1", "::2"],
        ["127.0.0.1", "127.0.0.2"],
        ["bad-ip"],
        [123],
      ]) {
        await check(mode + ".local." + args.join(","), () => new m.Resolver().setLocalAddress(...args));
      }
      for (const s of ["::1", "127.0.0.1", "[::1]:5353", "bad-ip"]) {
        await check(mode + ".server." + s, () => {
          const r = new m.Resolver();
          r.setServers([s]);
          return r.getServers();
        });
      }
    }
  },
  async net(check) {
    const { SocketAddress, BlockList, Socket } = require("node:net");
    await check("SocketAddress.isSocketAddress", () =>
      [new SocketAddress(), {}, null].map((v) => SocketAddress.isSocketAddress(v))
    );
    await check("BlockList.isBlockList", () =>
      [new BlockList(), {}, null].map((v) => BlockList.isBlockList(v))
    );
    for (const s of ["127.0.0.1:0", "[::1]:443", "localhost:aa", "127.0.0.1:70000"]) {
      await check("SocketAddress.parse." + s, () => {
        const a = SocketAddress.parse(s);
        return a && [a.address, a.port, a.family];
      });
    }
    await check("socket", () => {
      const socket = new Socket();
      try {
        return [
          socket.pending,
          socket.bytesRead,
          socket.bytesWritten,
          typeof socket.pause,
          typeof socket.end,
        ];
      } finally {
        socket.destroy();
      }
    });
    await check("mapped", () => {
      const b = new BlockList();
      b.addSubnet("10.0.0.0", 8);
      return [b.check("10.1.1.1"), b.check("::ffff:10.1.1.1", "ipv6"), b.check("192.168.1.1")];
    });
  },
  async vm(check) {
    for (const [label, opts] of [
      ["filename", "filename.js"],
      ["options", { filename: "filename.js" }],
    ]) {
      await check(label + ".this", () => vm.runInThisContext("21*2", opts));
      await check(label + ".new", () => vm.runInNewContext("x*2", { x: 21 }, opts));
      await check(label + ".context", () => vm.runInContext("x*2", vm.createContext({ x: 21 }), opts));
      await check(label + ".Script", () => new vm.Script("21*2", opts).runInNewContext());
    }
    await check("brand", () => vm.runInNewContext("Object.prototype.toString.call(this)"));
    await check("getter", () => {
      let n = 0;
      return vm.runInNewContext("[x,x]", {
        get x() {
          return ++n;
        },
      });
    });
    await check("strings-disabled", () =>
      vm.runInNewContext("eval('42')", {}, { contextCodeGeneration: { strings: false } })
    );
    await check("global", () => {
      const c = vm.createContext({ x: 3 });
      vm.runInContext("x++;var y=x*2", c);
      return [c.x, c.y, vm.isContext(c)];
    });
  },
  async url(check) {
    const u = require("node:url");
    for (const s of [
      "https://münchen.example/a b?x=🌍#fr",
      "file:///tmp/a%20b",
      "http://[::1]/",
      "data:text/plain,ok",
      "not a url",
    ]) {
      await check(s, () => {
        const v = new URL(s);
        return [v.href, v.hostname, v.origin, v.pathname, v.search];
      });
      await check("canParse." + s, () => URL.canParse(s));
    }
    await check("fileURLToPath", () => u.fileURLToPath("file:///tmp/%23%20"));
    await check("params", () => {
      const p = new URLSearchParams("q=2&q=a+1&d=3");
      p.sort();
      p.delete("q", "2");
      return [String(p), p.size, p.getAll("q")];
    });
    await check("idna", () => u.domainToASCII("münchen.example"));
  },
  async mime(check) {
    const t = new util.MIMEType("text/plain;charset=utf-8");
    await check("toJSON", () => t.params.toJSON());
    await check("json", () => JSON.stringify(t.params));
    await check("mutation", () => {
      t.params.set("k", "a b");
      return [t.toString(), t.params.get("k"), [...t.params]];
    });
  },
  async encoding(check) {
    for (const label of ["utf-8", "utf-16le", "latin1", "windows-1252", "bad"]) {
      await check(label, () => {
        const d = new TextDecoder(label);
        return [d.encoding, d.decode(new Uint8Array([0x80, 0x41]))];
      });
    }
    await check("stream", () => {
      const d = new TextDecoder();
      return [d.decode(new Uint8Array([226, 130]), { stream: true }), d.decode(new Uint8Array([172]))];
    });
    await check("fatal", () => new TextDecoder("utf-8", { fatal: true }).decode(new Uint8Array([255])));
    await check("bom", () =>
      [true, false].map((ignoreBOM) =>
        new TextDecoder("utf-8", { ignoreBOM }).decode(new Uint8Array([239, 187, 191, 48]))
      )
    );
  },
  async sqlite(check) {
    const db = new (require("node:sqlite").DatabaseSync)(":memory:");
    try {
      db.exec("CREATE TABLE t(id INTEGER PRIMARY KEY, value)");
      for (const s of [
        "0",
        "9007199254740991",
        "9007199254740992",
        "9007199254740993",
        "-9223372036854775808",
        "9223372036854775807",
      ]) {
        const id = BigInt(s);
        await check("put." + s, () => {
          const st = db.prepare("INSERT INTO t VALUES(?,?)");
          st.setReadBigInts(true);
          return st.run(id, s);
        });
        await check("read." + s, () => {
          const st = db.prepare("SELECT id,value FROM t WHERE id=?");
          st.setReadBigInts(true);
          return st.get(id);
        });
        await check("default." + s, () => db.prepare("SELECT id FROM t WHERE id=?").get(id));
      }
      await check("blob", () => db.prepare("SELECT ? AS b").get(new Uint8Array([1, 0, 2])));
      await check("udf", () => {
        db.function("value_id", { useBigIntArguments: true }, (v) => v);
        const st = db.prepare("SELECT value_id(?) AS a");
        st.setReadBigInts(true);
        return st.get(9007199254740993n);
      });
      await check("constraint", () => db.prepare("INSERT INTO t VALUES(0,null)").run());
      await check("retained", () => db.prepare("SELECT value FROM t ORDER BY id").all());
    } finally {
      db.close();
    }
  },
  async json(check) {
    await check("reviver", () =>
      JSON.parse('{"a":2,"b":[3]}', (k, v) => (typeof v === "number" ? v * 2 : v))
    );
    await check("replacer", () => JSON.stringify({ a: 1, b: 2, c: "x" }, ["c", "b", "b"], "🌍".repeat(8)));
    await check("numbers", () => [
      JSON.parse("-0"),
      JSON.parse("1e400"),
      JSON.stringify([NaN, Infinity, 1e-7, 5e-324]),
    ]);
    await check("surrogate", () => JSON.stringify(JSON.parse('"\\uD800"')));
    await check("proto", () => {
      const v = JSON.parse('{"__proto__":{"a":1}}');
      return [Object.keys(v), Object.hasOwn(v, "__proto__"), v.a];
    });
    await check("bigint", () => JSON.stringify({ x: 1n }));
    await check("cycle", () => {
      const o = {};
      o.self = o;
      return JSON.stringify(o);
    });
    await check("large", () => {
      const s = "x".repeat(8 * 1024 * 1024);
      const o = JSON.parse('{"n":-0,"s":"' + s + '","a":[2,1]}');
      return [o.n, o.s.length, o.a];
    });
  },
  async buffer(check) {
    for (const enc of ["base64", "base64url", "utf8", "utf16le", "hex", "ascii", "latin1"]) {
      await check(enc, () => {
        const b = Buffer.from("abc123ff", enc);
        return [b, b.toString(enc), Buffer.byteLength("a🌍", enc)];
      });
    }
    await check("json", () => Buffer.from(Buffer.from([0, 255, 2]).toJSON()));
    await check("share", () => {
      const b = Buffer.from([1, 2, 3]);
      const c = b.subarray(1);
      c[0] = 6;
      return [b, c];
    });
    await check("bigint", () => {
      const b = Buffer.alloc(8);
      b.writeBigInt64BE(-9223372036854775808n);
      return b.readBigInt64BE();
    });
    await check("bounds", () => Buffer.alloc(2).writeUInt32LE(2));
  },
  async structuredClone(check) {
    await check("cycle", () => {
      const x = {};
      x.self = x;
      const m = new Map([[x, new Set([x])]]);
      const [y, z] = structuredClone([x, m]);
      return [y === y.self, z.get(y).has(y)];
    });
    await check("view", () => {
      const a = new ArrayBuffer(6);
      const b = new Uint8Array(a, 2, 2);
      b[0] = 9;
      const [x, y] = structuredClone([a, b], { transfer: [a] });
      return [a.byteLength, x === y.buffer, y.byteOffset, [...y]];
    });
    await check("duplicate-transfer", () => {
      const a = new ArrayBuffer(1);
      structuredClone(a, { transfer: [a, a] });
    });
    await check("function", () => structuredClone(() => 1));
    await check("error", () => {
      const e = structuredClone(new Error("x", { cause: "y" }));
      return [e.name, e.message, e.cause];
    });
  },
  async web(check) {
    await check("headers", () => {
      const h = new Headers([
        ["a", "1"],
        ["a", "2"],
        ["set-cookie", "a"],
        ["set-cookie", "b"],
      ]);
      return [h.get("a"), h.getSetCookie()];
    });
    await check("bodyUsed", async () => {
      const r = new Response("a");
      await r.text();
      try {
        await r.text();
      } catch (e) {
        return [r.bodyUsed, code(e)];
      }
    });
    await check("empty", async () => {
      const r = new Response();
      return [r.body === null, await r.text(), r.bodyUsed];
    });
    await check("request", () => {
      const r = new Request("https://example.test/a", { redirect: "manual" }).clone();
      return [r.redirect, r.credentials, r.referrer, r.referrerPolicy, r.destination];
    });
    await check("WebSocket", () =>
      ["bufferedAmount", "extensions", "protocol", "readyState"].map((k) => k in WebSocket.prototype)
    );
    await check("File", async () => {
      const f = new File(["x", "y"], "file", { lastModified: 10 });
      return [f.name, f.lastModified, await f.text()];
    });
    await check("blob-type", () => new Blob(["x"], { type: "TEXT/PLAIN" }).type);
    await check("DOMException", () => {
      const d = new DOMException("x", "AbortError");
      return [d.name, d.code, d instanceof Error, Object.hasOwn(d, "stack")];
    });
  },
  async events(check) {
    const { EventEmitter, once } = require("node:events");
    await check("abort", () => {
      const c = new AbortController(),
        t = new EventTarget();
      let n = 0;
      t.addEventListener("x", () => n++, { signal: c.signal });
      c.abort();
      t.dispatchEvent(new Event("x"));
      return n;
    });
    await check("once", async () => {
      const e = new EventEmitter();
      const p = once(e, "ok");
      e.emit("ok", 1);
      return [await p, e.listenerCount("error")];
    });
    await check("capture", async () => {
      const e = new EventEmitter({ captureRejections: true });
      const p = once(e, "error");
      e.on("start", async () => {
        throw Error("x");
      });
      e.emit("start");
      return (await p)[0].message;
    });
  },
  async timers(check) {
    await check("clear", async () => {
      const calls = [];
      const a = setTimeout(() => calls.push("a"), 2);
      clearTimeout(+a);
      await new Promise((r) => setTimeout(r, 12));
      return calls;
    });
    await check("refresh", () => {
      const a = setTimeout(() => {}, 10);
      a.unref();
      const v = [a.hasRef(), a.refresh() === a];
      clearTimeout(a);
      return v;
    });
    await check("promises", () => require("node:timers/promises").setTimeout(1, "ok"));
    await check("abort", () =>
      require("node:timers/promises").setTimeout(20, null, { signal: AbortSignal.abort() })
    );
  },
  async async_hooks(check) {
    const { AsyncLocalStorage, AsyncResource } = require("node:async_hooks");
    const storage = new AsyncLocalStorage();
    await check("isolation", () =>
      Promise.all(
        ["a", "b"].map((v) =>
          storage.run(v, async () => {
            await Promise.resolve();
            await new Promise((r) => setImmediate(r));
            return storage.getStore();
          })
        )
      )
    );
    await check("resource", () => {
      const r = storage.run("a", () => new AsyncResource("test"));
      return storage.run("b", () => r.runInAsyncScope(() => storage.getStore()));
    });
    await check("snapshot", () => {
      const run = storage.run("a", () => AsyncLocalStorage.snapshot());
      return storage.run("b", () => run(() => storage.getStore()));
    });
  },
  async process(check) {
    await check("order", async () => {
      const arr = [];
      await new Promise((done) =>
        setImmediate(() => {
          setImmediate(done);
          queueMicrotask(() => arr.push("microtask"));
          process.nextTick(() => arr.push("tick"));
          Promise.resolve().then(() => arr.push("promise"));
        })
      );
      return arr;
    });
    await check("memory", () => [process.memoryUsage().rss > 0, typeof process.memoryUsage.rss]);
    await check("getBuiltin", () => process.getBuiltinModule("fs") === fs);
  },
  async module(check) {
    const m = require("node:module");
    await check("alias", () => require("fs") === require("node:fs"));
    await check("prefix", () =>
      ["test", "node:test", "node:test/reporters", "node:sqlite", "sqlite"].map((n) => m.isBuiltin(n))
    );
    await check("pkg", async () => {
      fs.mkdirSync("node_modules/p", { recursive: true });
      fs.writeFileSync(
        "node_modules/p/package.json",
        JSON.stringify({ exports: { ".": { import: "./a.mjs", require: "./b.cjs" } } })
      );
      fs.writeFileSync("node_modules/p/a.mjs", "export default 'esm'");
      fs.writeFileSync("node_modules/p/b.cjs", "module.exports='cjs'");
      fs.writeFileSync("load.mjs", "import p from 'p';export default p");
      const req = m.createRequire(process.cwd() + "/entry.cjs");
      return [
        req("p"),
        (await import(require("node:url").pathToFileURL(process.cwd() + "/load.mjs").href)).default,
      ];
    });
  },
  async test(check) {
    await check("api", () =>
      ["mock", "snapshot", "run", "test", "skip", "only", "assert"].map((k) => typeof require("node:test")[k])
    );
    await check("reporters", () => Object.keys(require("node:test/reporters")).sort());
    await check("files", async () => {
      fs.writeFileSync("fail.cjs", "require('node:test')('fails',()=>{throw Error('marker')})");
      const events = require("node:test").run({ files: [process.cwd() + "/fail.cjs"] });
      let fails = 0,
        passes = 0;
      for await (const e of events) {
        if (e.type === "test:fail") fails++;
        if (e.type === "test:pass") passes++;
      }
      return [fails, passes];
    });
  },
  async zlib(check) {
    const z = require("node:zlib");
    const b = Buffer.from("abcdef".repeat(512));
    for (const [encode, decode] of [
      ["deflateSync", "inflateSync"],
      ["gzipSync", "gunzipSync"],
      ["brotliCompressSync", "brotliDecompressSync"],
      ["deflateRawSync", "inflateRawSync"],
    ]) {
      await check(encode, () => z[decode](z[encode](b)).equals(b));
      await check(decode + ".limit", () => z[decode](z[encode](b), { maxOutputLength: 8 }).length);
    }
  },
  async "fs-stream"(check) {
    fs.writeFileSync("test.txt", "abc");
    await check("read", async () => {
      const s = fs.createReadStream("test.txt");
      const result = [s.pending, s.autoClose, type(s.open), type(s.close)];
      const end = once(s, "close");
      s.resume();
      await end;
      return [...result, s.closed, s.pending];
    });
    await check("write", async () => {
      const s = fs.createWriteStream("out.txt");
      const result = [s.pending, s.autoClose, type(s.open), type(s.close)];
      const end = once(s, "close");
      s.end("ok");
      await end;
      return [...result, s.closed, s.pending];
    });
    await check("Dirent", () => {
      const d = fs.readdirSync(pathForCwd(), { withFileTypes: true }).find((d) => d.name === "test.txt");
      return [d instanceof fs.Dirent, d.isFile(), d.isDirectory(), d.isSymbolicLink()];
    });
    function pathForCwd() {
      return process.cwd();
    }
  },
  async util(check) {
    await check("format", () => util.format("%s %d %j", "x", 4, { a: true }));
    await check("inspect", () => util.inspect({ a: [1, 2] }));
    await check("parseArgs", () =>
      util.parseArgs({
        args: ["--foo", "hi", "bar"],
        options: { foo: { type: "string" } },
        allowPositionals: true,
      })
    );
    await check("USV", () => util.toUSVString("a\ud800"));
  },
  async "crypto-randomfill"(check) {
    // Byte-view interoperability only. No analysis of the random output.
    await check("view", () => {
      const backing = new ArrayBuffer(24),
        v = Buffer.from(backing, 8, 12);
      const ret = require("node:crypto").randomFillSync(v);
      return [
        ret === v,
        v.length,
        new Uint8Array(backing, 0, 8).every((b) => !b),
        new Uint8Array(backing, 20, 4).every((b) => !b),
      ];
    });
  },
};
module.exports = (name, check) => api[name](check);
