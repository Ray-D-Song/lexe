import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import defaultImport from "node:fs";
import legacyImport from "fs";

import path from "node:path";
import os from "node:os";
const IS_WINDOWS = os.platform() === "win32";

it("node:fs should be the same as fs", () => {
  expect(defaultImport).toStrictEqual(legacyImport);
});

it("loads fs/promises first without taking constructors from the application global", () => {
  const out = execFileSync(process.execPath, ["-e", `
    globalThis.FSWatcher = class AppWatcher {};
    const promises = require("node:fs/promises");
    const watcher = promises.watch(".", { persistent: false });
    const pending = watcher.next();
    watcher.return();
    pending.then(({done}) => {
      const fs = require("node:fs");
      if (done && fs.FSWatcher.name === "FSWatcher" && globalThis.FSWatcher.name === "AppWatcher") {
        console.log("closed");
      }
    });
  `], { encoding: "utf8", timeout: 5000 });
  expect(out.trim()).toBe("closed");
});

it("exposes only enumerable fs properties as named ESM exports", async () => {
  const namespace = await import("node:fs");
  expect(Object.keys(namespace).sort()).toEqual([...Object.keys(defaultImport), "default"].sort());
});

const {
  constants,
  access: accessCb,
  accessSync,
  readdirSync,
  readFileSync,
  mkdtempSync,
  mkdirSync,
  renameSync,
  rmSync,
  rmdirSync,
  stat: statCb,
  statSync,
  lstat: lstatCb,
  lstatSync,
  symlinkSync,
  writeFileSync,
  openSync,
  closeSync,
  writeSync,
  readSync,
  fstatSync,
  appendFile: appendFileCb,
  appendFileSync,
  realpathSync,
  realpath,
  existsSync,
  watch,
  FSWatcher,
  createReadStream,
  promises,
} = defaultImport;

const {
  access,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  rename,
  rm,
  rmdir,
  lstat,
  symlink,
  writeFile,
  appendFile: appendFilePromise,
  realpath: realpathPromise,
} = promises;

function waitForWatchEvent(
  watcher: InstanceType<typeof FSWatcher>,
  action: () => void | Promise<void>
): Promise<[string, string | null]> {
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => {
      watcher.close();
      reject(new Error("Timed out waiting for fs.watch event"));
    }, 5000);

    watcher.once("change", (eventType: string, filename: string | null) => {
      clearTimeout(timeout);
      resolve([eventType, filename]);
    });

    Promise.resolve(action()).catch((error) => {
      clearTimeout(timeout);
      watcher.close();
      reject(error);
    });
  });
}

it("preserves the async filesystem operation and its awaiting caller", async () => {
  async function readFromCaller() {
    await defaultImport.promises.access(path.join(os.tmpdir(), "lexe-missing-" + process.pid, "file"));
  }
  await assert.rejects(readFromCaller(), (error: any) => {
    assert.equal(error.code, "ENOENT");
    assert.match(error.stack, /at async Object\.access .*\n    at async readFromCaller/);
    return true;
  });
});

describe("watch", () => {
  it("reports the caller's path and syscall if registration fails", async () => {
    const missing = "./missing-watch-" + process.pid + "/file";
    const error = { code: "ENOENT", path: missing, filename: missing, syscall: "watch" };
    assert.throws(() => watch(missing), error);
    const it = defaultImport.promises.watch(missing);
    await assert.rejects(it.next(), error);
    expect(await it.next()).toEqual({ value: undefined, done: true });
    expect(await it.return!("done")).toEqual({ value: "done", done: true });
    const unopened = defaultImport.promises.watch(missing);
    await assert.rejects(unopened.throw!(new Error("stop")), /stop/);
    expect((await unopened.next()).done).toBe(true);
  });

  it("should watch file changes", async () => {
    const dirPath = await mkdtemp(path.join(os.tmpdir(), "watch-"));
    const filePath = path.join(dirPath, "file.txt");
    await writeFile(filePath, "before");

    const watcher = watch(filePath);
    try {
      const [eventType, filename] = await waitForWatchEvent(watcher, () =>
        writeFile(filePath, "after")
      );

      expect(["change", "rename"]).toContain(eventType);
      expect(filename === null || typeof filename === "string").toBeTruthy();
    } finally {
      watcher.close();
      await rm(dirPath, { recursive: true, force: true });
    }
  });

  it("closes once without an error when aborted before or after registration", async () => {
    for (const preAborted of [false, true]) {
      const ac = new AbortController();
      ac.signal.addEventListener("abort", e => e.stopImmediatePropagation());
      if (preAborted) ac.abort();
      const watcher = watch(".", { signal: ac.signal, persistent: false });
      const events: string[] = [];
      watcher.on("error", () => events.push("error"));
      watcher.on("close", () => events.push("close"));
      ac.abort();
      expect(events).toEqual([]);
      await new Promise<void>(resolve => setImmediate(resolve));
      expect(events).toEqual(["close"]);
      watcher.close();
    }
    assert.throws(() => watch(".", { signal: null } as any), { code: "ERR_INVALID_ARG_TYPE" });
  });

  it("rejects one pending promise watch read with the abort cause", async () => {
    const ac = new AbortController();
    const it = defaultImport.promises.watch(".", { signal: ac.signal });
    const first = it.next();
    const next = it.next();
    ac.abort("stop");
    await expect(first).rejects.toMatchObject({ name: "AbortError", code: "ABORT_ERR", cause: "stop" });
    expect((await next).done).toBe(true);
    expect((await it.next()).done).toBe(true);
  });

  it("should support listener argument, ref, unref, and close", async () => {
    const dirPath = await mkdtemp(path.join(os.tmpdir(), "watch-"));
    const filePath = path.join(dirPath, "file.txt");
    await writeFile(filePath, "before");

    let eventCount = 0;
    const watcher = watch(filePath, () => {
      eventCount++;
    });

    try {
      expect(watcher).toBeInstanceOf(FSWatcher);
      expect(watcher.ref()).toBe(watcher);
      expect(watcher.unref()).toBe(watcher);

      await waitForWatchEvent(watcher, () => writeFile(filePath, "after"));
      expect(eventCount).toBeGreaterThan(0);

      let closed = 0;
      watcher.close();
      watcher.on("close", () => closed++);
      watcher.close();
      expect(closed).toBe(0);
      await new Promise<void>(resolve => process.nextTick(resolve));
      expect(closed).toBe(1);
    } finally {
      watcher.close();
      await rm(dirPath, { recursive: true, force: true });
    }
  });

  it("should expose watch from node:fs and fs", () => {
    expect(defaultImport.watch).toBe(legacyImport.watch);
    expect(defaultImport.FSWatcher).toBe(legacyImport.FSWatcher);
    expect(Object.hasOwn(globalThis, "FSWatcher")).toBe(false);
  });
});

describe("readdir", () => {
  it("distinguishes callback and promise recursion and only reads aborted for cancellable work", async () => {
    const dir = "fixtures/fs/readdir";
    const options = { recursive: 1 } as any;
    const invalid = { code: "ERR_INVALID_ARG_TYPE" };
    assert.throws(() => readdirSync(dir, options), invalid);
    assert.throws(() => defaultImport.readdir(dir, options, () => {}), invalid);
    expect((await promises.readdir(dir, options)).length).toBe(3);

    const signal = { get aborted() { throw new Error("unexpected abort check"); } };
    expect((await promises.readdir(dir, { signal } as any)).length).toBe(2);
    await assert.rejects(readFile(path.join(dir, "readdir.js"), { signal: { aborted: 1, reason: "cancel" } } as any), {
      code: "ABORT_ERR", cause: "cancel",
    });
  });

  it("reads promise options before returning and rejects invalid arguments asynchronously", async () => {
    const dir = "fixtures/fs/readdir";
    const options = { withFileTypes: true, recursive: true, encoding: "utf8" } as const;
    const pending = promises.readdir(dir, options);
    Object.assign(options, { withFileTypes: false, recursive: false, encoding: "buffer" });
    const entries = await pending;
    expect(entries.length).toBe(3);
    expect(entries.every((entry) => entry instanceof defaultImport.Dirent && typeof entry.name === "string")).toBe(true);

    const failure = new Error("accessor failed");
    let reads = 0;
    const rejected = promises.readdir(dir, {
      get withFileTypes(): false {
        reads++;
        throw failure;
      },
    });
    expect(reads).toBe(1);
    await assert.rejects(rejected, (err) => err === failure);
    await assert.rejects(promises.readdir(null as any), { code: "ERR_INVALID_ARG_TYPE" });
    await assert.rejects(promises.readdir(dir, { signal: "oops" } as any), {
      code: "ERR_INVALID_ARG_TYPE",
      message: /options.signal.*AbortSignal.*Received type string/,
    });
  });

  it("should read a directory", async () => {
    const dir = await readdir(".cargo");
    expect(dir).toEqual(["config.toml"]);
  });

  it("should read a directory with types", async () => {
    const dir = await readdir(".cargo", { withFileTypes: true });
    expect(dir).toEqual([
      {
        name: "config.toml",
        parentPath: ".cargo",
      },
    ]);
    expect(dir[0].isFile()).toBeTruthy();
  });

  it("preserves the caller's trailing separator in the direct parent", async () => {
    const dir = await readdir(".cargo/", { withFileTypes: true });
    expect(dir).toEqual([
      {
        name: "config.toml",
        parentPath: ".cargo/",
      },
    ]);
    expect(dir[0].isFile()).toBeTruthy();
  });

  it("should read a directory", async () => {
    const dir = await readdir(".cargo");
    expect(dir).toEqual(["config.toml"]);
  });

  it("should read a directory with recursive", async () => {
    const dir = await readdir("fixtures/fs/readdir", {
      recursive: true,
    });
    const compare = (a: string, b: string) => (a >= b ? 1 : -1);
    expect(dir.sort(compare)).toEqual(
      [
        IS_WINDOWS ? "recursive\\readdir.js" : "recursive/readdir.js",
        "recursive",
        "readdir.js",
      ].sort(compare)
    );
  });
});

