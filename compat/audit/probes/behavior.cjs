"use strict";
const fs = require("node:fs");
const path = require("node:path");
const { promisify } = require("node:util");
const options = JSON.parse(process.argv[2]);
const results = Object.create(null);

function stable(v) {
  if (v === undefined) return { $undefined: true };
  if (typeof v === "bigint") return { $bigint: String(v) };
  if (typeof v === "number" && (!Number.isFinite(v) || Object.is(v, -0)))
    return { $number: Object.is(v, -0) ? "-0" : String(v) };
  if (v instanceof Uint8Array) return { bytes: [...v] };
  if (Array.isArray(v)) return v.map(stable);
  if (v && typeof v === "object")
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, stable(x)]));
  return v;
}
function error(e) {
  return { error: e.name, code: e.code ?? null };
}
async function check(key, fn) {
  if (Object.hasOwn(results, key)) throw Error("Duplicate observation " + key);
  try {
    results[key] = stable(await fn());
  } catch (e) {
    results[key] = error(e);
  }
}
function snapshot(name) {
  if (!fs.existsSync(name)) return "absent";
  const st = fs.lstatSync(name);
  if (st.isSymbolicLink()) return { link: fs.readlinkSync(name) };
  if (st.isDirectory()) return { children: fs.readdirSync(name).sort() };
  return { hex: fs.readFileSync(name).toString("hex"), links: st.nlink };
}

async function readdir({ dir, recursive, types, encoding, mode }) {
  fs.mkdirSync("root");
  fs.mkdirSync("root/子");
  fs.writeFileSync("root/file", "a");
  fs.writeFileSync("root/子/🌍", "b");
  if (dir === "dot" || dir === "slash") process.chdir("root");
  const root = { dot: ".", slash: "./", relative: "root", absolute: path.resolve("root") }[dir];
  const opts = { recursive, encoding, withFileTypes: types };
  const normalize = (v) => String(v).replaceAll(process.cwd(), "<cwd>");
  await check("entries", async () => {
    const list =
      mode === "sync"
        ? fs.readdirSync(root, opts)
        : mode === "promise"
          ? await fs.promises.readdir(root, opts)
          : await promisify(fs.readdir)(root, opts);
    return list
      .map((item) => {
        const n = types ? item.name : item;
        const info = { name: normalize(n), buffer: Buffer.isBuffer(n), absolute: path.isAbsolute(String(n)) };
        if (info.buffer) info.bytes = Buffer.from(n).toString("hex");
        if (types)
          Object.assign(info, {
            parent: normalize(item.parentPath),
            file: item.isFile(),
            dir: item.isDirectory(),
          });
        return info;
      })
      .sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  });
}

async function copy({ op, dest, mode }) {
  fs.writeFileSync("src", "ORIGINAL");
  if (dest === "hard") fs.linkSync("src", "dst");
  if (dest === "link") fs.symlinkSync("src", "dst");
  if (dest === "file" || dest === "existing-links") fs.writeFileSync("dst", "KEEP");
  if (dest === "existing-links") fs.linkSync("dst", "other");
  if (dest === "folder") fs.mkdirSync("dst");
  const target = dest === "self" ? "src" : "dst";
  await check("result", () =>
    mode === "sync" ? fs[op + "Sync"]("src", target) : fs.promises[op]("src", target)
  );
  for (const k of ["src", "dst", "other"]) await check(k, () => snapshot(k));
}

async function open({ flags, exists }) {
  if (exists) fs.writeFileSync("a", "HISTORY");
  await check("open", async () => {
    const h = await fs.promises.open("a", flags);
    try {
      return (await h.write("z", 1)).bytesWritten;
    } finally {
      await h.close();
    }
  });
  await check("stored", () => snapshot("a"));
}

async function position({ mode, form, flags }) {
  fs.writeFileSync("records", "abcd");
  const handle =
    mode === "promise" ? await fs.promises.open("records", flags) : fs.openSync("records", flags);
  const method = form === "vector" ? "writev" : "write";
  const args =
    form === "string"
      ? ["X", 1]
      : form === "buffer"
        ? [Buffer.from("X"), 0, 1, 1]
        : [[Buffer.from("X"), Buffer.from("Y")], 1];
  try {
    await check("count", async () => {
      if (mode === "promise") return (await handle[method](...args)).bytesWritten;
      if (mode === "sync") return fs[method + "Sync"](handle, ...args);
      return new Promise((resolve, reject) =>
        fs[method](handle, ...args, (e, n) => (e ? reject(e) : resolve(n)))
      );
    });
  } finally {
    if (mode === "promise") await handle.close();
    else fs.closeSync(handle);
  }
  await check("contents", () => fs.readFileSync("records", "utf8"));
}

