import defaultImport from "node:path";
import legacyImport from "path";

import path from "node:path";
import { platform } from "node:os";
const IS_WINDOWS = platform() === "win32";

it("node:path should be the same as path", () => {
  expect(defaultImport).toStrictEqual(legacyImport);
});

const {
  basename,
  dirname,
  extname,
  format,
  parse,
  join,
  resolve,
  normalize,
  isAbsolute,
  relative,
} = defaultImport;

const normalizeSeparator = (string: string) => {
  return string.replaceAll("\\", path.sep).replaceAll("/", path.sep);
};

//relative depends on cwd if any argument is relative
const calculateRelativeDepth = (from: string, to: string) => {
  const fromParts = path.resolve(from).split(path.sep);
  const toParts = path.resolve(to).split(path.sep);

  //find the first index where the paths differ
  let i = 0;
  while (
    i < fromParts.length &&
    i < toParts.length &&
    fromParts[i] === toParts[i]
  ) {
    i++;
  }

  //calculate how many '../' are needed from "from" to reach common base directory
  const upLevels = fromParts.length - i;
  const downPath = toParts.slice(i).join(path.sep);

  //return the correct number of '../' segments followed by the remaining "to" path
  return `${`..${path.sep}`.repeat(upLevels)}${downPath}`;
};

describe("basename", () => {
  it("should return the last portion of a path", () => {
    expect(basename("C:/foo/bar/baz.txt")).toEqual("baz.txt");
    expect(basename("/foo/bar/baz.txt")).toEqual("baz.txt");
    expect(basename("/foo/bar/baz.txt", ".txt")).toEqual("baz");
    expect(basename("/foo/bar/baz/")).toEqual("baz");
    expect(basename("/foo/bar/baz")).toEqual("baz");
    expect(basename("baz.txt")).toEqual("baz.txt");
    expect(basename("/foo/bar/")).toEqual("bar");
    expect(basename("/foo/bar")).toEqual("bar");
    expect(basename("/foo/")).toEqual("foo");
    expect(basename("/foo")).toEqual("foo");
    expect(basename("/")).toEqual("");
    expect(basename("")).toEqual("");
  });
});

describe("dirname", () => {
  it("should return the directory path of a given path", () => {
    // dirname preserves the separator style from the input
    expect(dirname("/foo/bar/baz.txt")).toEqual("/foo/bar");
    expect(dirname("/foo/bar/baz/")).toEqual("/foo/bar");
    expect(dirname("/foo/bar/baz")).toEqual("/foo/bar");
    expect(dirname("/foo/bar/")).toEqual("/foo");
    expect(dirname("/foo/bar")).toEqual("/foo");
    expect(dirname("/foo/")).toEqual("/");
    expect(dirname("/foo")).toEqual("/");
    expect(dirname("/")).toEqual("/");
    expect(dirname("baz.txt")).toEqual(".");
    expect(dirname("")).toEqual(".");
    if (IS_WINDOWS) {
      expect(dirname("C:\\foo\\bar\\baz.txt")).toEqual("C:\\foo\\bar");
      expect(dirname("C:\\foo\\bar")).toEqual("C:\\foo");
      expect(dirname("C:\\foo")).toEqual("C:\\");
      expect(dirname("C:\\")).toEqual("C:\\");
    }
  });
});

describe("extname", () => {
  it("should return the extension of a given path", () => {
    expect(extname("/foo/bar/baz.txt")).toEqual(".txt");
    expect(extname("/foo/bar/baz.tar.gz")).toEqual(".gz");
    expect(extname("/foo/bar/baz.")).toEqual(".");
    expect(extname("/foo/bar/baz")).toEqual("");
    expect(extname("baz.txt")).toEqual(".txt");
    expect(extname("baz.tar.gz")).toEqual(".gz");
    expect(extname("baz.")).toEqual(".");
    expect(extname("baz")).toEqual("");
    expect(extname(".baz")).toEqual("");
    expect(extname("")).toEqual("");
  });
});