describe("readdirSync", () => {
  it("requires string paths only when a recursive read joins a Buffer name", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "lexe-readdir-"));
    const opts = { encoding: "buffer", recursive: true, withFileTypes: true } as const;
    const error = { name: "TypeError", code: "ERR_INVALID_ARG_TYPE" };
    try {
      expect(readdirSync(dir, opts)).toEqual([]);
      writeFileSync(path.join(dir, "f"), "");
      const [entry] = await promises.readdir(dir, opts);
      expect(Buffer.isBuffer(entry.name)).toBe(true);
      assert.throws(() => readdirSync(dir, opts), error);
      await assert.rejects(promises.readdir(dir, { ...opts, withFileTypes: false }), error);
      mkdirSync(path.join(dir, "d"));
      await assert.rejects(promises.readdir(dir, opts), error);
      await assert.rejects(promises.readdir(path.join(dir, "missing"), opts), { code: "ENOENT" });
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("retains the path view on directory entries and handles, independently of name encoding", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "lexe-parent-"));
    const options = { encoding: "buffer", withFileTypes: true } as const;
    try {
      writeFileSync(path.join(dir, "file"), "");
      const view = Buffer.from("!" + dir).subarray(1);
      const plain = new Uint8Array(view);
      expect(readdirSync(view, { withFileTypes: true })[0].parentPath).toBe(view);
      const [entry] = await promises.readdir(plain, options);
      expect(entry.parentPath).toBe(plain);
      expect(Buffer.isBuffer(entry.name)).toBe(true);
      await new Promise<void>((resolve, reject) => defaultImport.readdir(view, options, (error, entries) => {
        if (error) return reject(error);
        if (entries[0].parentPath !== view) return reject(new Error("path identity lost in callback"));
        resolve();
      }));
      const handle = defaultImport.opendirSync(view, options);
      try {
        expect(handle.path).toBe(view);
        expect(handle.readSync()?.parentPath).toBe(view);
      } finally { handle.closeSync(); }
      const nested = path.join(dir, "sub");
      mkdirSync(nested);
      const err = { code: "ERR_INVALID_ARG_TYPE" };
      assert.throws(() => readdirSync(plain, { recursive: true }), err);
      await assert.rejects(promises.readdir(view, { recursive: true, withFileTypes: true }), err);
      const handleAsync = await promises.opendir(plain, { recursive: true });
      try {
        expect(handleAsync.path).toBe(plain);
        await assert.rejects(async () => { while (await handleAsync.read()) {} }, err);
      } finally { await handleAsync.close(); }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("lists each directory as one batch before visiting queued subdirectories", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "lexe-tree-"));
    try {
      for (const name of ["a", "b"]) {
        mkdirSync(path.join(dir, name));
        writeFileSync(path.join(dir, name, "leaf"), "");
      }
      const a = path.join("a", "leaf");
      const b = path.join("b", "leaf");
      const options = { recursive: true };
      expect(readdirSync(dir, options)).toEqual(["a", "b", a, b]);
      const callback = await new Promise<string[]>((resolve, reject) =>
        defaultImport.readdir(dir, options, (err, names) => err ? reject(err) : resolve(names))
      );
      expect(callback).toEqual(["a", "b", a, b]);
      expect(await promises.readdir(dir, options)).toEqual(["a", "b", b, a]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("keeps dot-root names relative and separates nested Dirent parents", () => {
    const names = readdirSync(".", { encoding: "buffer" });
    expect(names.some((name) => name.toString() === ".cargo")).toBe(true);
    const entries = readdirSync("./fixtures/fs/readdir/", { withFileTypes: true, recursive: true });
    const parents = entries
      .filter((entry) => entry.isFile() && entry.name === "readdir.js")
      .map((entry) => entry.parentPath.replaceAll("\\", "/"))
      .sort();
    expect(parents).toEqual(["./fixtures/fs/readdir/", "fixtures/fs/readdir/recursive"]);
  });

  it("should read a directory synchronously", () => {
    const dir = readdirSync(".cargo");
    expect(dir).toEqual(["config.toml"]);
  });

  it("should read a directory with types synchronously", () => {
    const dir = readdirSync(".cargo", {
      withFileTypes: true,
    });
    expect(dir).toEqual([
      {
        name: "config.toml",
        parentPath: ".cargo",
      },
    ]);
    expect(dir[0].isFile()).toBeTruthy();
  });

  it("should read a directory synchronously", () => {
    const dir = readdirSync(".cargo");
    expect(dir).toEqual(["config.toml"]);
  });

  it("should read a directory with recursive synchronously", () => {
    const dir = readdirSync("fixtures/fs/readdir", {
      recursive: true,
    });
    const compare = (a: string | Buffer, b: string | Buffer): number =>
      a >= b ? 1 : -1;
    expect(dir.sort(compare)).toEqual(
      [
        IS_WINDOWS ? "recursive\\readdir.js" : "recursive/readdir.js",
        "recursive",
        "readdir.js",
      ].sort(compare)
    );
  });
});

describe("readfile", () => {
  it("should read a file", async () => {
    const buf = await readFile("fixtures/hello.txt");
    const text = buf.toString();
    const base64Text = buf.toString("base64");
    const hexText = buf.toString("hex");

    expect(buf).toBeInstanceOf(Buffer);
    expect(buf).toBeInstanceOf(Uint8Array);
    expect(text).toEqual("hello world!");
    expect(base64Text).toEqual("aGVsbG8gd29ybGQh");
    expect(hexText).toEqual("68656c6c6f20776f726c6421");
  });

  it("should return a string when encoding is provided as option", async () => {
    const text = await readFile("fixtures/hello.txt", {
      encoding: "utf-8",
    });
    expect(typeof text).toEqual("string");
    expect(text).toEqual("hello world!");
  });

  it("should return a string when encoding is provided as string", async () => {
    const text = await readFile("fixtures/hello.txt", "utf-8");
    expect(typeof text).toEqual("string");
    expect(text).toEqual("hello world!");
  });

  it("should return a string when encoding is provided as string with different cases", async () => {
    // @ts-ignore
    const text = await readFile("fixtures/hello.txt", "Utf-8");
    expect(typeof text).toEqual("string");
    expect(text).toEqual("hello world!");
  });
});

describe("readfileSync", () => {
  it("should read a file synchronously", () => {
    const buf = readFileSync("fixtures/hello.txt");
    const text = buf.toString();
    const base64Text = buf.toString("base64");
    const hexText = buf.toString("hex");

    expect(buf).toBeInstanceOf(Buffer);
    expect(buf).toBeInstanceOf(Uint8Array);
    expect(text).toEqual("hello world!");
    expect(base64Text).toEqual("aGVsbG8gd29ybGQh");
    expect(hexText).toEqual("68656c6c6f20776f726c6421");
  });

  it("should return a string when encoding is provided as option synchronously", () => {
    const text = readFileSync("fixtures/hello.txt", {
      encoding: "utf-8",
    });
    expect(typeof text).toEqual("string");
    expect(text).toEqual("hello world!");
  });

  it("should return a string when encoding is provided as string synchronously", () => {
    const text = readFileSync("fixtures/hello.txt", "utf-8");
    expect(typeof text).toEqual("string");
    expect(text).toEqual("hello world!");
  });

  it("should return a string when encoding is provided as string with different cases synchronously", async () => {
    // @ts-ignore
    const text = readFileSync("fixtures/hello.txt", "Utf-8");
    expect(typeof text).toEqual("string");
    expect(text).toEqual("hello world!");
  });
});

describe("mkdtemp", () => {
  it("should create a temporary directory with a given prefix", async () => {
    // Create a temporary directory with the given prefix
    const prefix = "test-";
    const dirPath = await mkdtemp(path.join(os.tmpdir(), prefix));

    // Check that the directory exists
    const dirExists = await promises
      .stat(dirPath)
      .then(() => true)
      .catch(() => false);
    expect(dirExists).toBeTruthy();

    // Check that the directory has the correct prefix
    const dirPrefix = path.basename(dirPath).slice(0, prefix.length);
    expect(dirPrefix).toEqual(prefix);

    // Clean up the temporary directory
    await rmdir(dirPath);
  });
});

describe("mkdtempSync", () => {
  it("should create a temporary directory with a given prefix synchronously", () => {
    // Create a temporary directory with the given prefix
    const prefix = "test-";
    const dirPath = mkdtempSync(path.join(os.tmpdir(), prefix));

    // Check that the directory exists
    const dirExists = statSync(dirPath);
    expect(dirExists).toBeTruthy();

    // Check that the directory has the correct prefix
    const dirPrefix = path.basename(dirPath).slice(0, prefix.length);
    expect(dirPrefix).toEqual(prefix);

    // Clean up the temporary directory
    rmdirSync(dirPath);
  });
});

describe("mkdir", () => {
  it("should create a directory with the given path", async () => {
    const dirPath = await mkdtemp(path.join(os.tmpdir(), "test-"));

    //non recursive should reject
    await expect(mkdir(dirPath)).rejects.toThrow(/dir/);

    await mkdir(dirPath, { recursive: true });

    // Check that the directory exists
    const dirExists = await checkDirExists(dirPath);
    expect(dirExists).toBeTruthy();

    await rmdir(dirPath, { recursive: true });

    await mkdir(`${dirPath}/./`, { recursive: true });

    // Check that the directory exists
    const dirExists2 = await checkDirExists(dirPath);
    expect(dirExists2).toBeTruthy();

    // Clean up the directory
    await rmdir(dirPath, { recursive: true });
  });
});

describe("mkdirSync", () => {
  it("should create a directory with the given path synchronously", () => {
    const dirPath = mkdtempSync(path.join(os.tmpdir(), "test-"));

    //non recursive should reject
    expect(() => mkdirSync(dirPath)).toThrow(
      IS_WINDOWS ? /Can\'t create dir/ : /[fF]ile.*exists/
    );

    mkdirSync(dirPath, { recursive: true });

    // Check that the directory exists
    const dirExists = statSync(dirPath);
    expect(dirExists).toBeTruthy();

    // Clean up the directory
    rmdirSync(dirPath, { recursive: true });
  });
});

describe("writeFile", () => {
  it("should write a file", async () => {
    const tmpDir = await mkdtemp(path.join(os.tmpdir(), "test-"));
    const filePath = path.join(tmpDir, "test");
    const fileContents = "hello";
    await writeFile(filePath, fileContents);

    const contents = (await readFile(filePath)).toString();

    expect(fileContents).toEqual(contents);

    await rmdir(tmpDir, { recursive: true });
  });

  if (!IS_WINDOWS) {
    it("should write file with permissions", async () => {
      const tmpDir = await mkdtemp(path.join(os.tmpdir(), "test-"));
      const filePath = path.join(tmpDir, "test");
      const fileContents = "hello";
      const mode = 0o644;
      await writeFile(filePath, fileContents, { mode });

      const stats = statSync(filePath);
      expect(stats.mode & 0o777).toEqual(mode);

      await rmdir(tmpDir, { recursive: true });
    });
  }
});

describe("writeFileSync", () => {
  it("should write a file", () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "test-"));
    const filePath = path.join(tmpDir, "test");
    const fileContents = "hello";
    writeFileSync(filePath, fileContents);

    const contents = readFileSync(filePath).toString();

    expect(fileContents).toEqual(contents);

    rmdirSync(tmpDir, { recursive: true });
  });

  if (!IS_WINDOWS) {
    it("should write file with permissions", async () => {
      const tmpDir = await mkdtemp(path.join(os.tmpdir(), "test-"));
      const filePath = path.join(tmpDir, "test");
      const fileContents = "hello";
      const mode = 0o644;
      writeFileSync(filePath, fileContents, { mode });

      const stats = statSync(filePath);
      expect(stats.mode & 0o777).toEqual(mode);

      rmdirSync(tmpDir, { recursive: true });
    });
  }
});

