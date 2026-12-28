import { spawnSync } from "node:child_process";
import { once } from "node:events";
import fs from "node:fs";
import fsp from "node:fs/promises";
import os from "node:os";
import path from "node:path";

// Covers the `fs` surface the compat backlog listed as missing: the stream and
// directory classes on the namespace, and the `fs/promises` entries that had no
// implementation at all.

let dir = "";

const makeDir = () => fs.mkdtempSync(path.join(os.tmpdir(), "lexe-fs-streams-"));

beforeAll(() => {
  dir = makeDir();
});

afterAll(() => {
  fs.rmSync(dir, { recursive: true, force: true });
});

it("continues a growing file at the bytes actually read after a short read", async () => {
  const file = path.join(dir, "growing");
  fs.writeFileSync(file, "xxabc");
  const reader = fs.createReadStream(file, { start: 2, highWaterMark: 8 });
  const chunks: string[] = [];
  reader.on("data", chunk => {
    chunks.push(chunk.toString());
    if (chunks.length === 1) fs.appendFileSync(file, "defg");
  });
  await once(reader, "close");
  expect(chunks).toEqual(["abc", "defg"]);
  expect(reader.bytesRead).toBe(7);
});

it("exports ReadStream, WriteStream and Dir", () => {
  expect(typeof fs.ReadStream).toBe("function");
  expect(typeof fs.WriteStream).toBe("function");
  expect(typeof fs.Dir).toBe("function");
});

it("uses patched stream constructors and keeps the legacy aliases independent", () => {
  const mod = require("node:fs");
  for (const kind of ["ReadStream", "WriteStream"]) {
    const saved = mod[kind];
    const legacy = "File" + kind;
    const create = mod["create" + kind];
    try {
      mod[kind] = class Replacement {
        constructor(public path: string) {}
      };
      expect(create("virtual").path).toBe("virtual");
      expect(mod[legacy]).toBe(saved);
      mod[legacy] = null;
      expect(create("other")).toBeInstanceOf(mod[kind]);
    } finally {
      mod[kind] = mod[legacy] = saved;
    }
  }
});

it("createReadStream produces a ReadStream", () => {
  const file = path.join(dir, "read.txt");
  fs.writeFileSync(file, "content");
  const stream = fs.createReadStream(file);
  expect(stream instanceof fs.ReadStream).toBe(true);
  expect(stream instanceof require("node:stream").Readable).toBe(true);
  stream.destroy();
});

it("createWriteStream produces a WriteStream", () => {
  const file = path.join(dir, "write.txt");
  const stream = fs.createWriteStream(file);
  expect(stream instanceof fs.WriteStream).toBe(true);
  expect(stream instanceof require("node:stream").Writable).toBe(true);
  stream.destroy();
});

it("drains all streams sharing a FileHandle before resolving concurrent closes", async () => {
  const file = path.join(dir, "owned-streams");
  const handle = await fsp.open(file, "w+");
  const first = handle.createWriteStream({ start: 0 });
  const second = handle.createWriteStream({ start: 3, autoClose: false });
  let closes = 0;
  handle.on("close", () => closes++);
  const done = [once(first, "close"), once(second, "close")];
  first.cork();
  first.write("a");
  second.write("def");
  first.write("bc");
  await Promise.all([...done, handle.close(), handle.close()]);
  expect(closes).toBe(1);
  expect(handle.fd).toBe(-1);
  expect([first.bytesWritten, second.bytesWritten]).toEqual([3, 3]);
  expect(fs.readFileSync(file, "utf8")).toBe("abcdef");
});

it("flushes a write stream before close, also closing on fsync errors", async () => {
  for (const fail of [false, true]) {
    const calls: string[] = [];
    await new Promise<void>((resolve, reject) => {
      const stream = fs.createWriteStream(path.join(dir, "flush"), {
        flush: true,
        fs: {
          open: fs.open, write: fs.write, writev: fs.writev,
          fsync(fd, done) {
            calls.push("fsync");
            if (fail) done(new Error("flush failed"));
            else fs.fsync(fd, done);
          },
          close(fd, done) {
            calls.push("close");
            fs.close(fd, done);
          },
        },
      } as any);
      stream.on("error", (err) => fail ? calls.push(err.message) : reject(err));
      stream.on("close", resolve);
      stream.end("saved");
    });
    expect(calls).toEqual(fail ? ["fsync", "close", "flush failed"] : ["fsync", "close"]);
  }
});