describe("format", () => {
  it("should return a path string from an object", () => {
    const pathObj1 = {
      root: path.sep,
      dir: normalizeSeparator("/foo/bar"),
      base: "baz.txt",
      ext: ".txt",
      name: "baz",
    };
    const pathObj2 = {
      dir: normalizeSeparator("/foo/bar"),
      base: "baz.txt",
    };
    const pathObj3 = {
      root: path.sep,
      base: "baz.txt",
    };
    const pathObj4 = {
      name: "baz",
    };
    expect(format(pathObj1)).toEqual(normalizeSeparator("/foo/bar/baz.txt"));
    expect(format(pathObj2)).toEqual(normalizeSeparator("/foo/bar/baz.txt"));
    expect(format(pathObj3)).toEqual(normalizeSeparator("/baz.txt"));
    expect(format(pathObj4)).toEqual(normalizeSeparator("baz"));
  });
});

describe("parse", () => {
  it("should return an object from a path string", () => {
    const pathStr1 = normalizeSeparator("/foo/bar/baz.txt");
    const pathStr2 = normalizeSeparator("/foo/bar/baz/");
    const pathStr3 = normalizeSeparator("baz.txt");
    const pathStr4 = normalizeSeparator("/foo/bar/baz.tar.gz");

    const pathObj1 = {
      root: path.sep,
      dir: normalizeSeparator("/foo/bar"),
      base: "baz.txt",
      ext: ".txt",
      name: "baz",
    };
    const pathObj2 = {
      root: path.sep,
      dir: normalizeSeparator("/foo/bar"),
      base: "baz",
      ext: "",
      name: "baz",
    };
    const pathObj3 = {
      root: "",
      dir: "",
      base: "baz.txt",
      ext: ".txt",
      name: "baz",
    };
    const pathObj4 = {
      root: path.sep,
      dir: normalizeSeparator("/foo/bar"),
      base: "baz.tar.gz",
      ext: ".gz",
      name: "baz.tar",
    };
    expect(parse(pathStr1)).toStrictEqual(pathObj1);
    expect(parse(pathStr2)).toStrictEqual(pathObj2);
    expect(parse(pathStr3)).toStrictEqual(pathObj3);
    expect(parse(pathStr4)).toStrictEqual(pathObj4);
  });
});

describe("join", () => {
  it("should concatenate path segments and normalize the resulting path", () => {
    expect(join("/foo", "bar", "baz/asdf", "quux", "..")).toEqual(
      normalizeSeparator("/foo/bar/baz/asdf")
    );
    expect(join("/foo", "bar", "baz", "/asdf", "quux")).toEqual(
      normalizeSeparator("/foo/bar/baz/asdf/quux")
    );
    expect(join("/", "foo", "bar", "baz", "../asdf", "quux")).toEqual(
      normalizeSeparator("/foo/bar/asdf/quux")
    );
  });
});

describe("resolve", () => {
  it("retains the filesystem root after walking past cwd and discards previous absolute paths", () => {
    const root = path.parse(process.cwd()).root;
    expect(resolve("../".repeat(256), "file")).toBe(join(root, "file"));
    expect(resolve("old", root, "..", "file")).toBe(join(root, "file"));
  });

  it("should resolve a sequence of paths and return an absolute path", () => {
    // On Windows, paths starting with "/" are relative to the current drive
    // So resolve("/foo/bar") returns "D:\foo\bar" if current drive is D:
    const drivePrefix = IS_WINDOWS ? process.cwd().slice(0, 2) : "";

    expect(resolve("/foo/bar", "./baz")).toEqual(
      drivePrefix + normalizeSeparator("/foo/bar/baz")
    );
    expect(resolve("/foo/bar", "/tmp/file/")).toEqual(
      drivePrefix + normalizeSeparator("/tmp/file")
    );

    expect(resolve("wwwroot", "static_files/png/", "../gif/image.gif")).toEqual(
      join(process.cwd(), "wwwroot", "static_files", "gif", "image.gif")
    );
  });
});