describe("rm", () => {
  it("should delete file and directory", async () => {
    const tmpDir = await mkdtemp(path.join(os.tmpdir(), "test-"));
    const filePath = path.join(tmpDir, "test");
    const fileContents = "hello";
    await writeFile(filePath, fileContents);

    const contents = (await readFile(filePath)).toString();
    expect(fileContents).toEqual(contents);

    // Should delete file
    await rm(filePath, { recursive: true });
    await expect(access(filePath)).rejects.toThrow(
      /[Nn]o such file or directory/
    );

    // Check dir still exists and then delete it
    await access(tmpDir);
    await rm(tmpDir, { recursive: true });
    await expect(access(filePath)).rejects.toThrow(
      /[Nn]o such file or directory/
    );
  });
  it("should throw an error if file does not exists", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "test-"));
    const filePath = path.join(tmpDir, "test");

    await expect(rm(filePath, {})).rejects.toThrow(
      IS_WINDOWS ? /\(os error 2\)/ : /[Nn]o such file or directory/
    );
  });
  it("should not throw an error if file does not exists and force is used", async () => {
    const tmpDir = await mkdtemp(path.join(os.tmpdir(), "test-"));
    const filePath = path.join(tmpDir, "test");

    await expect(access(filePath)).rejects.toThrow(
      /[Nn]o such file or directory/
    );

    // Should not throw an exception since it does not exists
    await rm(filePath, { force: true, recursive: true });
  });
});
describe("rmSync", () => {
  it("should delete file and directory with rm synchronously", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "test-"));
    const filePath = path.join(tmpDir, "test");
    const fileContents = "hello";
    await writeFile(filePath, fileContents);

    const contents = readFileSync(filePath).toString();

    expect(fileContents).toEqual(contents);

    // Should delete file
    rmSync(filePath, { recursive: true });
    expect(() => accessSync(filePath)).toThrow(/[Nn]o such file or directory/);

    // Check dir still exists and then delete it
    accessSync(tmpDir);
    rmSync(tmpDir, { recursive: true });
    expect(() => accessSync(tmpDir)).toThrow(/[Nn]o such file or directory/);
  });
  it("should throw an error if file does not exists with rm synchronously", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "test-"));
    const filePath = path.join(tmpDir, "test");

    expect(() => rmSync(filePath, {})).toThrow(
      IS_WINDOWS ? /\(os error 2\)/ : /[Nn]o such file or directory/
    );
  });
  it("should not throw an error if file does not exists and force is used with rm synchronously", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "test-"));
    const filePath = path.join(tmpDir, "test");

    expect(() => accessSync(filePath)).toThrow(/[Nn]o such file or directory/);

    // Should not throw an exception since it does not exists
    rmSync(filePath, { force: true, recursive: true });
  });
});

describe("access", () => {
  it("should access a file", async () => {
    const filePath = "fixtures/hello.txt";
    await access(filePath);
  });

  it("should handle execute permission check", async () => {
    const filePath = "fixtures/hello.txt";
    if (IS_WINDOWS) {
      // On Windows, X_OK doesn't check Unix-style execute bits
      // Windows determines executability by file extension, so X_OK typically succeeds
      await access(filePath, constants.X_OK);
    } else {
      // On Unix, X_OK throws for files without execute permission
      await expect(access(filePath, constants.X_OK)).rejects.toThrow(
        /[pP]ermission denied/
      );
    }
  });

  it("should throw if not exists", async () => {
    const filePath = "fixtures/nothing";
    await expect(access(filePath)).rejects.toThrow(
      /[nN]o such file or directory/
    );
  });

  it("should access a file", async () => {
    const filePath = "fixtures/hello.txt";
    await access(filePath);
  });
});

describe("accessSync", () => {
  it("should access a file synchronously", () => {
    const filePath = "fixtures/hello.txt";
    accessSync(filePath);
  });

  it("should handle execute permission check synchronously", () => {
    const filePath = "fixtures/hello.txt";
    if (IS_WINDOWS) {
      // On Windows, X_OK doesn't check Unix-style execute bits
      // Windows determines executability by file extension, so X_OK typically succeeds
      accessSync(filePath, constants.X_OK);
    } else {
      // On Unix, X_OK throws for files without execute permission
      expect(() => accessSync(filePath, constants.X_OK)).toThrow(
        /[pP]ermission denied/
      );
    }
  });

  it("should throw if not exists synchronously", () => {
    const filePath = "fixtures/nothing";
    expect(() => accessSync(filePath)).toThrow(/[Nn]o such file or directory/);
  });
});

describe("rename", () => {
  it("should rename a directory", async () => {
    const tmpDir = await mkdtemp(path.join(os.tmpdir(), "test-"));
    const oldPath = path.join(tmpDir, "old");
    const newPath = path.join(tmpDir, "new");

    await mkdir(oldPath);
    await rename(oldPath, newPath);

    const oldDirExists = await checkDirExists(oldPath);
    const newDirExists = await checkDirExists(newPath);

    expect(oldDirExists).toBeFalsy();
    expect(newDirExists).toBeTruthy();

    // Cleanup
    await rmdir(tmpDir, { recursive: true });
  });

  it("should throw error if source doesn't exist", async () => {
    const tmpDir = await mkdtemp(path.join(os.tmpdir(), "test-"));
    const oldPath = path.join(tmpDir, "nonexistent");
    const newPath = path.join(tmpDir, "new");

    await expect(rename(oldPath, newPath)).rejects.toThrow(
      /ENOENT: no such file or directory, rename .* -> /
    );

    await rmdir(tmpDir, { recursive: true });
  });
});

describe("renameSync", () => {
  it("should rename a directory synchronously", () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "test-"));
    const oldPath = path.join(tmpDir, "old");
    const newPath = path.join(tmpDir, "new");

    mkdirSync(oldPath);
    renameSync(oldPath, newPath);

    // Check if old path doesn't exist (should throw)
    // Windows previously returned "Can't stat"; shared fs errors use ENOENT-style messages.
    expect(() => statSync(oldPath)).toThrow(
      /[Nn]o such file or directory|os error 2|ENOENT/
    );

    // Check if new path exists and is a directory
    const newDirStat = statSync(newPath);
    expect(newDirStat.isDirectory()).toBeTruthy();

    // Cleanup
    rmdirSync(tmpDir, { recursive: true });
  });

  it("should throw error if source doesn't exist synchronously", () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "test-"));
    const oldPath = path.join(tmpDir, "nonexistent");
    const newPath = path.join(tmpDir, "new");

    expect(() => renameSync(oldPath, newPath)).toThrow(
      /ENOENT: no such file or directory, rename .* -> /
    );

    rmdirSync(tmpDir, { recursive: true });
  });
});