function sqliteDb() {
  const db = new (require("node:sqlite").DatabaseSync)(":memory:");
  db.exec("CREATE TABLE records(id INTEGER PRIMARY KEY, val)");
  return db;
}

async function sequence({ model, ops }) {
  let close, observe, actions;
  if (model === "fs") {
    fs.writeFileSync("a", "abcde");
    const h = await fs.promises.open("a", "r+");
    async function read(n) {
      const buf = Buffer.alloc(4);
      const { bytesRead } = await h.read(buf, 0, 1 + (n % 4), null);
      return [bytesRead, buf];
    }
    actions = {
      write: async (n) => (await h.write(String(n))).bytesWritten,
      position: async (n) => (await h.write(Buffer.from("!"), 0, 1, n)).bytesWritten,
      read,
      append: (n) => h.appendFile(String(n)),
      truncate: () => h.truncate(0),
      resize: (n) => h.truncate(n),
      readAll: () => h.readFile(),
      writeAll: (n) => h.writeFile(String(n)),
    };
    observe = () => fs.readFileSync("a");
    close = () => h.close();
  } else if (model === "sqlite") {
    const db = sqliteDb();
    const put = (verb, n, val) => {
      const info = db.prepare(verb + " INTO records VALUES (?,?)").run(n % 4, val);
      return [info.changes, info.lastInsertRowid];
    };
    actions = {
      begin: () => db.exec("BEGIN"),
      rollback: () => db.exec("ROLLBACK"),
      commit: () => db.exec("COMMIT"),
      insert: (n) => put("INSERT", n, n),
      replace: (n) => put("REPLACE", n, String(n)),
      blob: (n) => put("REPLACE", n, new Uint8Array([n])),
      lookup: (n) => db.prepare("SELECT val FROM records WHERE id=?").get(n % 4),
    };
    observe = () => db.prepare("SELECT * FROM records ORDER BY id").all();
    close = () => db.close();
  } else if (model === "buffer") {
    const buf = Buffer.from("abcdefgh");
    let view = buf;
    actions = {
      set: (n) => buf.writeUInt8(n, n % 8),
      slice: (n) => {
        view = buf.slice(n % 6);
      },
      share: (n) => {
        view[0] = n;
      },
      copy: (n) => buf.copy(buf, n % 8, 1, 5),
      fill: (n) => buf.fill(n, 1, 3),
      swap: () => {
        buf.swap16();
      },
      utf8: () => buf.toString("utf8"),
    };
    observe = () => [buf, view];
  } else if (model === "stream") {
    const stream = new (require("node:stream").Readable)({ read() {}, highWaterMark: 6 });
    actions = {
      push: (n) => stream.push(Buffer.from(String(n))),
      unshift: (n) => stream.unshift(Buffer.from(String(n))),
      read: (n) => stream.read(n % 4),
      readByte: () => stream.read(1),
      readAll: () => stream.read(),
      isPaused: () => stream.isPaused(),
    };
    observe = () => [stream.readableLength, stream.readableEnded];
    close = () => stream.destroy();
  }
  try {
    for (const [index, [name, arg]] of ops.entries()) {
      const k = String(index).padStart(2, "0") + "." + name;
      await check(k + ".return", () => actions[name](arg));
      await check(k + ".state", observe);
    }
  } finally {
    await close?.();
  }
}

async function text({ value }) {
  const enc = new TextEncoder();
  await check("encode", () => enc.encode(value));
  for (const size of [0, 1, 2, 3, 4, 8]) {
    await check("into-" + size, () => {
      const dest = new Uint8Array(size);
      return [enc.encodeInto(value, dest), dest];
    });
  }
  await check("params", () => new URLSearchParams({ key: value }).toString());
  await check("append", () => {
    const p = new URLSearchParams();
    p.append(value, value);
    return p.toString();
  });
  await check("url", () => new URL("https://example.test/" + value).pathname);
  await check("pathname", () => {
    const u = new URL("https://example.test");
    u.pathname = value;
    return u.pathname;
  });
  await check("blob", () => new Blob([value]).text());
  await check("response", () => new Response(value).text());
  await check("buffer", () => Buffer.from(value).toString("hex"));
  await check("stringify", () => JSON.stringify(value));
}

async function main() {
  const groups = { readdir, copy, open, position, sequence, text };
  if (Object.hasOwn(groups, options.group)) await groups[options.group](options);
  else if (options.group === "contracts") await require("./contracts.cjs")(options.api, check);
  else if (options.group === "boundary") await require("./boundaries.cjs")(options, check);
  else if (options.group === "regression") await require("./regression.cjs")(options, check);
  else await require("./lifecycle.cjs")(options, check);
  console.log("@@audit " + JSON.stringify(results));
}
main().catch((e) => {
  console.error(e);
  process.exitCode = 1;
});