it("opendir yields entries and is a Dir", async () => {
  const target = makeDir();
  fs.writeFileSync(path.join(target, "one.txt"), "1");
  fs.writeFileSync(path.join(target, "two.txt"), "2");

  const dirHandle = await fsp.opendir(target);
  expect(dirHandle instanceof fs.Dir).toBe(true);
  expect(dirHandle.entries).toBe(dirHandle[Symbol.asyncIterator]);
  expect(dirHandle.path).toBe(target);
  expect(Reflect.set(dirHandle, "path", "different")).toBe(false);
  const partial = fs.opendirSync(target);
  for await (const entry of partial.entries()) {
    expect(entry).toBeInstanceOf(fs.Dirent);
    break;
  }
  expect(() => partial.readSync()).toThrow(expect.objectContaining({ code: "ERR_DIR_CLOSED" }));

  const names: string[] = [];
  for await (const entry of dirHandle) names.push(entry.name);
  expect(names.sort()).toEqual(["one.txt", "two.txt"]);

  await expect(dirHandle.close()).rejects.toMatchObject({ code: "ERR_DIR_CLOSED" });
  fs.rmSync(target, { recursive: true, force: true });
});

it("allows repeated directory disposal while keeping explicit close strict", async () => {
  const handle = await fsp.opendir(dir);
  await Promise.all([handle[Symbol.asyncDispose](), handle[Symbol.asyncDispose]()]);
  await handle[Symbol.asyncDispose]();
  await expect(handle.read()).rejects.toMatchObject({ code: "ERR_DIR_CLOSED" });
  const sync = fs.opendirSync(dir);
  sync[Symbol.dispose]();
  sync[Symbol.dispose]();
  expect(() => sync.closeSync()).toThrow(expect.objectContaining({ code: "ERR_DIR_CLOSED" }));
});

it("cp copies a file and a directory tree", async () => {
  const src = path.join(dir, "cp-src");
  fs.mkdirSync(src, { recursive: true });
  fs.writeFileSync(path.join(src, "a.txt"), "alpha");

  const fileCopy = path.join(dir, "cp-file.txt");
  await fsp.cp(path.join(src, "a.txt"), fileCopy);
  expect(fs.readFileSync(fileCopy, "utf8")).toBe("alpha");

  const dirCopy = path.join(dir, "cp-dir");
  await fsp.cp(src, dirCopy, { recursive: true });
  expect(fs.readFileSync(path.join(dirCopy, "a.txt"), "utf8")).toBe("alpha");
});

it("link and readlink", async () => {
  const file = path.join(dir, "link-source.txt");
  fs.writeFileSync(file, "linked");

  const hard = path.join(dir, "link-hard.txt");
  await fsp.link(file, hard);
  expect(fs.readFileSync(hard, "utf8")).toBe("linked");

  const sym = path.join(dir, "link-sym.txt");
  await fsp.symlink(file, sym);
  expect(await fsp.readlink(sym)).toBe(file);
  expect(Buffer.isBuffer(await fsp.readlink(sym, { encoding: "buffer" }))).toBe(true);
});

it("truncate", async () => {
  const file = path.join(dir, "truncate.txt");
  fs.writeFileSync(file, "0123456789");
  await fsp.truncate(file, 4);
  expect(fs.readFileSync(file, "utf8")).toBe("0123");
});

it("chown and lchown accept the caller's own uid/gid", async () => {
  const file = path.join(dir, "chown.txt");
  fs.writeFileSync(file, "x");
  const uid = process.getuid();
  const gid = process.getgid();
  await expect(fsp.chown(file, uid, gid)).resolves.toBeUndefined();
  await expect(fsp.lchown(file, uid, gid)).resolves.toBeUndefined();
  expect(() => fs.chownSync(file, uid + 0.5, gid)).toThrow();
  expect(() => fs.lchown(file, uid, -2, () => {})).toThrow();
  await expect(fsp.chown(file, 2 ** 32, gid)).rejects.toMatchObject({ code: "ERR_OUT_OF_RANGE" });
  const handle = await fsp.open(file, "r+");
  try {
    expect(() => fs.fchownSync(handle.fd, uid, NaN)).toThrow();
    await expect(handle.chown(uid, "1" as any)).rejects.toMatchObject({ code: "ERR_INVALID_ARG_TYPE" });
  } finally {
    await handle.close();
  }
});

it("utimes and lutimes", async () => {
  const file = path.join(dir, "utimes.txt");
  fs.writeFileSync(file, "x");
  const seconds = Math.floor(Date.now() / 1000) - 60;
  await expect(fsp.utimes(file, seconds, seconds)).resolves.toBeUndefined();
  await expect(fsp.lutimes(file, seconds, seconds)).resolves.toBeUndefined();
});