describe("symlink", () => {
  it("should create a symlink", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "test-"));
    const filePath = path.join(tmpDir, "file");
    const linkPath = path.join(tmpDir, "link");

    const expectedContent = "hello world";
    await writeFile(filePath, expectedContent);
    await symlink(filePath, linkPath);

    // Check if new path exists and is a symlink
    const linkStat = await lstat(linkPath);
    expect(linkStat.isSymbolicLink()).toBeTruthy();

    // Verify symlink works by reading content through it
    const content = await readFile(linkPath, "utf-8");
    expect(content).toBe(expectedContent);

    // Cleanup
    rmdirSync(tmpDir, { recursive: true });
  });
});

describe("symlinkSync", () => {
  it("should create a symlink synchronously", () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "test-"));
    const filePath = path.join(tmpDir, "file");
    const linkPath = path.join(tmpDir, "link");

    const expectedContent = "hello world";
    writeFileSync(filePath, expectedContent);
    symlinkSync(filePath, linkPath);

    // Check if new path exists and is a symlink
    const linkStat = lstatSync(linkPath);
    expect(linkStat.isSymbolicLink()).toBeTruthy();

    // Verify symlink works by reading content through it
    const content = readFileSync(linkPath, "utf-8");
    expect(content).toBe(expectedContent);

    // Cleanup
    rmdirSync(tmpDir, { recursive: true });
  });
});

describe("realpath", () => {
  it("should resolve absolute and relative paths synchronously", () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "realpath-"));
    const filePath = path.join(tmpDir, "file.txt");
    writeFileSync(filePath, "data");

    const absolute = realpathSync(filePath);
    expect(path.isAbsolute(absolute)).toBeTruthy();
    expect(absolute).toBe(path.join(realpathSync(tmpDir), "file.txt"));
    expect(realpathSync(absolute)).toBe(absolute);

    const relativeFile = path.relative(process.cwd(), filePath);
    expect(realpathSync(relativeFile)).toBe(absolute);

    rmdirSync(tmpDir, { recursive: true });
  });

  it("should resolve directories and follow symlinks", () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "realpath-"));
    const filePath = path.join(tmpDir, "file.txt");
    const linkPath = path.join(tmpDir, "link.txt");
    writeFileSync(filePath, "data");
    symlinkSync(filePath, linkPath);

    expect(path.isAbsolute(realpathSync(tmpDir))).toBeTruthy();
    expect(realpathSync(linkPath)).toBe(realpathSync(filePath));

    rmdirSync(tmpDir, { recursive: true });
  });

  it("should expose realpathSync.native and realpath.native", () => {
    expect(typeof realpathSync.native).toBe("function");
    expect(typeof realpath.native).toBe("function");

    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "realpath-"));
    const filePath = path.join(tmpDir, "file.txt");
    writeFileSync(filePath, "data");

    expect(realpathSync.native(filePath)).toBe(realpathSync(filePath));

    rmdirSync(tmpDir, { recursive: true });
  });

  it("should accept Buffer and file: URL inputs", async () => {
    const { pathToFileURL } = await import("node:url");
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "realpath-"));
    const filePath = path.join(tmpDir, "file.txt");
    writeFileSync(filePath, "data");
    const expected = realpathSync(filePath);

    expect(realpathSync(Buffer.from(filePath))).toBe(expected);
    expect(realpathSync(pathToFileURL(filePath))).toBe(expected);

    rmdirSync(tmpDir, { recursive: true });
  });

  it("realpathSync accepts broad ArrayBufferView inputs (not CRS-restricted)", () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "realpath-"));
    const filePath = path.join(tmpDir, "file.txt");
    writeFileSync(filePath, "data");
    const expected = realpathSync(filePath);
    const bytes = Buffer.from(filePath, "utf8");
    const ab = bytes.buffer.slice(
      bytes.byteOffset,
      bytes.byteOffset + bytes.byteLength
    );

    // UTF-8 path bytes via ArrayBuffer / DataView / Int8Array must resolve.
    expect(realpathSync(ab)).toBe(expected);
    expect(realpathSync(new DataView(ab))).toBe(expected);
    expect(realpathSync(new Int8Array(bytes))).toBe(expected);

    // Uint16Array is accepted (enters FS resolution); must not sync-TypeError.
    // Content is raw LE u16 bytes, so ENOENT is expected — not TypeError.
    try {
      realpathSync(new Uint16Array([0x2f]));
    } catch (err: any) {
      expect(err).not.toBeInstanceOf(TypeError);
      expect(String(err.message || err)).not.toMatch(
        /must be of type string or an instance of Buffer or URL/i
      );
    }

    rmdirSync(tmpDir, { recursive: true });
  });

  it("should reject non-file URLs and invalid UTF-8 Buffer", async () => {
    expect(() => realpathSync(new URL("https://example.com/x"))).toThrow(
      /scheme file/i
    );
    expect(() => realpathSync(Buffer.from([0xff, 0xfe, 0xfd]))).toThrow(
      /UTF-8/i
    );
  });

  it("should reject encoded path separators in file: URL input", () => {
    expect(() => realpathSync(new URL("file:///tmp/a%2Fb"))).toThrow(
      /encoded \/ characters/i
    );
  });

  it("should support encoding options including buffer/hex/base64", () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "realpath-"));
    const filePath = path.join(tmpDir, "file.txt");
    writeFileSync(filePath, "data");
    const expected = realpathSync(filePath);

    expect(realpathSync(filePath, "utf8")).toBe(expected);
    expect(realpathSync(filePath, { encoding: "utf8" })).toBe(expected);
    expect(realpathSync(filePath, "")).toBe(expected);
    expect(realpathSync(filePath, { encoding: "" })).toBe(expected);

    const asBuffer = realpathSync(filePath, "buffer");
    expect(Buffer.isBuffer(asBuffer)).toBeTruthy();
    expect(asBuffer.toString("utf8")).toBe(expected);

    const asHex = realpathSync(filePath, { encoding: "hex" });
    expect(asHex).toBe(Buffer.from(expected).toString("hex"));

    const asBase64 = realpathSync(filePath, "base64");
    expect(asBase64).toBe(Buffer.from(expected).toString("base64"));

    rmdirSync(tmpDir, { recursive: true });
  });

  it("should reject illegal encodings before I/O on all entry points", async () => {
    const missing = path.join(
      os.tmpdir(),
      `realpath-missing-encoding-${Date.now()}`
    );

    expect(() => realpathSync(missing, "nope")).toThrow("The argument 'encoding' is invalid encoding. Received 'nope'");
    expect(() => realpathSync(".", { encoding: "nope" })).toThrow(
      "The argument 'encoding' is invalid encoding. Received 'nope'"
    );

    await expect(realpathPromise(missing, "nope")).rejects.toThrow(
      "The argument 'encoding' is invalid encoding. Received 'nope'"
    );

    expect(() =>
      realpath(".", "nope", () => {
        throw new Error("callback must not run for illegal encoding");
      })
    ).toThrow("The argument 'encoding' is invalid encoding. Received 'nope'");
  });

  it("should invoke callback asynchronously with (error, result)", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "realpath-"));
    const filePath = path.join(tmpDir, "file.txt");
    writeFileSync(filePath, "data");
    const expected = realpathSync(filePath);

    let syncFlag = false;
    const result = await new Promise<string>((resolve, reject) => {
      realpath(filePath, (err, resolved) => {
        if (err) {
          reject(err);
          return;
        }
        expect(syncFlag).toBeTruthy();
        resolve(resolved);
      });
      syncFlag = true;
    });
    expect(result).toBe(expected);

    const nativeResult = await new Promise<string>((resolve, reject) => {
      realpath.native(filePath, { encoding: "utf8" }, (err, resolved) => {
        if (err) {
          reject(err);
          return;
        }
        resolve(resolved);
      });
    });
    expect(nativeResult).toBe(expected);

    rmdirSync(tmpDir, { recursive: true });
  });

  it("should reject missing paths with code/path/syscall", async () => {
    const missing = path.join(
      os.tmpdir(),
      `realpath-missing-${Date.now()}-${Math.random()}`
    );

    try {
      realpathSync(missing);
      expect(false).toBeTruthy();
    } catch (err: any) {
      expect(err.code).toBe("ENOENT");
      expect(err.path).toBe(missing);
      expect(err.syscall).toBe("lstat");
    }

    await expect(realpathPromise(missing)).rejects.toMatchObject({
      code: "ENOENT",
      path: missing,
      syscall: "realpath",
    });

    const callbackErr = await new Promise<any>((resolve) => {
      realpath(missing, (err) => resolve(err));
    });
    expect(callbackErr.code).toBe("ENOENT");
    expect(callbackErr.path).toBe(missing);
    expect(callbackErr.syscall).toBe("lstat");
    assert.throws(() => realpathSync.native(missing), { code: "ENOENT", syscall: "realpath" });
    assert.throws(() => realpathSync(path.join(missing, "child")), {
      code: "ENOENT", syscall: "lstat", path: missing,
    });
  });

  it("should work via fs.promises and fs/promises", async () => {
    const promisesMod = await import("fs/promises");
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "realpath-"));
    const filePath = path.join(tmpDir, "file.txt");
    writeFileSync(filePath, "data");
    const expected = realpathSync(filePath);

    expect(await realpathPromise(filePath)).toBe(expected);
    expect(await promisesMod.realpath(filePath)).toBe(expected);
    expect(await promisesMod.default.realpath(filePath)).toBe(expected);
    expect(promisesMod.realpath).toBe(promisesMod.default.realpath);

    rmdirSync(tmpDir, { recursive: true });
  });
});

