import assert from "node:assert/strict";
import fs from "node:fs";
import fsp from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { spawnCapture } from "./test-utils";

it("warns on garbage-collected file handles only if still owned and open", async () => {
  const result = await spawnCapture(process.execPath, ["--expose-gc", "--no-warnings", "-e", `
    const fs = require("node:fs/promises");
    const assert = require("node:assert/strict");
    const warnings = [];
    process.on("warning", w => warnings.push(w.code || w.message));
    async function create() {
      const a = await fs.open("Cargo.toml");
      const b = await fs.open("Cargo.toml");
      const c = await fs.open("Cargo.toml");
      await a.close();
      await structuredClone(b, { transfer: [b] }).close();
      return c.fd;
    }
    create().then(fd => setImmediate(() => {
      gc();
      setImmediate(() => {
        assert.deepEqual(warnings, ["Closing file descriptor " + fd + " on garbage collection", "DEP0137"]);
        console.log("ok");
      });
    }));
  `]);
  assert.equal(result.code, 0, result.stderr);
  expect(result.stdout).toBe("ok\n");
});

const F = fs as any;
const FP = fsp as any;

const makeTmpDir = () => fs.mkdtempSync(path.join(os.tmpdir(), "lexe-fs-parity-"));

const call = <T = any>(fn: (cb: (err: any, ...rest: any[]) => void) => void): Promise<T> =>
  new Promise((resolve, reject) => {
    fn((err: any, ...rest: any[]) => (err ? reject(err) : resolve(rest as any as T)));
  });