describe("normalize", () => {
  it("should normalize a path string", () => {
    expect(normalize("/foo/bar//baz/asdf/quux/..")).toEqual(
      normalizeSeparator("/foo/bar/baz/asdf")
    );
    expect(normalize("foo/bar//baz/asdf/quux/..")).toEqual(
      normalizeSeparator("foo/bar/baz/asdf")
    );
    expect(normalize("foo/bar/../baz/asdf")).toEqual(
      normalizeSeparator("foo/baz/asdf")
    );
  });
});

describe("isAbsolute", () => {
  it("should determine if a path is absolute", () => {
    if (IS_WINDOWS) {
      expect(isAbsolute("C:\\foo\\bar\\baz")).toEqual(true);
      expect(isAbsolute("\\\\server\\share")).toEqual(true); // UNC path
      expect(isAbsolute("\\foo\\bar\\baz")).toEqual(true); // Root-relative path is absolute on Windows
      expect(isAbsolute("foo\\bar\\baz")).toEqual(false);
      expect(isAbsolute("C:\\")).toEqual(true);
      expect(isAbsolute(".")).toEqual(false);
    } else {
      expect(isAbsolute("/foo/bar/baz")).toEqual(true);
      expect(isAbsolute("////foo/bar/baz")).toEqual(true);
      expect(isAbsolute("foo/bar/baz")).toEqual(false);
      expect(isAbsolute("/")).toEqual(true);
      expect(isAbsolute(".")).toEqual(false);
    }
  });
});

describe("relative", () => {
  it("should return the relative path between two absolute directories", () => {
    const from = normalizeSeparator("/Users/test/dir1");
    const to = normalizeSeparator("/Users/test/dir2");
    const result = relative(from, to);
    expect(result).toBe(normalizeSeparator("../dir2"));
  });

  it("should return the relative path between nested absolute directories", () => {
    const from = normalizeSeparator("dir1/subdir1");
    const to = normalizeSeparator("dir2/subdir2");
    const result = relative(from, to);
    expect(result).toBe(normalizeSeparator("../../dir2/subdir2"));
  });

  it("should return '.' for the same absolute directory", () => {
    const from = normalizeSeparator("/Users/test/dir1");
    const to = normalizeSeparator("/Users/test/dir1");
    const result = relative(from, to);
    expect(result).toBe("");
  });

  it("should return the relative path between two non-absolute directories", () => {
    const from = normalizeSeparator("dir1/subdir1");
    const to = normalizeSeparator("dir2/subdir2");
    const result = relative(from, to);
    expect(result).toBe(normalizeSeparator("../../dir2/subdir2"));
  });

  it("should return the relative path with one non-absolute directory", () => {
    if (IS_WINDOWS) {
      const from = "dir1\\subdir1";
      const to = "C:\\Users\\test\\dir2\\subdir2";
      const expected = calculateRelativeDepth(from, to);
      const result = relative(from, to);
      expect(result).toBe(expected);
    } else {
      const from = "dir1/subdir1";
      const to = "/Users/test/dir2/subdir2";
      const expected = calculateRelativeDepth(from, to);
      const result = relative(from, to);
      expect(result).toBe(expected);
    }
  });

  it('should return the relative path when "to" is a non-absolute file', () => {
    const from = normalizeSeparator("dir1");
    const to = normalizeSeparator("dir2/file.txt");

    const expected = calculateRelativeDepth(from, to);
    const result = relative(from, to);

    expect(result).toBe(expected);
  });

  it('should return the relative path when "from" is a non-absolute file', () => {
    const from = normalizeSeparator("dir1/file.txt");
    const to = normalizeSeparator("dir2");

    const expected = calculateRelativeDepth(from, to);
    const result = relative(from, to);

    expect(result).toBe(expected);
  });

  it('should return the relative path when both "from" and "to" are non-absolute files', () => {
    const from = normalizeSeparator("dir1/file1.txt");
    const to = normalizeSeparator("dir2/file2.txt");

    const expected = calculateRelativeDepth(from, to);
    const result = relative(from, to);

    expect(result).toBe(expected);
  });

  it("should return the relative path between non-absolute and absolute paths", () => {
    if (IS_WINDOWS) {
      const from = "dir1";
      const to = "C:\\Users\\test\\dir2\\file.txt";
      const expected = calculateRelativeDepth(from, to);
      const result = relative(from, to);
      expect(result).toBe(expected);
    } else {
      const from = "dir1";
      const to = "/Users/test/dir2/file.txt";
      const expected = calculateRelativeDepth(from, to);
      const result = relative(from, to);
      expect(result).toBe(expected);
    }
  });
});