describe("callback access/stat/lstat and existsSync", () => {
  it("named and default exports should be the same function references", () => {
    expect(defaultImport.access).toBe(accessCb);
    expect(defaultImport.stat).toBe(statCb);
    expect(defaultImport.lstat).toBe(lstatCb);
    expect(defaultImport.existsSync).toBe(existsSync);
  });

  it("promisify(fs.stat) should return Stats with isFile()", async () => {
    const { promisify } = await import("util");
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "stat-"));
    const filePath = path.join(tmpDir, "file.txt");
    writeFileSync(filePath, "data");

    const stats = await promisify(statCb)(filePath);
    expect(stats.isFile()).toBeTruthy();

    rmdirSync(tmpDir, { recursive: true });
  });

  it("promisify(fs.lstat) should report symbolic links", async () => {
    const { promisify } = await import("util");
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "lstat-"));
    const filePath = path.join(tmpDir, "file.txt");
    const linkPath = path.join(tmpDir, "link");
    writeFileSync(filePath, "data");
    symlinkSync(filePath, linkPath);

    const stats = await promisify(lstatCb)(linkPath);
    expect(stats.isSymbolicLink()).toBeTruthy();

    rmdirSync(tmpDir, { recursive: true });
  });

  it("promisify(fs.access) should resolve for existing and reject for missing", async () => {
    const { promisify } = await import("util");
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "access-"));
    const filePath = path.join(tmpDir, "file.txt");
    const missing = path.join(tmpDir, "missing.txt");
    writeFileSync(filePath, "data");

    await promisify(accessCb)(filePath);
    await expect(promisify(accessCb)(missing)).rejects.toMatchObject({
      code: "ENOENT",
      path: missing,
      syscall: "access",
    });

    rmdirSync(tmpDir, { recursive: true });
  });

  it("callback APIs should not run synchronously on the current stack", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "cb-async-"));
    const filePath = path.join(tmpDir, "file.txt");
    writeFileSync(filePath, "data");

    let syncFlag = true;
    const done = new Promise<void>((resolve, reject) => {
      statCb(filePath, (err: Error | null) => {
        try {
          expect(syncFlag).toBeFalsy();
          expect(err).toBeNull();
          resolve();
        } catch (e) {
          reject(e);
        }
      });
    });
    syncFlag = false;
    await done;

    rmdirSync(tmpDir, { recursive: true });
  });

  it("callback errors should include code, path, and syscall", async () => {
    const missing = path.join(
      os.tmpdir(),
      `stat-missing-${Date.now()}-${Math.random()}`
    );

    const err = await new Promise<any>((resolve) => {
      statCb(missing, (e) => resolve(e));
    });
    expect(err.code).toBe("ENOENT");
    expect(err.path).toBe(missing);
    expect(err.syscall).toBe("stat");
  });

  it("existsSync should report files, directories, and missing paths", () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "exists-"));
    const filePath = path.join(tmpDir, "file.txt");
    writeFileSync(filePath, "data");

    expect(existsSync(filePath)).toBeTruthy();
    expect(existsSync(tmpDir)).toBeTruthy();

    rmSync(filePath);
    expect(existsSync(filePath)).toBeFalsy();

    rmdirSync(tmpDir, { recursive: true });
  });

  it("keeps own metadata and lazy writable dates on both Stats prototypes", () => {
    const api = defaultImport as any;
    expect({} instanceof api.Stats).toBe(false);
    for (const bigint of [false, true]) {
      const stats = statSync("fixtures/hello.txt", { bigint }) as any;
      expect(stats).toBeInstanceOf(bigint ? api.BigIntStats : api.Stats);
      expect(stats instanceof (bigint ? api.Stats : api.BigIntStats)).toBe(false);
      expect(Object.keys(stats)).toEqual([
        "dev", "mode", "nlink", "uid", "gid", "rdev", "blksize", "ino", "size", "blocks",
        "atimeMs", "mtimeMs", "ctimeMs", "birthtimeMs",
        ...(bigint ? ["atimeNs", "mtimeNs", "ctimeNs", "birthtimeNs"] : []),
      ]);
      expect(Object.hasOwn(stats, "mtime")).toBe(false);
      stats.atime = 2;
      stats.mtimeMs = bigint ? 1235n : 1234.75;
      expect(stats.atime).toBe(2);
      expect(stats.mtime.getTime()).toBe(1235);
      expect(stats.mtime).toBe(stats.mtime);
      expect(Object.keys(stats)).not.toContain("mtime");
      stats.mtime = 3;
      expect(stats.mtime).toBe(3);
    }
  });

  it("supports bigint Stats and throwIfNoEntry options", async () => {
    const syncBig = statSync("fixtures/hello.txt", { bigint: true });
    expect(syncBig).toBeInstanceOf((defaultImport as any).BigIntStats);
    expect(typeof syncBig.size).toBe("bigint");
    expect(typeof syncBig.mtimeMs).toBe("bigint");
    expect(typeof syncBig.mtimeNs).toBe("bigint");
    expect(syncBig.mtimeMs).toBe(syncBig.mtimeNs / 1000000n);
    expect(syncBig.mtime).toBeInstanceOf(Date);
    expect(syncBig.isFile()).toBe(true);

    const lstatBig = lstatSync("fixtures/hello.txt", { bigint: true });
    expect(typeof lstatBig.dev).toBe("bigint");

    const cbBig: any = await new Promise((resolve, reject) => {
      statCb("fixtures/hello.txt", { bigint: true }, (err: any, st: any) =>
        err ? reject(err) : resolve(st)
      );
    });
    expect(typeof cbBig.size).toBe("bigint");

    const cbLstatBig: any = await new Promise((resolve, reject) => {
      lstatCb("fixtures/hello.txt", { bigint: true }, (err: any, st: any) =>
        err ? reject(err) : resolve(st)
      );
    });
    expect(typeof cbLstatBig.size).toBe("bigint");

    expect(
      statSync(path.join(os.tmpdir(), "missing-lexe-stat-entry"), {
        throwIfNoEntry: false,
      })
    ).toBeUndefined();
    expect(
      lstatSync(path.join(os.tmpdir(), "missing-lexe-lstat-entry"), {
        throwIfNoEntry: false,
      })
    ).toBeUndefined();
  });

  it("access callback should reject invalid mode values", () => {
    expect(() => accessCb("fixtures/hello.txt", -1, () => {})).toThrow(
      /out of range|mode/
    );
    expect(() => accessCb("fixtures/hello.txt", Number.NaN, () => {})).toThrow(
      /out of range|mode/
    );
    expect(() => accessCb("fixtures/hello.txt", 1.5, () => {})).toThrow(
      /out of range|mode/
    );
  });
});