describe("fs and fs/promises full Node.js parity", () => {
  it("honors readFile flags only for paths and validates before opening or consuming", async () => {
    const dir = makeTmpDir();
    const file = path.join(dir, "data");
    try {
      expect(await fsp.readFile(file, { flag: "a+", encoding: "utf8" })).toBe("");
      expect(fs.existsSync(file)).toBe(true);
      fs.writeFileSync(file, "keep");
      await expect(call((cb) => fs.readFile(file, { flag: "ax+" }, cb))).rejects.toMatchObject({
        code: "EEXIST",
      });
      expect(() => F.readFileSync(file, { encoding: "bogus", flag: "w+" })).toThrow();
      await expect(fsp.readFile(file, { signal: AbortSignal.abort(), flag: "w+" })).rejects.toMatchObject({
        code: "ABORT_ERR",
      });
      const fd = fs.openSync(file, "r");
      try {
        expect(() => F.readFileSync(fd, "bogus")).toThrow();
        expect(fs.readFileSync(fd, { encoding: "utf8", flag: "w+" })).toBe("keep");
      } finally {
        fs.closeSync(fd);
      }
      expect(fs.readFileSync(file, { flag: "w+" }).length).toBe(0);
      expect(fs.statSync(file).size).toBe(0);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("keeps mkdir on the OS-resolved path without changing existing modes", async () => {
    const dir = makeTmpDir();
    try {
      const parent = path.join(dir, "parent");
      fs.mkdirSync(parent, 0o700);
      const mode = fs.statSync(parent).mode;
      expect(await fsp.mkdir(parent, { recursive: true, mode: 0o777 })).toBeUndefined();
      expect(fs.statSync(parent).mode).toBe(mode);
      const absent = path.join(dir, "absent");
      expect(() => F.mkdirSync(absent, { mode: "888" })).toThrow();
      await expect(fsp.mkdtemp(path.join(absent, "tmp-"))).rejects.toMatchObject({ code: "ENOENT" });
      expect(fs.existsSync(absent)).toBe(false);
      if (process.platform !== "win32") {
        fs.mkdirSync(path.join(parent, "target"));
        const link = path.join(dir, "link");
        fs.symlinkSync(path.join(parent, "target"), link);
        const requested = link + "/../new";
        expect(fs.mkdirSync(requested + "/leaf", { recursive: true })).toBe(requested);
        expect(fs.existsSync(path.join(dir, "new"))).toBe(false);
        const names = [];
        for await (const entry of await fsp.opendir(parent, { recursive: true })) {
          names.push(entry.name);
        }
        expect(names.sort()).toEqual(["leaf", "new", "target"]);
      }
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("exports the Node.js fs and fs/promises members for this platform", () => {
    for (const key of Object.keys(F)) {
      if (key === "lchmod" || key === "lchmodSync") continue;
      expect(F[key]).not.toBeUndefined();
    }
    const expectedCallbacks = [
      "unlink",
      "chmod",
      "chown",
      "lchown",
      "copyFile",
      "cp",
      "glob",
      "link",
      "lutimes",
      "mkdir",
      "mkdtemp",
      "opendir",
      "readlink",
      "rename",
      "rm",
      "rmdir",
      "statfs",
      "symlink",
      "truncate",
      "utimes",
      "read",
      "write",
      "fchown",
      "watchFile",
      "unwatchFile",
      "openAsBlob",
      "exists",
    ];
    for (const fnName of expectedCallbacks) {
      expect(typeof F[fnName]).toBe("function");
    }
    for (const name of ["lchmod", "lchmodSync"]) {
      expect(Object.hasOwn(F, name)).toBe(true);
      expect(typeof F[name]).toBe(F.constants.O_SYMLINK === undefined ? "undefined" : "function");
    }
    expect(F.FileReadStream).toBe(F.ReadStream);
    expect(F.FileWriteStream).toBe(F.WriteStream);
    expect(F.promises).toBe(FP);

    for (const pName of ["unlink", "copyFile", "watch", "lchmod", "cp", "glob", "statfs"]) {
      expect(typeof FP[pName]).toBe("function");
    }
  });

  it("unlink, unlinkSync, and fsp.unlink remove files and symlinks and reject directories", async () => {
    const dir = makeTmpDir();
    try {
      const f1 = path.join(dir, "u1.txt");
      const f2 = path.join(dir, "u2.txt");
      const f3 = path.join(dir, "u3.txt");
      fs.writeFileSync(f1, "1");
      fs.writeFileSync(f2, "2");
      fs.writeFileSync(f3, "3");

      await call((cb) => F.unlink(f1, cb));
      expect(fs.existsSync(f1)).toBe(false);

      F.unlinkSync(f2);
      expect(fs.existsSync(f2)).toBe(false);

      await FP.unlink(f3);
      expect(fs.existsSync(f3)).toBe(false);

      // Unlinking a symlink removes the link without modifying target
      const target = path.join(dir, "target.txt");
      const link = path.join(dir, "sym.txt");
      fs.writeFileSync(target, "keep");
      fs.symlinkSync(target, link);
      await FP.unlink(link);
      expect(fs.existsSync(target)).toBe(true);

      // Unlinking a directory fails with EPERM / EISDIR
      const sub = path.join(dir, "subdir");
      fs.mkdirSync(sub);
      let err: any;
      try {
        F.unlinkSync(sub);
      } catch (e) {
        err = e;
      }
      expect(["EPERM", "EISDIR"]).toContain(err?.code);
      expect(err?.syscall).toBe("unlink");
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("chmod callback and lchmod / lchmodSync / fsp.lchmod work cleanly", async () => {
    if (os.platform() === "win32") return;
    const dir = makeTmpDir();
    try {
      const file = path.join(dir, "chmod.txt");
      fs.writeFileSync(file, "x");
      await call((cb) => F.chmod(file, 0o600, cb));
      expect(fs.statSync(file).mode & 0o777).toBe(0o600);

      const fd = fs.openSync(file, "r+");
      try {
        F.fchmodSync(fd, "640");
        expect(fs.fstatSync(fd).mode & 0o777).toBe(0o640);
        expect(() => F.fchmodSync(fd, -1)).toThrow();
        expect(() => F.chmodSync(file, 1.5)).toThrow();
        expect(() => F.chmod(file, "78", () => {})).toThrow();
        expect(fs.fstatSync(fd).mode & 0o777).toBe(0o640);
      } finally {
        fs.closeSync(fd);
      }
      const fh = await fsp.open(file, "r");
      try {
        await fh.chmod("600");
        expect((await fh.stat()).mode & 0o777).toBe(0o600);
      } finally {
        await fh.close();
      }

      const sym = path.join(dir, "chmod-sym.txt");
      fs.symlinkSync(file, sym);
      if (os.platform() === "darwin") {
        await call((cb) => F.lchmod(sym, 0o700, cb));
        expect(fs.lstatSync(sym).mode & 0o777).toBe(0o700);
        F.lchmodSync(sym, 0o644);
        expect(fs.lstatSync(sym).mode & 0o777).toBe(0o644);
        await FP.lchmod(sym, 0o600);
        expect(fs.lstatSync(sym).mode & 0o777).toBe(0o600);
      } else {
        await expect(FP.lchmod(sym, 0o700)).rejects.toMatchObject({ code: "ERR_METHOD_NOT_IMPLEMENTED" });
        expect(fs.statSync(file).mode & 0o777).toBe(0o600);
      }
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("keeps both paths on failed filesystem operations and names the failing syscall", async () => {
    const dir = makeTmpDir();
    try {
      const src = path.join(dir, "missing");
      const dest = path.join(dir, "absent", "file");
      for (const op of ["link", "rename", "copyFile"] as const) {
        const syscall = op.toLowerCase();
        const fields = { code: "ENOENT", syscall, path: src, dest,
          message: "ENOENT: no such file or directory, " + syscall + " '" + src + "' -> '" + dest + "'" };
        assert.throws(() => F[op + "Sync"](src, dest), fields);
        await assert.rejects(FP[op](src, dest), fields);
      }
      assert.throws(() => F.access(src, 0), { code: "ERR_INVALID_ARG_TYPE" });
      await assert.rejects(fsp.rm(src), { code: "ENOENT", syscall: "lstat", path: src });
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("preserves access modes and synchronous append aliases across file APIs", async () => {
    const dir = makeTmpDir();
    try {
      const file = path.join(dir, "flags");
      fs.writeFileSync(file, "a");
      fs.writeFileSync(file, "b", { flag: "sa" });
      const handle = await fsp.open(file, "sa+");
      try {
        await handle.write("c");
      } finally {
        await handle.close();
      }
      if (process.platform !== "win32") {
        const fd = fs.openSync(file, fs.constants.O_RDONLY | fs.constants.O_APPEND);
        try {
          assert.throws(() => fs.writeSync(fd, "wrong"), { code: "EBADF" });
        } finally {
          fs.closeSync(fd);
        }
      }
      assert.throws(() => F.openSync(file, true), { code: "ERR_INVALID_ARG_VALUE" });
      assert.equal(fs.readFileSync(file, "utf8"), "abc");
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("copyFile, copyFileSync, and fsp.copyFile support flags and error metadata", async () => {
    const dir = makeTmpDir();
    try {
      const src = path.join(dir, "src.txt");
      const dst = path.join(dir, "dst.txt");
      fs.writeFileSync(src, "copy-payload");
      for (const [mode, code] of [["r", "ERR_INVALID_ARG_TYPE"], [8, "ERR_OUT_OF_RANGE"]] as const) {
        assert.throws(() => F.copyFile(src, dst, mode, () => assert.fail()), { code });
        assert.equal(fs.existsSync(dst), false);
      }

      F.copyFileSync(src, dst);
      expect(fs.readFileSync(dst, "utf8")).toBe("copy-payload");

      let exclErr: any;
      try {
        F.copyFileSync(src, dst, fs.constants.COPYFILE_EXCL);
      } catch (e) {
        exclErr = e;
      }
      expect(exclErr?.code).toBe("EEXIST");
      expect(exclErr?.dest).toBe(dst);

      await expect(FP.copyFile(src, dst, fs.constants.COPYFILE_EXCL)).rejects.toMatchObject({
        code: "EEXIST",
      });
      if (process.platform === "darwin") {
        fs.writeFileSync(dst, "original");
        await expect(FP.copyFile(src, dst, fs.constants.COPYFILE_FICLONE_FORCE)).rejects.toMatchObject({
          code: "ENOSYS",
        });
        expect(fs.readFileSync(dst, "utf8")).toBe("original");
      }

      const dst2 = path.join(dir, "dst2.txt");
      await call((cb) => F.copyFile(src, dst2, cb));
      expect(fs.readFileSync(dst2, "utf8")).toBe("copy-payload");

      expect(() => F.copyFileSync(src, dst, 999)).toThrow();
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("checks identity and directory conflicts before changing any file", async () => {
    const dir = makeTmpDir();
    try {
      const file = path.join(dir, "data");
      const alias = path.join(dir, "alias");
      const folder = path.join(dir, "folder");
      const child = path.join(folder, "child");
      fs.writeFileSync(file, "source");
      fs.linkSync(file, alias);
      fs.mkdirSync(folder);
      fs.writeFileSync(child, "keep");
      for (const sync of [true, false]) {
        const copyFile = sync ? F.copyFileSync : FP.copyFile;
        const cp = async (a: string, b: string) =>
          (sync ? F.cpSync : FP.cp)(a, b, { recursive: true });
        await copyFile(file, file);
        await copyFile(file, alias);
        await copyFile(file, file, fs.constants.COPYFILE_FICLONE);
        await expect(cp(file, alias)).rejects.toMatchObject({ code: "ERR_FS_CP_EINVAL" });
        await expect(cp(folder, path.join(folder, "new", "sub"))).rejects.toMatchObject({
          code: "ERR_FS_CP_EINVAL",
        });
        await expect(cp(folder, file)).rejects.toMatchObject({ code: "ERR_FS_CP_DIR_TO_NON_DIR" });
        await expect(cp(file, folder)).rejects.toMatchObject({ code: "ERR_FS_CP_NON_DIR_TO_DIR" });
        if (process.platform !== "win32") {
          const symlink = path.join(dir, "link-" + sync);
          fs.symlinkSync(file, symlink);
          await copyFile(file, symlink);
          await expect(cp(symlink, folder)).rejects.toMatchObject({ code: "ERR_FS_CP_NON_DIR_TO_DIR" });
          const follow = async (dest: string) => (sync ? F.cpSync : FP.cp)(file, dest, { dereference: true });
          await expect(follow(symlink)).rejects.toMatchObject({ code: "ERR_FS_CP_EINVAL" });
          expect(fs.lstatSync(symlink).isSymbolicLink()).toBe(true);
          const dirLink = path.join(dir, "folder-link-" + sync);
          const second = dirLink + "-2";
          fs.symlinkSync(folder, dirLink);
          fs.symlinkSync(folder, second);
          await expect(follow(dirLink)).rejects.toMatchObject({ code: "ERR_FS_CP_NON_DIR_TO_DIR" });
          await expect(cp(dirLink, second)).rejects.toMatchObject({ code: "ERR_FS_CP_EINVAL" });
          expect(fs.readlinkSync(dirLink)).toBe(folder);
          expect(fs.readlinkSync(second)).toBe(folder);
        }
        expect(fs.readFileSync(file, "utf8")).toBe("source");
        expect(fs.readFileSync(alias, "utf8")).toBe("source");
        expect(fs.lstatSync(folder).isDirectory()).toBe(true);
        expect(fs.readdirSync(folder)).toEqual(["child"]);
        expect(fs.readFileSync(child, "utf8")).toBe("keep");
      }
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("cp replaces only the requested name when the destination has other hard links", async () => {
    const dir = makeTmpDir();
    try {
      const source = path.join(dir, "source");
      const original = path.join(dir, "original");
      fs.writeFileSync(source, "new");
      fs.writeFileSync(original, "keep");
      for (const sync of [true, false]) {
        const target = path.join(dir, "target-" + sync);
        fs.linkSync(original, target);
        const cp = async (mode: number) => (sync ? F.cpSync : FP.cp)(source, target, { mode });
        await expect(cp(999)).rejects.toMatchObject({ code: "ERR_OUT_OF_RANGE" });
        expect(fs.readFileSync(target, "utf8")).toBe("keep");
        await cp(0);
        expect(fs.readFileSync(target, "utf8")).toBe("new");
        expect(fs.readFileSync(original, "utf8")).toBe("keep");
      }
      expect(fs.readdirSync(dir).sort()).toEqual(["original", "source", "target-false", "target-true"]);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("validates flush before opening files and uses Buffer string encoding", async () => {
    const dir = makeTmpDir();
    try {
      const file = path.join(dir, "data");
      fs.writeFileSync(file, "keep");
      const bad = { flush: "yes" };
      expect(() => F.writeFileSync(file, "x", bad)).toThrow();
      expect(() => F.createWriteStream(file, bad)).toThrow();
      await expect(FP.writeFile(file, "x", bad)).rejects.toMatchObject({ code: "ERR_INVALID_ARG_TYPE" });
      await expect(FP.appendFile(file, "x", bad)).rejects.toMatchObject({ code: "ERR_INVALID_ARG_TYPE" });
      expect(fs.readFileSync(file, "utf8")).toBe("keep");
      for (const encoding of ["ascii", "latin1", "utf16le"] as const) {
        const text = "Aé😀";
        F.writeFileSync(file, text, { encoding, flush: true });
        await FP.appendFile(file, text, { encoding, flush: true });
        expect(fs.readFileSync(file)).toEqual(Buffer.from(text + text, encoding));
      }
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("cp and cpSync support filter, errorOnExist, preserveTimestamps, and symlinks", async () => {
    const dir = makeTmpDir();
    try {
      const src = path.join(dir, "src");
      const dstSync = path.join(dir, "dst-sync");
      const dstAsync = path.join(dir, "dst-async");
      fs.mkdirSync(path.join(src, "sub"), { recursive: true });
      fs.writeFileSync(path.join(src, "keep.txt"), "keep");
      fs.writeFileSync(path.join(src, "skip.txt"), "skip");
      fs.writeFileSync(path.join(src, "sub", "nested.txt"), "nested");
      fs.utimesSync(path.join(src, "keep.txt"), 1_500_000, 1_500_000);

      F.cpSync(src, dstSync, {
        recursive: true,
        preserveTimestamps: true,
        filter: (s: string) => !s.endsWith("skip.txt"),
      });
      expect(fs.existsSync(path.join(dstSync, "keep.txt"))).toBe(true);
      expect(fs.existsSync(path.join(dstSync, "skip.txt"))).toBe(false);
      expect(fs.readFileSync(path.join(dstSync, "sub", "nested.txt"), "utf8")).toBe("nested");
      expect(Math.round(fs.statSync(path.join(dstSync, "keep.txt")).mtimeMs / 1000)).toBe(1_500_000);

      // Async filter in cpSync throws ERR_INVALID_RETURN_VALUE
      expect(() =>
        F.cpSync(path.join(src, "keep.txt"), path.join(dir, "bad.txt"), {
          filter: async () => true,
        })
      ).toThrow();

      // errorOnExist when force:false throws ERR_FS_CP_EEXIST
      let existErr: any;
      try {
        F.cpSync(path.join(src, "keep.txt"), path.join(dstSync, "keep.txt"), {
          force: false,
          errorOnExist: true,
        });
      } catch (e) {
        existErr = e;
      }
      expect(existErr?.code).toBe("ERR_FS_CP_EEXIST");

      // Async fsp.cp + callback fs.cp with async filter
      await FP.cp(src, dstAsync, {
        recursive: true,
        filter: async (s: string) => !s.endsWith("skip.txt"),
      });
      expect(fs.existsSync(path.join(dstAsync, "keep.txt"))).toBe(true);
      expect(fs.existsSync(path.join(dstAsync, "skip.txt"))).toBe(false);

      const dstCb = path.join(dir, "dst-cb");
      await call((cb) => F.cp(path.join(src, "keep.txt"), dstCb, cb));
      expect(fs.readFileSync(dstCb, "utf8")).toBe("keep");
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("glob, globSync, and fsp.glob support pattern arrays, exclude, and withFileTypes", async () => {
    const dir = makeTmpDir();
    try {
      fs.mkdirSync(path.join(dir, "src"), { recursive: true });
      fs.mkdirSync(path.join(dir, "skipdir"), { recursive: true });
      fs.writeFileSync(path.join(dir, "a.ts"), "");
      fs.writeFileSync(path.join(dir, "b.md"), "");
      fs.writeFileSync(path.join(dir, "src", "c.ts"), "");
      fs.writeFileSync(path.join(dir, "skipdir", "d.ts"), "");

      const syncRes = F.globSync(["**/*.ts", "*.md"], {
        cwd: dir,
        exclude: ["skipdir/**"],
      });
      expect(syncRes.sort()).toEqual(["a.ts", "b.md", "src/c.ts"]);

      const fnExcluded = F.globSync("**/*.ts", {
        cwd: dir,
        exclude: (p: string) => p === "skipdir",
      });
      expect(fnExcluded.sort()).toEqual(["a.ts", "src/c.ts"]);

      const dirents = F.globSync("src/*.ts", { cwd: dir, withFileTypes: true });
      expect(dirents.length).toBe(1);
      expect(dirents[0]).toBeInstanceOf(fs.Dirent);
      expect(dirents[0].name).toBe("c.ts");
      expect(dirents[0].parentPath).toBe(path.join(dir, "src"));

      const [cbRes] = await call<any>((cb) => F.glob("*.md", { cwd: dir }, cb));
      expect(cbRes).toEqual(["b.md"]);

      const asyncItems: string[] = [];
      for await (const item of FP.glob(["**/*.ts"], { cwd: dir, exclude: ["skipdir/**"] })) {
        asyncItems.push(item);
      }
      expect(asyncItems.sort()).toEqual(["a.ts", "src/c.ts"]);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("opendir, opendirSync, Dir.readSync, and statfs / statfsSync work properly", async () => {
    const dir = makeTmpDir();
    try {
      fs.writeFileSync(path.join(dir, "one.txt"), "1");
      fs.writeFileSync(path.join(dir, "two.txt"), "2");

      const dSync = F.opendirSync(dir);
      expect(dSync).toBeInstanceOf(fs.Dir);
      const seen: string[] = [];
      for (;;) {
        const entry = dSync.readSync();
        if (entry === null) break;
        expect(entry).toBeInstanceOf(fs.Dirent);
        seen.push(entry.name);
      }
      expect(seen.sort()).toEqual(["one.txt", "two.txt"]);
      dSync.closeSync();
      expect(() => dSync.readSync()).toThrow();

      const [dCb] = await call<any>((cb) => F.opendir(dir, cb));
      const [firstEntry] = await call<any>((cb) => dCb.read(cb));
      expect(firstEntry).toBeInstanceOf(fs.Dirent);
      await dCb.close();

      const sfsSync = F.statfsSync(dir);
      expect(typeof sfsSync.bsize).toBe("number");
      expect(sfsSync.bsize).toBeGreaterThan(0);

      const sfsBig = F.statfsSync(dir, { bigint: true });
      expect(typeof sfsBig.bsize).toBe("bigint");
      expect(typeof sfsBig.blocks).toBe("bigint");

      const [sfsCb] = await call<any>((cb) => F.statfs(dir, { bigint: true }, cb));
      expect(typeof sfsCb.bsize).toBe("bigint");
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("FileHandle supports position: -1, utimes, stat({ bigint }), readv/writev, appendFile, and streams", async () => {
    const dir = makeTmpDir();
    try {
      const file = path.join(dir, "fh.txt");
      fs.writeFileSync(file, "0123456789");

      const fh: any = await fsp.open(file, "r+");
      try {
        const a = Buffer.alloc(3);
        await fh.read(a, 0, 3, -1);
        const b = Buffer.alloc(6);
        // Also verifies partial buffer writes at offset > 0 do not clobber/panic
        const r2 = await fh.read(b, 2, 3, -1);
        expect(a.toString()).toBe("012");
        expect(r2.bytesRead).toBe(3);
        expect(b.subarray(2, 5).toString()).toBe("345");

        const sb = await fh.stat({ bigint: true });
        expect(typeof sb.size).toBe("bigint");
        expect(sb.size).toBe(10n);

        await fh.utimes(1_200_000, 1_200_000);
        expect(Math.round((await fh.stat()).mtimeMs / 1000)).toBe(1_200_000);

        await fh.write(Buffer.from("_XY_"), 1, 2, 0);
        expect(fs.readFileSync(file, "utf8")).toBe("XY23456789");

        const rv1 = Buffer.alloc(2);
        const rv2 = Buffer.alloc(2);
        const rvr = await fh.readv([rv1, rv2], 2);
        expect(rvr.bytesRead).toBe(4);
        expect([rv1.toString(), rv2.toString()]).toEqual(["23", "45"]);

        await fh.appendFile("+END");
        // Positional I/O leaves the cursor at 6. A handle opened with
        // r+ has no O_APPEND flag, so appendFile overwrites the last 4 bytes.
        expect(fs.readFileSync(file, "utf8")).toBe("XY2345+END");
      } finally {
        await fh.close();
      }
      expect(() => fs.fstatSync(fh.fd)).toThrow();

      // FileHandle.createReadStream / createWriteStream
      const streamFile = path.join(dir, "fh-stream.txt");
      const wfh: any = await fsp.open(streamFile, "w");
      await new Promise<void>((resolve, reject) => {
        const ws = wfh.createWriteStream();
        ws.on("close", resolve);
        ws.on("error", reject);
        ws.end("fh-stream-data");
      });
      const rfh: any = await fsp.open(streamFile, "r");
      let collected = "";
      for await (const chunk of rfh.createReadStream({ encoding: "utf8" })) {
        collected += chunk;
      }
      expect(collected).toBe("fh-stream-data");
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("checks file-backed Blob slices, composed parts and successive stream pulls", async () => {
    const dir = makeTmpDir();
    const target = path.join(dir, "blob.bin");
    try {
      fs.writeFileSync(target, "abc" + "x".repeat(256 * 1024));
      const blob = await F.openAsBlob(target);
      const slice = blob.slice(0, 5).slice(1, -1);
      const combined = new Blob(["(", slice, ")"]);
      expect(await combined.text()).toBe("(bcx)");
      expect(() => structuredClone(combined)).toThrow(/File-backed/);
      const reader = blob.stream().getReader();
      expect((await reader.read()).done).toBe(false);
      fs.writeFileSync(target, "updated");
      const failures = await Promise.all([reader.read(), combined.text(), slice.arrayBuffer()]
        .map(p => p.then(() => null, (err: Error) => err.name)));
      expect(failures).toEqual(["NotReadableError", "NotReadableError", "NotReadableError"]);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("watchFile / unwatchFile and fsp.watch and openAsBlob and exists work", async () => {
    const dir = makeTmpDir();
    const target = path.join(dir, "watched.txt");
    fs.writeFileSync(target, "v1");
    try {
      // fs.exists
      expect(await new Promise((r) => F.exists(target, r))).toBe(true);
      expect(await new Promise((r) => F.exists(path.join(dir, "missing"), r))).toBe(false);

      // fs.openAsBlob
      const blob = await F.openAsBlob(target, { type: "text/plain" });
      expect(blob).toBeInstanceOf(Blob);
      expect(blob.type).toBe("text/plain");
      expect(blob.size).toBe(2);
      expect(await blob.text()).toBe("v1");

      // fs.watchFile & fs.unwatchFile
      let detected: any = null;
      const watcher = F.watchFile(target, { interval: 30, persistent: false, bigint: true }, (curr: any, prev: any) => {
        detected = { currSize: curr.size, prevSize: prev.size };
      });
      expect(typeof watcher.ref).toBe("function");
      expect(typeof watcher.unref).toBe("function");
      await new Promise((r) => setTimeout(r, 40));
      fs.writeFileSync(target, "v1-updated");
      const deadline = Date.now() + 2000;
      while (!detected && Date.now() < deadline) {
        await new Promise((r) => setTimeout(r, 30));
      }
      F.unwatchFile(target);
      expect(detected).not.toBeNull();
      expect(typeof detected.currSize).toBe("bigint");
      expect(detected.currSize).toBe(10n);

      // fs/promises.watch + AbortController
      const ac = new AbortController();
      const it = FP.watch(dir, { signal: ac.signal })[Symbol.asyncIterator]();
      setTimeout(() => fs.writeFileSync(target, "v2"), 30);
      const ev = await it.next();
      expect(ev.done).toBe(false);
      expect(typeof ev.value.eventType).toBe("string");
      ac.abort();
      await expect(it.next()).rejects.toMatchObject({ name: "AbortError", code: "ABORT_ERR" });
    } finally {
      F.unwatchFile(target);
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });

  it("chmod and chmodSync report ENOENT error codes for missing files", async () => {
    const dir = makeTmpDir();
    const missing = path.join(dir, "missing.db-shm");
    try {
      await expect(FP.chmod(missing, 0o600)).rejects.toMatchObject({
        code: "ENOENT",
        syscall: "chmod",
      });
      let syncErr: any;
      try {
        fs.chmodSync(missing, 0o600);
      } catch (e) {
        syncErr = e;
      }
      expect(syncErr?.code).toBe("ENOENT");
      expect(syncErr?.syscall).toBe("chmod");
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  });
});

it("rejects forged FileHandle deserializers without handing off the file", async () => {
  const { MessageChannel } = await import("node:worker_threads");
  const { once } = await import("node:events");
  const { port1, port2 } = new MessageChannel();
  const dir = makeTmpDir();
  const file = await fsp.open(path.join(dir, "owned"), "w+");
  try {
    const key = Object.getOwnPropertySymbols(Object.getPrototypeOf(file))
      .find(symbol => symbol.description === "messaging_transfer_symbol")!;
    let calls = 0;
    (file as any)[key] = () => {
      calls++;
      return { data: "ignored", deserializeInfo: "net:Socket" };
    };
    const failure = once(port2, "messageerror");
    port1.postMessage([file, file], [file]);
    const [error] = await failure;
    expect(error.message).toBe("Unknown deserialize spec net:Socket");
    expect(calls).toBe(1);
    expect(() => structuredClone(file, { transfer: [file as any] })).toThrow("Unknown deserialize spec");
    expect((await file.write("ok")).bytesWritten).toBe(2);
  } finally {
    port1.close();
    port2.close();
    await file.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