it("validates both timestamps before changing an open file", async () => {
  const file = path.join(dir, "timestamps");
  fs.writeFileSync(file, "data");
  const handle = await fsp.open(file, "r+");
  try {
    await handle.utimes(120, 240);
    const original = fs.statSync(file);
    const fake = { getTime: () => 500 } as any;
    expect(() => fs.futimes(handle.fd, 5, fake, () => {})).toThrow();
    expect(() => fs.futimesSync(handle.fd, 5, Infinity)).toThrow();
    await expect(handle.utimes(5, "2000-01-01")).rejects.toMatchObject({ code: "ERR_INVALID_ARG_TYPE" });
    await expect(handle.utimes(NaN, 5)).rejects.toMatchObject({ code: "ERR_INVALID_ARG_TYPE" });
    const after = fs.statSync(file);
    expect([after.atimeMs, after.mtimeMs]).toEqual([original.atimeMs, original.mtimeMs]);
    fs.futimesSync(handle.fd, "1.5", new Date(3456));
    expect(Math.round(fs.statSync(file).mtimeMs)).toBe(3456);
    const before = Date.now();
    await handle.utimes(0, -1);
    expect(fs.statSync(file).mtimeMs).toBeGreaterThanOrEqual(before - 1);
  } finally {
    await handle.close();
  }
});

it("statfs reports block sizes", async () => {
  const stats = await fsp.statfs(dir);
  expect(typeof stats.bsize).toBe("number");
  expect(stats.bsize).toBeGreaterThan(0);
  expect(typeof stats.blocks).toBe("number");
});

it("glob yields matching paths relative to cwd", async () => {
  const target = makeDir();
  fs.mkdirSync(path.join(target, "nested"), { recursive: true });
  fs.writeFileSync(path.join(target, "top.txt"), "1");
  fs.writeFileSync(path.join(target, "nested", "deep.txt"), "2");
  fs.writeFileSync(path.join(target, "nested", "skip.js"), "3");

  const found: string[] = [];
  for await (const match of fsp.glob("**/*.txt", { cwd: target })) {
    found.push(match as string);
  }
  expect(found.sort()).toEqual(["nested/deep.txt", "top.txt"]);

  fs.rmSync(target, { recursive: true, force: true });
});

it("resumes positional writev at the actual offset after EAGAIN and short writes", async () => {
  const file = path.join(dir, "positioned");
  const positions: number[] = [];
  await new Promise<void>((resolve, reject) => {
    const stream = fs.createWriteStream(file, {
      start: 1,
      fs: {
        open: fs.open,
        close: fs.close,
        writev(fd, buffers, position, cb) {
          positions.push(position);
          if (positions.length === 1) {
            return cb(Object.assign(new Error("retry"), { code: "EAGAIN" }), 0, buffers);
          }
          const data = Buffer.concat(buffers);
          fs.write(fd, data, 0, Math.min(2, data.length), position, (err, count) => cb(err, count, buffers));
        },
      },
    } as any);
    stream.on("error", reject);
    stream.on("close", () => {
      expect(stream.bytesWritten).toBe(6);
      resolve();
    });
    stream.cork();
    stream.write("abc");
    stream.write("def");
    stream.uncork();
    stream.end();
  });
  expect(positions).toEqual([1, 1, 3, 5]);
  expect(fs.readFileSync(file, "hex")).toBe("00616263646566");
});

it("keeps timers and writers running while a FIFO read is pending", () => {
  if (process.platform === "win32") return;
  const fifo = path.join(dir, "async-read");
  expect(spawnSync("mkfifo", [fifo]).status).toBe(0);
  // A synchronous read on the JS thread would also block the test timeout.
  const child = spawnSync(process.execPath, ["-e", `
    const fs = require("node:fs");
    const fd = fs.openSync(${JSON.stringify(fifo)}, "r+");
    const buf = Buffer.alloc(4, 46);
    const more = Buffer.alloc(1, 46);
    fs.read(fd, buf, 1, 1, null, (err, n) => {
      if (err || n !== 1) throw err || Error("short read");
      fs.readv(fd, [buf.subarray(2, 3), more], (err, n) => {
        if (err || n !== 1) throw err || Error("readv expected a partial result");
        fs.closeSync(fd);
        console.log(buf.toString() + more.toString());
      });
      setTimeout(() => fs.writeSync(fd, "b"), 10);
    });
    setTimeout(() => fs.writeSync(fd, "a"), 10);
  `], { encoding: "utf8", timeout: 3000 });
  expect(child.status).toBe(0);
  expect(child.stdout.trim()).toBe(".ab..");
});