describe("createReadStream", () => {
  it("reads a small file fully", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "lexe-crs-"));
    const filePath = path.join(tmpDir, "small.txt");
    writeFileSync(filePath, "hello-createReadStream");
    try {
      const stream = createReadStream(filePath);
      expect(stream.path).toBe(filePath);
      const chunks: Buffer[] = [];
      for await (const chunk of stream) {
        chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
      }
      expect(Buffer.concat(chunks).toString()).toBe("hello-createReadStream");
    } finally {
      rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it("reads multiple chunks for large highWaterMark-limited files", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "lexe-crs-"));
    const filePath = path.join(tmpDir, "large.bin");
    const payload = Buffer.alloc(200, 0x61);
    writeFileSync(filePath, payload);
    try {
      const stream = createReadStream(filePath, { highWaterMark: 64 });
      const chunks: Buffer[] = [];
      for await (const chunk of stream) {
        chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
      }
      expect(chunks.length).toBeGreaterThan(1);
      expect(Buffer.concat(chunks).equals(payload)).toBe(true);
    } finally {
      rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it("supports start/end range and encoding", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "lexe-crs-"));
    const filePath = path.join(tmpDir, "range.txt");
    writeFileSync(filePath, "0123456789");
    try {
      const stream = createReadStream(filePath, {
        start: 2,
        end: 5,
        encoding: "utf8",
      });
      let body = "";
      for await (const chunk of stream) {
        body += chunk;
      }
      expect(body).toBe("2345");
    } finally {
      rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it("emits error for missing files", async () => {
    const stream = createReadStream(path.join(os.tmpdir(), "no-such-lexe-crs-file"));
    await expect(
      (async () => {
        for await (const _ of stream) {
          // drain
        }
      })()
    ).rejects.toBeTruthy();
  });

  it("supports fd and autoClose:false", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "lexe-crs-fd-"));
    const filePath = path.join(tmpDir, "fd.txt");
    writeFileSync(filePath, "hello-fd-stream");
    const fsApi = defaultImport as any;
    try {
      const fd = openSync(filePath, "r");
      const rs = createReadStream(null as any, {
        fd,
        autoClose: false,
        start: 6,
        end: 7,
      });
      const chunks: Buffer[] = [];
      for await (const c of rs) {
        chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c));
      }
      expect(Buffer.concat(chunks).toString()).toBe("fd");
      expect(fstatSync(fd).size).toBe(15);
      closeSync(fd);

      const fh = await promises.open(filePath, "r");
      const fhStream = createReadStream(null as any, { fd: fh as any });
      const fhChunks: Buffer[] = [];
      for await (const c of fhStream) {
        fhChunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c));
      }
      expect(Buffer.concat(fhChunks).toString()).toBe("hello-fd-stream");
      expect(() => fsApi.fstatSync(fh.fd)).toThrow();
    } finally {
      rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it("supports AbortSignal and custom fs provider", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "lexe-crs-sig-"));
    const filePath = path.join(tmpDir, "sig.txt");
    writeFileSync(filePath, "abcdef");
    const fsApi = defaultImport as any;
    try {
      const ac = new AbortController();
      ac.abort();
      const aborted = createReadStream(filePath, { signal: ac.signal });
      await expect(
        (async () => {
          for await (const _ of aborted) {
            // drain
          }
        })()
      ).rejects.toMatchObject({ name: "AbortError", code: "ABORT_ERR" });

      const ops: string[] = [];
      const customFs = {
        open(p: string, flags: string, mode: number, cb: any) {
          ops.push("open");
          fsApi.open(p, flags, mode, cb);
        },
        read(fd: number, buf: Buffer, off: number, len: number, pos: number | null, cb: any) {
          ops.push("read");
          fsApi.read(fd, buf, off, len, pos, cb);
        },
        close(fd: number, cb: any) {
          ops.push("close");
          fsApi.close(fd, cb);
        },
      };
      const custom = createReadStream(filePath, { fs: customFs } as any);
      const chunks: Buffer[] = [];
      for await (const c of custom) {
        chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c));
      }
      expect(Buffer.concat(chunks).toString()).toBe("abcdef");
      expect(ops[0]).toBe("open");
      expect(ops).toContain("read");
      expect(ops).toContain("close");
    } finally {
      rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it("accepts Buffer and file URL paths", async () => {
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "lexe-crs-"));
    const filePath = path.join(tmpDir, "pathlike.txt");
    writeFileSync(filePath, "pathlike-ok");
    try {
      const fromBuffer = createReadStream(Buffer.from(filePath, "utf8"));
      let body = "";
      for await (const chunk of fromBuffer) {
        body += Buffer.isBuffer(chunk) ? chunk.toString() : String(chunk);
      }
      expect(body).toBe("pathlike-ok");

      const { pathToFileURL } = await import("node:url");
      const fromUrl = createReadStream(pathToFileURL(filePath));
      body = "";
      for await (const chunk of fromUrl) {
        body += Buffer.isBuffer(chunk) ? chunk.toString() : String(chunk);
      }
      expect(body).toBe("pathlike-ok");
    } finally {
      rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it("rejects invalid UTF-8 Buffer and non-Uint8 ArrayBufferViews", () => {
    expect(() => createReadStream(Buffer.from([0xff]))).toThrow(
      /invalid UTF-8|Uint8Array|Buffer or URL/i
    );
    expect(() => createReadStream(new Uint16Array([0x2f]) as any)).toThrow(
      /string or an instance of Buffer or URL/i
    );
    expect(() => createReadStream(new DataView(new ArrayBuffer(1)) as any)).toThrow(
      /string or an instance of Buffer or URL/i
    );
  });

  it("rejects detached Uint8Array and Buffer without panicking", () => {
    const ab = new ArrayBuffer(8);
    const u8 = new Uint8Array(ab);
    ab.transfer();
    expect(() => createReadStream(u8)).toThrow(TypeError);

    // Buffer sharing a transferable ArrayBuffer
    const ab2 = new ArrayBuffer(32);
    const buf = Buffer.from(ab2);
    buf.write("hello-path");
    ab2.transfer();
    expect(() => createReadStream(buf)).toThrow(TypeError);
  });
});

// Helper function to check if directory exists
const checkDirExists = async (dirPath: string) => {
  return await promises
    .stat(dirPath)
    .then(() => true)
    .catch(() => false);
};

// `defaultImport` is the fs namespace; aliases keep the new tests readable.
const fs = defaultImport as any;
const fsp = fs.promises as any;
const join = path.join;
const tmpdir = os.tmpdir;

describe("createWriteStream", () => {
  const tmp = (name: string) => join(tmpdir(), `lexe-ws-${process.pid}-${name}`);

  it("writes string and Buffer chunks and closes the handle", async () => {
    const file = tmp("basic.txt");
    const ws = fs.createWriteStream(file);
    ws.write("hello ");
    ws.write(Buffer.from("buffer"));
    ws.end("-end");
    await new Promise<void>((resolve, reject) => {
      ws.on("finish", resolve);
      ws.on("error", reject);
    });
    expect(fs.readFileSync(file, "utf8")).toBe("hello buffer-end");
    // Node exposes bytesWritten on the stream.
    expect(ws.bytesWritten).toBe("hello buffer-end".length);
    fs.rmSync(file, { force: true });
  });

  it("appends when flags is 'a'", async () => {
    const file = tmp("append.txt");
    fs.writeFileSync(file, "first");
    await new Promise<void>((resolve, reject) => {
      const ws = fs.createWriteStream(file, { flags: "a" });
      ws.on("finish", resolve);
      ws.on("error", reject);
      ws.end("+second");
    });
    expect(fs.readFileSync(file, "utf8")).toBe("first+second");
    fs.rmSync(file, { force: true });
  });

  it("round-trips through createReadStream", async () => {
    const file = tmp("roundtrip.txt");
    await new Promise<void>((resolve, reject) => {
      const ws = fs.createWriteStream(file);
      ws.on("finish", resolve);
      ws.on("error", reject);
      ws.end("round trip payload");
    });

    const chunks: Buffer[] = [];
    await new Promise<void>((resolve, reject) => {
      const rs = fs.createReadStream(file);
      rs.on("data", (c: Buffer) => chunks.push(c));
      rs.on("end", resolve);
      rs.on("error", reject);
    });
    expect(Buffer.concat(chunks).toString()).toBe("round trip payload");
    fs.rmSync(file, { force: true });
  });

  it("supports fd, autoClose:false, signal, and custom fs provider", async () => {
    const file = tmp("opts.txt");
    const fd = fs.openSync(file, "w");
    await new Promise<void>((resolve, reject) => {
      const ws = fs.createWriteStream(null, { fd, autoClose: false });
      ws.on("finish", resolve);
      ws.on("error", reject);
      ws.end("via-fd");
    });
    expect(fs.fstatSync(fd).size).toBe(6);
    fs.closeSync(fd);
    expect(fs.readFileSync(file, "utf8")).toBe("via-fd");

    const file2 = tmp("opts-fh.txt");
    const fh = await fsp.open(file2, "w");
    await new Promise<void>((resolve, reject) => {
      const ws = fs.createWriteStream(null, { fd: fh });
      ws.on("finish", resolve);
      ws.on("error", reject);
      ws.end("via-fh");
    });
    expect(fs.readFileSync(file2, "utf8")).toBe("via-fh");
    expect(() => fs.fstatSync(fh.fd)).toThrow();

    const ac = new AbortController();
    ac.abort();
    const aborted = fs.createWriteStream(tmp("opts-abort.txt"), { signal: ac.signal });
    const err = await new Promise<any>((resolve) => aborted.on("error", resolve));
    expect(err.name).toBe("AbortError");
    expect(err.code).toBe("ABORT_ERR");

    const file3 = tmp("opts-custom.txt");
    const ops: string[] = [];
    const customFs = {
      open(p: string, flags: string, mode: number, cb: any) {
        ops.push("open");
        fs.open(p, flags, mode, cb);
      },
      write(fdArg: number, buf: Buffer, off: number, len: number, pos: number | null, cb: any) {
        ops.push("write");
        fs.write(fdArg, buf, off, len, pos, cb);
      },
      close(fdArg: number, cb: any) {
        ops.push("close");
        fs.close(fdArg, cb);
      },
    };
    await new Promise<void>((resolve, reject) => {
      const ws = fs.createWriteStream(file3, { fs: customFs });
      ws.on("close", resolve);
      ws.on("error", reject);
      ws.end("custom-write");
    });
    expect(fs.readFileSync(file3, "utf8")).toBe("custom-write");
    expect(ops).toEqual(["open", "write", "close"]);

    fs.rmSync(file, { force: true });
    fs.rmSync(file2, { force: true });
    fs.rmSync(file3, { force: true });
  });
});

describe("fs error metadata", () => {
  it("attaches code/syscall/path like Node", async () => {
    await expect(
      (readFile as any)("/definitely-not-here/x")
    ).rejects.toMatchObject({
      code: "ENOENT",
      syscall: "open",
      path: "/definitely-not-here/x",
    });

    expect(() => fs.readFileSync("/definitely-not-here/y")).toThrow();
    try {
      fs.readFileSync("/definitely-not-here/y");
    } catch (err: any) {
      expect(err.code).toBe("ENOENT");
      expect(err.syscall).toBe("open");
      expect(err.path).toBe("/definitely-not-here/y");
    }
  });

  it("mkdtemp/mkdir failures carry a code", async () => {
    await expect(
      (mkdir as any)("/definitely-not-here/deep/dir")
    ).rejects.toMatchObject({ code: "ENOENT", syscall: "mkdir" });
  });
});