it("applies the requested path flavor independently of the host OS", () => {
  const win = require("node:path/win32");
  const unix = require("node:path/posix");
  expect(win).toBe(path.win32);
  expect(unix).toBe(path.posix);
  expect(path).toBe(IS_WINDOWS ? win : unix);
  expect(win.basename("C:\\work\\file.txt")).toBe("file.txt");
  expect(win.parse("C:\\work\\.env.local")).toStrictEqual({
    root: "C:\\", dir: "C:\\work", base: ".env.local", name: ".env", ext: ".local",
  });
  expect(win.normalize("//server/share/a/../../file")).toBe("\\\\server\\share\\file");
  expect(win.relative("C:/Work/a", "c:/work/b/doc")).toBe("..\\b\\doc");
  expect(win.isAbsolute("C:")).toBe(false);
  expect(win.normalize("tmp/../C:/dir")).toBe(".\\C:\\dir");
  expect(unix.basename("a\\b.txt")).toBe("a\\b.txt");
  expect(unix.normalize("x/../")).toBe("./");
  expect(unix.join("../foo", "bar/")).toBe("../foo/bar/");
  expect(unix.basename("file.js.txt", ".js")).toBe("file.js.txt");
});

describe("toNamespacedPath and _makeLong", () => {
  it("aliases _makeLong to toNamespacedPath on path, posix, and win32", () => {
    expect(path._makeLong).toBe(path.toNamespacedPath);
    expect(path.posix._makeLong).toBe(path.posix.toNamespacedPath);
    expect(path.win32._makeLong).toBe(path.win32.toNamespacedPath);
  });

  it("returns values unchanged on posix", () => {
    expect(path.posix.toNamespacedPath("")).toBe("");
    expect(path.posix.toNamespacedPath("/a/b")).toBe("/a/b");
    expect(path.posix.toNamespacedPath("foo/bar")).toBe("foo/bar");
    expect(path.posix.toNamespacedPath("C:\\foo\\bar")).toBe("C:\\foo\\bar");
    expect(path.posix.toNamespacedPath(123 as any)).toBe(123);
    expect(path.posix.toNamespacedPath(null as any)).toBeNull();
  });

  it("formats Windows drive and UNC paths cleanly on win32", () => {
    expect(path.win32.toNamespacedPath("")).toBe("");
    expect(path.win32.toNamespacedPath("C:\\")).toBe("\\\\?\\C:\\");
    expect(path.win32.toNamespacedPath("C:/foo/bar/")).toBe("\\\\?\\C:\\foo\\bar");
    expect(path.win32.toNamespacedPath("C:\\foo\\..\\bar")).toBe("\\\\?\\C:\\bar");
    expect(path.win32.toNamespacedPath("\\\\server\\share\\a")).toBe(
      "\\\\?\\UNC\\server\\share\\a"
    );
    expect(path.win32.toNamespacedPath("\\\\server\\share")).toBe(
      "\\\\?\\UNC\\server\\share\\"
    );
    expect(path.win32.toNamespacedPath("\\\\?\\C:\\a")).toBe("\\\\?\\C:\\a");
    expect(path.win32.toNamespacedPath("\\\\.\\pipe\\x")).toBe("\\\\.\\pipe\\x");
    expect(path.win32.toNamespacedPath("/")).toBe("/");
    expect(path.win32.toNamespacedPath(123 as any)).toBe(123);
    expect(path.win32.toNamespacedPath(undefined as any)).toBeUndefined();
  });
});