it("reads FileHandle web streams once, handles BYOB EOF, and honors autoClose", async () => {
  const file = path.join(dir, "web-bytes");
  fs.writeFileSync(file, "abc");
  const handle = await fsp.open(file);
  const stream = handle.readableWebStream({ autoClose: true });
  const reader = stream.getReader({ mode: "byob" });
  expect(() => handle.readableWebStream()).toThrow();
  const chunk = await reader.read(new Uint8Array(9));
  expect(Array.from(chunk.value!)).toEqual([97, 98, 99]);
  expect((await reader.read(new Uint8Array(1))).done).toBe(true);
  await expect(handle.stat()).rejects.toMatchObject({ code: "EBADF", syscall: "fstat" });

  const other = await fsp.open(file);
  const second = other.readableWebStream().getReader();
  await other.close();
  await second.closed;
  expect((await second.read()).done).toBe(true);
});

it("preserves empty lines in the FileHandle line iterator", async () => {
  const file = path.join(dir, "lines");
  fs.writeFileSync(file, "hello\r\n\r\nworld\n");
  const handle = await fsp.open(file);
  try {
    const lines = [];
    for await (const line of handle.readLines()) lines.push(line);
    expect(lines).toEqual(["hello", "", "world"]);
  } finally {
    await handle.close();
  }
});

it("keeps paused streams paused when a once data listener is attached", async () => {
  const file = path.join(dir, "paused");
  fs.writeFileSync(file, "");
  const stream = fs.createReadStream(file).pause();
  stream.once("data", () => { throw Error("empty file produced data"); });
  await once(stream, "open");
  expect(stream.isPaused()).toBe(true);
  const done = once(stream, "close");
  stream.resume();
  await done;
});

it("lets legacy stream constructors supply their own open method", async () => {
  const file = path.join(dir, "legacy");
  fs.writeFileSync(file, "keep");
  function Legacy(this: any) {
    (fs.WriteStream as any).call(this, file);
  }
  Object.setPrototypeOf(Legacy.prototype, fs.WriteStream.prototype);
  Legacy.prototype.open = function () {
    this.fd = fs.openSync(file, "a");
    this.emit("open", this.fd);
  };
  const stream = new (Legacy as any)();
  const done = once(stream, "close");
  stream.end("!");
  await done;
  expect(fs.readFileSync(file, "utf8")).toBe("keep!");
});

it("propagates a flush failure and closes the owned descriptor", async () => {
  const file = path.join(dir, "flush");
  const saved = fs.fsync;
  const error = new Error("flush failed");
  let fd = -1;
  try {
    fs.fsync = (value, callback) => {
      fd = value;
      callback(error);
    };
    const err = await new Promise(resolve => fs.writeFile(file, "abc", { flush: true }, resolve));
    expect(err).toBe(error);
    expect(fd).toBeGreaterThanOrEqual(0);
    expect(() => fs.fstatSync(fd)).toThrow();
  } finally {
    fs.fsync = saved;
  }
});

it("keeps watchFile snapshots separate from listener mutations and across deletion", async () => {
  const file = path.join(dir, "watch-recreated");
  const watcher = fs.watchFile(file, { bigint: true, interval: 10 }, () => {});
  try {
    const [absent, initial] = await once(watcher, "change");
    expect(absent).not.toBe(initial);
    expect([absent.nlink, initial.size]).toEqual([0n, 0n]);
    absent.size = 42n;
    fs.writeFileSync(file, "abc");
    const [created, previous] = await once(watcher, "change");
    expect([created.isFile(), created.size, previous.size]).toEqual([true, 3n, 0n]);
    created.size = 99n;
    fs.unlinkSync(file);
    const [missing, before] = await once(watcher, "change");
    expect([missing.nlink, before.size]).toEqual([0n, 3n]);
    before.size = 87n;
    fs.writeFileSync(file, "again");
    const [recreated, prior] = await once(watcher, "change");
    expect([recreated.size, prior.size, prior.isFile()]).toEqual([5n, 3n, true]);
  } finally {
    fs.unwatchFile(file);
  }
});

it("stops a stat watcher once and emits stop after the current call", async () => {
  const watcher = fs.watchFile(path.join(dir, "missing"), () => {});
  let calls = 0;
  watcher.on("stop", () => calls++);
  watcher.stop();
  watcher.stop();
  expect(calls).toBe(0);
  await new Promise(resolve => setImmediate(resolve));
  expect(calls).toBe(1);
});

it("walks glob segments including absolute alternates and parent components", () => {
  const root = fs.mkdtempSync(path.join(dir, "glob-"));
  fs.mkdirSync(path.join(root, "a", "c"), { recursive: true });
  fs.writeFileSync(path.join(root, "a", "c", "x"), "");
  fs.writeFileSync(path.join(root, "z"), "");
  const absolute = path.join(root, "z");
  const values = fs.globSync("{a//+(b|c)/../c/*," + absolute + "}", { cwd: root });
  expect(values.sort()).toEqual([absolute, path.join("a", "c", "x")].sort());
  expect(fs.globSync("**/*", { cwd: root, exclude: ["a/**"] })).toEqual(["z"]);
});