describe("fs class exports", () => {
  it("Stats is exported and matches stat results", () => {
    const st = fs.statSync(tmpdir());
    expect(typeof fs.Stats).toBe("function");
    expect(st).toBeInstanceOf(fs.Stats);
  });

  it("Dirent is exported and matches readdir results", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "lexe-dirent-"));
    try {
      writeFileSync(path.join(dir, "sample"), "data");
      const [entry] = fs.readdirSync(dir, { withFileTypes: true });
      expect(typeof fs.Dirent).toBe("function");
      expect({} instanceof fs.Dirent).toBe(false);
      expect(entry.constructor).toBe(fs.Dirent);
      const manual = new fs.Dirent("folder", fs.constants.UV_DIRENT_DIR, dir);
      expect([manual.name, manual.parentPath, manual.isDirectory(), manual.isFile()])
        .toEqual(["folder", dir, true, false]);
      expect(entry).toBeInstanceOf(fs.Dirent);
      expect(entry.name).toBe("sample");
      expect(entry.isFile()).toBe(true);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("appendFile / appendFileSync", () => {
  const tmpFile = (name = "append.txt") => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "test-append-"));
    return { dir, file: path.join(dir, name) };
  };

  it("creates the file when missing and appends when present", () => {
    const { dir, file } = tmpFile();
    appendFileSync(file, "a");
    expect(readFileSync(file, "utf8")).toBe("a");
    appendFileSync(file, "b");
    expect(readFileSync(file, "utf8")).toBe("ab");
    rmSync(dir, { recursive: true, force: true });
  });

  it("does not truncate an existing file", () => {
    const { dir, file } = tmpFile();
    writeFileSync(file, "keep");
    appendFileSync(file, "-more");
    expect(readFileSync(file, "utf8")).toBe("keep-more");
    rmSync(dir, { recursive: true, force: true });
  });

  it("keeps chunks in order across many appends", () => {
    const { dir, file } = tmpFile();
    for (let i = 0; i < 50; i++) appendFileSync(file, String(i % 10));
    expect(readFileSync(file, "utf8")).toBe(
      Array.from({ length: 50 }, (_, i) => String(i % 10)).join("")
    );
    rmSync(dir, { recursive: true, force: true });
  });

  it("mixes strings and buffers without tearing multibyte text", () => {
    const { dir, file } = tmpFile();
    appendFileSync(file, "héllo");
    appendFileSync(file, Buffer.from("→"));
    appendFileSync(file, "世界");
    expect(readFileSync(file, "utf8")).toBe("héllo→世界");
    rmSync(dir, { recursive: true, force: true });
  });

  it("accepts string, Buffer, TypedArray and DataView", () => {
    const { dir, file } = tmpFile();
    appendFileSync(file, "s");
    appendFileSync(file, Buffer.from("B"));
    appendFileSync(file, new Uint8Array([0x55]));
    appendFileSync(file, new DataView(new Uint8Array([0x44]).buffer));
    expect(readFileSync(file, "utf8")).toBe("sBUD");
    rmSync(dir, { recursive: true, force: true });
  });

  it("rejects other data types with ERR_INVALID_ARG_TYPE", () => {
    const { dir, file } = tmpFile();
    for (const bad of [42, {}, null, undefined]) {
      let err: any;
      try {
        appendFileSync(file, bad as any);
      } catch (e) {
        err = e;
      }
      expect(`${typeof bad}:${err && err.code}`).toBe(
        `${typeof bad}:ERR_INVALID_ARG_TYPE`
      );
      expect(err).toBeInstanceOf(TypeError);
    }
    rmSync(dir, { recursive: true, force: true });
  });

  it("honours the encoding option", () => {
    const { dir, file } = tmpFile();
    appendFileSync(file, "é", { encoding: "latin1" });
    expect(Array.from(readFileSync(file))).toEqual([0xe9]);
    rmSync(dir, { recursive: true, force: true });
  });

  it("honours the mode option on creation", () => {
    if (IS_WINDOWS) return;
    const { dir, file } = tmpFile();
    appendFileSync(file, "m", { mode: 0o600 });
    expect(statSync(file).mode & 0o777).toBe(0o600);
    rmSync(dir, { recursive: true, force: true });
  });

  it("throws EEXIST for flag 'ax' on an existing file", () => {
    const { dir, file } = tmpFile();
    writeFileSync(file, "x");
    let err: any;
    try {
      appendFileSync(file, "y", { flag: "ax" });
    } catch (e) {
      err = e;
    }
    expect(err && err.code).toBe("EEXIST");
    // and works when the file does not exist
    const fresh = path.join(dir, "fresh.txt");
    appendFileSync(fresh, "y", { flag: "ax" });
    expect(readFileSync(fresh, "utf8")).toBe("y");
    rmSync(dir, { recursive: true, force: true });
  });

  it("accepts flag 'a+' and still appends", () => {
    const { dir, file } = tmpFile();
    appendFileSync(file, "z", { flag: "a+" });
    appendFileSync(file, "w", { flag: "a+" });
    expect(readFileSync(file, "utf8")).toBe("zw");
    rmSync(dir, { recursive: true, force: true });
  });

  it("reports ERR_INVALID_ARG_VALUE for an unknown flag", () => {
    const { dir, file } = tmpFile();
    let err: any;
    try {
      appendFileSync(file, "q", { flag: "notaflag" });
    } catch (e) {
      err = e;
    }
    expect(err && err.code).toBe("ERR_INVALID_ARG_VALUE");
    rmSync(dir, { recursive: true, force: true });
  });

  it("maps path failures to the same codes as Node", () => {
    let missing: any;
    try {
      appendFileSync("/definitely-not-here-xyz/f.txt", "a");
    } catch (e) {
      missing = e;
    }
    expect(missing && missing.code).toBe("ENOENT");

    const dir = mkdtempSync(path.join(os.tmpdir(), "test-append-"));
    let isDir: any;
    try {
      appendFileSync(dir, "a");
    } catch (e) {
      isDir = e;
    }
    expect(isDir && isDir.code).toBe("EISDIR");
    rmSync(dir, { recursive: true, force: true });
  });

  it("appends through the callback form with an error-first callback", async () => {
    const { dir, file } = tmpFile();
    await new Promise<void>((resolve, reject) => {
      appendFileCb(file, "cb1", (err: any) => {
        if (err) reject(err);
        else resolve();
      });
    });
    expect(readFileSync(file, "utf8")).toBe("cb1");

    await new Promise<void>((resolve) => {
      appendFileCb("/definitely-not-here-xyz/f.txt", "x", (err: any) => {
        expect(err && err.code).toBe("ENOENT");
        resolve();
      });
    });
    rmSync(dir, { recursive: true, force: true });
  });

  it("appends through the promise form", async () => {
    const { dir, file } = tmpFile();
    await appendFilePromise(file, "p1");
    await appendFilePromise(file, "p2");
    expect(readFileSync(file, "utf8")).toBe("p1p2");
    await expect(
      appendFilePromise("/definitely-not-here-xyz/f.txt", "x")
    ).rejects.toMatchObject({ code: "ENOENT" });
    rmSync(dir, { recursive: true, force: true });
  });

  it("agrees between the sync, callback and promise forms", async () => {
    const { dir, file } = tmpFile();
    appendFileSync(file, "s");
    await appendFilePromise(file, "p");
    await new Promise<void>((resolve, reject) => {
      appendFileCb(file, "c", (err: any) => (err ? reject(err) : resolve()));
    });
    expect(readFileSync(file, "utf8")).toBe("spc");
    rmSync(dir, { recursive: true, force: true });
  });
});