describe("matchesGlob", () => {
  it("supports wildcards, globstars, character classes, and braces", () => {
    expect(path.posix.matchesGlob("/foo/bar", "/foo/*")).toBe(true);
    expect(path.posix.matchesGlob("/foo/bar/baz", "/foo/*")).toBe(false);
    expect(path.posix.matchesGlob("/foo/bar/baz", "/foo/**")).toBe(true);
    expect(path.posix.matchesGlob("/foo/bar/baz", "/foo/**/baz")).toBe(true);
    expect(path.posix.matchesGlob("/foo/baz", "/foo/**/baz")).toBe(true);
    expect(path.posix.matchesGlob("/foo/bar", "/foo/b?r")).toBe(true);
    expect(path.posix.matchesGlob("foo/a1", "foo/a[0-9]")).toBe(true);
    expect(path.posix.matchesGlob("foo/a1", "foo/a[!0-9]")).toBe(false);
    expect(path.posix.matchesGlob("foo/bar.ts", "foo/*.{js,ts}")).toBe(true);
    expect(path.posix.matchesGlob("foo/qux", "foo/{bar,{baz,qux}}")).toBe(true);
    expect(path.posix.matchesGlob("", "")).toBe(true);
    expect(path.posix.matchesGlob("", "**")).toBe(true);
    expect(path.posix.matchesGlob("", "*")).toBe(false);
  });

  it("enforces dotfile, trailing-slash, and extglob semantics matching Node.js", () => {
    expect(path.posix.matchesGlob(".hidden", "*")).toBe(false);
    expect(path.posix.matchesGlob(".hidden", ".*")).toBe(true);
    expect(path.posix.matchesGlob(".js", "*.js")).toBe(false);
    expect(path.posix.matchesGlob("a/.b/c", "**/c")).toBe(false);
    expect(path.posix.matchesGlob("a/.b/c", "**/.b/c")).toBe(true);
    expect(path.posix.matchesGlob("foo/.a", "foo/[.]a")).toBe(true);
    expect(path.posix.matchesGlob("foo/.a", "foo/[!b]a")).toBe(false);
    expect(path.posix.matchesGlob("foo/.a", "foo/!(c)")).toBe(false);
    expect(path.posix.matchesGlob("foo.js", "@(foo|bar).js")).toBe(true);
    expect(path.posix.matchesGlob("baz.js", "!(foo|bar).js")).toBe(true);
    expect(path.posix.matchesGlob("foo.js", "!(foo|bar).js")).toBe(false);
    expect(path.posix.matchesGlob("aaa", "+(a)")).toBe(true);
    expect(path.posix.matchesGlob("", "*(a)")).toBe(true);
    expect(path.posix.matchesGlob("a", "?(a)")).toBe(true);
    expect(path.posix.matchesGlob("a/b", "a/b/")).toBe(false);
    expect(path.posix.matchesGlob("a/b/", "a/b")).toBe(true);
    expect(path.win32.matchesGlob("C:\\foo\\bar.js", "C:/foo/*.js")).toBe(true);
    expect(path.win32.matchesGlob("C:/foo/bar.js", "C:\\foo\\*.js")).toBe(true);
    expect(path.win32.matchesGlob("FOO/bar", "foo/bar")).toBe(false);
  });

  it("throws ERR_INVALID_ARG_TYPE for non-string arguments", () => {
    for (const bad of [123, null, undefined, {}]) {
      let err1: any;
      try {
        path.matchesGlob(bad as any, "*");
      } catch (e) {
        err1 = e;
      }
      expect(err1).toBeInstanceOf(TypeError);
      expect(err1.code).toBe("ERR_INVALID_ARG_TYPE");

      let err2: any;
      try {
        path.matchesGlob("a", bad as any);
      } catch (e) {
        err2 = e;
      }
      expect(err2).toBeInstanceOf(TypeError);
      expect(err2.code).toBe("ERR_INVALID_ARG_TYPE");
    }
  });
});

describe("named ESM exports for path constants", () => {
  it("exports sep and delimiter as named ESM bindings", async () => {
    const mod = await import("node:path");
    expect(mod.sep).toBe(path.sep);
    expect(mod.delimiter).toBe(path.delimiter);
    expect(mod.posix.sep).toBe("/");
    expect(mod.posix.delimiter).toBe(":");
    expect(mod.win32.sep).toBe("\\");
    expect(mod.win32.delimiter).toBe(";");
  });
});