describe("fd sync family", () => {
  const tmp = (contents = "") => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "test-fd-"));
    const file = path.join(dir, "f.txt");
    writeFileSync(file, contents);
    return { dir, file, cleanup: () => rmSync(dir, { recursive: true, force: true }) };
  };

  it("openSync returns a numeric descriptor and closes cleanly", () => {
    const { file, cleanup } = tmp("abc");
    const fd = openSync(file, "r");
    expect(typeof fd).toBe("number");
    expect(Number.isInteger(fd)).toBe(true);
    expect(() => closeSync(fd)).not.toThrow();
    cleanup();
  });

  it("writeSync returns the number of bytes written", () => {
    const { file, cleanup } = tmp();
    const fd = openSync(file, "w");
    expect(writeSync(fd, "hello")).toBe(5);
    expect(writeSync(fd, Buffer.from([1, 2, 3]))).toBe(3);
    closeSync(fd);
    expect(readFileSync(file, "utf8")).toBe("hello\u0001\u0002\u0003");
    cleanup();
  });

  it("readSync returns bytesRead, and 0 at end of file", () => {
    const { file, cleanup } = tmp("0123456789");
    const fd = openSync(file, "r");
    const buf = Buffer.alloc(4);
    expect(readSync(fd, buf, 0, 4, 0)).toBe(4);
    expect(buf.toString()).toBe("0123");
    expect(readSync(fd, Buffer.alloc(4), 0, 4, 999)).toBe(0);
    closeSync(fd);
    cleanup();
  });

  it("readSync honours offset and length", () => {
    const { file, cleanup } = tmp("0123456789");
    const fd = openSync(file, "r");
    const buf = Buffer.alloc(6);
    expect(readSync(fd, buf, 2, 3, 0)).toBe(3);
    expect(buf.subarray(2, 5).toString()).toBe("012");
    closeSync(fd);
    cleanup();
  });

  it("position null continues from the shared offset", () => {
    const { file, cleanup } = tmp("0123456789");
    const fd = openSync(file, "r");
    const a = Buffer.alloc(3);
    expect(readSync(fd, a, 0, 3, null)).toBe(3);
    expect(a.toString()).toBe("012");
    const b = Buffer.alloc(3);
    expect(readSync(fd, b, 0, 3, null)).toBe(3);
    expect(b.toString()).toBe("345");
    closeSync(fd);
    cleanup();
  });

  it("an explicit position does not move the shared offset", () => {
    const { file, cleanup } = tmp("0123456789");
    const fd = openSync(file, "r");
    const a = Buffer.alloc(2);
    expect(readSync(fd, a, 0, 2, 5)).toBe(2);
    expect(a.toString()).toBe("56");
    const b = Buffer.alloc(2);
    expect(readSync(fd, b, 0, 2, null)).toBe(2);
    expect(b.toString()).toBe("01");
    closeSync(fd);
    cleanup();
  });

  it("fstatSync reports size for an open descriptor", () => {
    const { file, cleanup } = tmp("abcdef");
    const fd = openSync(file, "r");
    const st = fstatSync(fd);
    expect(st.size).toBe(6);
    expect(st.isFile()).toBe(true);
    closeSync(fd);
    cleanup();
  });

  it("EBADF carries the failing syscall", () => {
    const cases: Array<[string, () => void]> = [
      ["close", () => closeSync(999999)],
      ["write", () => writeSync(999999, "x")],
      ["read", () => readSync(999999, Buffer.alloc(1), 0, 1, 0)],
      ["fstat", () => fstatSync(999999)],
    ];
    for (const [syscall, run] of cases) {
      let err: any;
      try {
        run();
      } catch (e) {
        err = e;
      }
      expect(`${syscall}:${err && err.code}:${err && err.syscall}`).toBe(
        `${syscall}:EBADF:${syscall}`
      );
    }
  });

  it("closing twice is EBADF on the second call", () => {
    const { file, cleanup } = tmp("x");
    const fd = openSync(file, "r");
    closeSync(fd);
    let err: any;
    try {
      closeSync(fd);
    } catch (e) {
      err = e;
    }
    expect(err && err.code).toBe("EBADF");
    cleanup();
  });

  it("rejects bad arguments with ERR_OUT_OF_RANGE, not a TypeError", () => {
    const { file, cleanup } = tmp("abc");
    // `r+` so the write cases fail on the argument check, not on a read-only
    // descriptor.
    const fd = openSync(file, "r+");
    // `writeSync` does not validate `position` (measured on Node: a string, an
    // object and a fraction are all accepted and behave like `null`), so only
    // `readSync` appears with a bad `position` here.
    const cases = [
      () => readSync(fd, Buffer.alloc(2), 0, 10, 0),
      () => readSync(fd, Buffer.alloc(2), 5, 1, 0),
      () => writeSync(fd, Buffer.from("x"), 5, 1, 0),
      () => readSync(fd, Buffer.alloc(2), 0, 2, 1.5),
    ];
    for (const run of cases) {
      let err: any;
      try {
        run();
      } catch (e) {
        err = e;
      }
      expect(err && err.code).toBe("ERR_OUT_OF_RANGE");
    }
    closeSync(fd);
    cleanup();
  });

  it("openSync maps flags to the same errors as Node", () => {
    const { dir, file, cleanup } = tmp("x");
    let err: any;
    try {
      openSync(path.join(dir, "missing.txt"), "r");
    } catch (e) {
      err = e;
    }
    expect(err && err.code).toBe("ENOENT");

    err = undefined;
    try {
      openSync(file, "wx");
    } catch (e) {
      err = e;
    }
    expect(err && err.code).toBe("EEXIST");

    err = undefined;
    try {
      openSync(file, "notaflag");
    } catch (e) {
      err = e;
    }
    expect(err && err.code).toBe("ERR_INVALID_ARG_VALUE");
    cleanup();
  });

  it("FileHandle writes respect append mode and the current cursor", async () => {
    const { file, cleanup } = tmp("ABCDE");
    try {
      const append = await promises.open(file, "a");
      try {
        await append.writeFile("Z");
        await promises.writeFile(append, "!");
      } finally {
        await append.close();
      }
      expect(readFileSync(file, "utf8")).toBe("ABCDEZ!");

      const handle = await promises.open(file, "r+");
      try {
        await handle.read(Buffer.alloc(2), 0, 2, null);
        await handle.writeFile("x");
        await handle.appendFile("y");
      } finally {
        await handle.close();
      }
      expect(readFileSync(file, "utf8")).toBe("ABxyEZ!");
    } finally {
      cleanup();
    }
  });

  it("transfers ownership and the current cursor only after cloning succeeds", async () => {
    const { file, cleanup } = tmp("abcdef");
    const handle = await promises.open(file);
    try {
      await handle.read(Buffer.alloc(2));
      expect(() => structuredClone({ handle, bad() {} }, { transfer: [handle] })).toThrow();
      expect(handle.fd).toBeGreaterThanOrEqual(0);
      const moved = structuredClone(handle, { transfer: [handle] });
      try {
        expect(handle.fd).toBe(-1);
        expect(await moved.readFile("utf8")).toBe("cdef");
      } finally {
        await moved.close();
      }
    } finally {
      if (handle.fd !== -1) await handle.close();
      cleanup();
    }
  });

  it("waits for pending writes and emits close exactly once", async () => {
    const { file, cleanup } = tmp("prior:");
    const handle = await promises.open(file, "a");
    let closed = 0;
    handle.on("close", () => { closed++; });
    try {
      const write = handle.writeFile(Buffer.alloc(1024 * 1024, 97));
      await Promise.all([write, handle.close(), handle.close()]);
      await handle[Symbol.asyncDispose]();
      expect(handle.fd).toBe(-1);
      expect(closed).toBe(1);
      expect(readFileSync(file).length).toBe(6 + 1024 * 1024);
      await expect(handle.writeFile("late")).rejects.toMatchObject({ code: "EBADF" });
    } finally {
      await handle.close();
      cleanup();
    }
  });

  it("writes iterable chunks at the handle cursor and stops on cancellation", async () => {
    const { file, cleanup } = tmp("abcde");
    const handle = await promises.open(file, "r+");
    try {
      const controller = new AbortController();
      async function* pieces() {
        yield "A";
        yield Buffer.from("B");
        controller.abort();
        yield "C";
      }
      await expect(handle.writeFile(pieces(), { signal: controller.signal })).rejects.toMatchObject({
        name: "AbortError", code: "ABORT_ERR",
      });
      expect(readFileSync(file, "utf8")).toBe("ABcde");
      const signal = new Proxy(controller.signal, {});
      await expect(handle.readFile({ signal })).rejects.toMatchObject({ code: "ABORT_ERR" });
    } finally {
      await handle.close();
      cleanup();
    }
  });

  it("failed validation and already aborted I/O leave the file intact", async () => {
    const { file, cleanup } = tmp("original");
    try {
      const signal = AbortSignal.abort();
      const handle = await promises.open(file, "r+");
      try {
        await expect(handle.writeFile("bad", { encoding: "invalid" as BufferEncoding })).rejects.toMatchObject({
          code: "ERR_INVALID_ARG_VALUE",
        });
        for (const operation of [
          () => handle.writeFile("bad", { signal }),
          () => promises.writeFile(file, "bad", { signal }),
          () => handle.readFile({ signal }),
          () => promises.readFile(file, { signal }),
        ]) {
          await expect(operation()).rejects.toMatchObject({ name: "AbortError", code: "ABORT_ERR" });
        }
      } finally {
        await handle.close();
      }
      expect(readFileSync(file, "utf8")).toBe("original");
    } finally {
      cleanup();
    }
  });

  it("sync and async access to one descriptor share the cursor", async () => {
    const { file, cleanup } = tmp("0123456789");
    const handle: any = await (defaultImport as any).promises.open(file, "r");
    try {
      const a = Buffer.alloc(3);
      expect(readSync(handle.fd, a, 0, 3, null)).toBe(3);
      expect(a.toString()).toBe("012");

      const r = await handle.read(Buffer.alloc(3), 0, 3, null);
      expect(r.bytesRead).toBe(3);
      expect(r.buffer.subarray(0, r.bytesRead).toString()).toBe("345");

      const c = Buffer.alloc(3);
      expect(readSync(handle.fd, c, 0, 3, null)).toBe(3);
      expect(c.toString()).toBe("678");
    } finally {
      await handle.close();
    }
    cleanup();
  });

  it("uses raw descriptors for sync I/O and requires FileHandle for promises", async () => {
    const dir = mkdtempSync(join(tmpdir(), "lexe-fs-fd-"));
    const p = join(dir, "session.jsonl");
    const fd = openSync(p, "wx");
    try {
      (defaultImport as any).writeFileSync(fd, '{"a":1}\n');
      (defaultImport as any).writeFileSync(fd, '{"b":2}\n');
    } finally {
      closeSync(fd);
    }

    const rfd = openSync(p, "r");
    try {
      const content = (defaultImport as any).readFileSync(rfd, "utf8");
      expect(content).toBe('{"a":1}\n{"b":2}\n');
    } finally {
      closeSync(rfd);
    }

    const handle: any = await (defaultImport as any).promises.open(p, "a");
    try {
      const promises = (defaultImport as any).promises;
      for (const method of ["readFile", "writeFile", "appendFile"]) {
        const args = method === "readFile" ? [] : ["unexpected"];
        await expect(promises[method](handle.fd, ...args)).rejects.toMatchObject({
          code: "ERR_INVALID_ARG_TYPE",
        });
      }
      await promises.writeFile(handle, '{"c":3}\n');
    } finally {
      await handle.close();
    }
    expect((defaultImport as any).readFileSync(p, "utf8")).toBe('{"a":1}\n{"b":2}\n{"c":3}\n');
    rmSync(dir, { recursive: true, force: true });
  });
});

