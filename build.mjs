import * as esbuild from "esbuild";
import { applyPatch, parsePatch } from "diff";
import fs from "node:fs/promises";
import path from "node:path";

process.env.NODE_PATH = ".";

const SRC_DIR = path.join("lexe_core", "src", "modules", "js");
const TESTS_DIR = "tests";
const TESTS_SUB_DIR = process.env.TEST_SUB_DIR || "unit";
const OUT_DIR = "bundle/js";
const MINIFY_JS = process.env.JS_MINIFY !== "0";
const ENTRYPOINTS = [
  "_http_agent",
  "cluster",
  "@lexe/cluster-worker",
  "domain",
  "punycode",
  "stream",
  "stream/consumers",
  "stream/promises",
  "readline",
  "readline/promises",
  "repl",
  "worker_threads",
  "http2",
  "test",
  "test/reporters",
  "@lexe/test/index",
  "@lexe/test/worker",
];

async function readFilesRecursive(dir, filePredicate) {
  const dirents = await fs.readdir(dir, { withFileTypes: true });
  const files = await Promise.all(
    dirents.map((dirent) => {
      const filePath = path.join(dir, dirent.name);

      if (dirent.isDirectory()) {
        return readFilesRecursive(filePath, filePredicate);
      }
      return filePredicate(filePath) ? filePath : [];
    })
  );
  return Array.prototype.concat(...files);
}

const TEST_FILES = await readFilesRecursive(
  path.join(TESTS_DIR, TESTS_SUB_DIR),
  (filePath) =>
    filePath.endsWith(".test.ts") ||
    filePath.endsWith(".test.lexe.ts") ||
    filePath.endsWith(".spec.ts") ||
    filePath.endsWith(".any.js")
);

const ES_BUILD_OPTIONS = {
  splitting: MINIFY_JS,
  minify: MINIFY_JS,
  sourcemap: false,
  target: "es2023",
  outdir: OUT_DIR,
  bundle: true,
  logLevel: "info",
  platform: "browser",
  format: "esm",
  external: [
    "assert",
    "node:assert",
    "async_hooks",
    "node:async_hooks",
    "buffer",
    "node:buffer",
    "child_process",
    "node:child_process",
    "cluster",
    "node:cluster",
    "domain",
    "node:domain",
    "punycode",
    "node:punycode",
    "console",
    "node:console",
    "crypto",
    "node:crypto",
    "dgram",
    "node:dgram",
    "dns",
    "node:dns",
    "events",
    "node:events",
    "fs",
    "node:fs",
    "module",
    "node:module",
    "net",
    "node:net",
    "os",
    "node:os",
    "path",
    "node:path",
    "path/posix",
    "node:path/posix",
    "path/win32",
    "node:path/win32",
    "perf_hooks",
    "node:perf_hooks",
    "process",
    "node:process",
    "stream",
    "node:stream",
    "stream/consumers",
    "node:stream/consumers",
    "stream/promises",
    "node:stream/promises",
    "stream/web",
    "node:stream/web",
    "readline",
    "node:readline",
    "readline/promises",
    "node:readline/promises",
    "repl",
    "node:repl",
    "sqlite",
    "node:sqlite",
    "node:sea",
    "node:ffi",
    "worker_threads",
    "node:worker_threads",
    "http2",
    "node:http2",
    "test",
    "node:test",
    "node:test/reporters",
    "querystring",
    "node:querystring",
    "diagnostics_channel",
    "node:diagnostics_channel",
    "string_decoder",
    "node:string_decoder",
    "timers",
    "node:timers",
    "timers/promises",
    "node:timers/promises",
    "inspector",
    "node:inspector",
    "tls",
    "node:tls",
    "http",
    "node:http",
    "https",
    "node:https",
    "tty",
    "node:tty",
    "url",
    "node:url",
    "util",
    "node:util",
    "v8",
    "node:v8",
    "wasi",
    "node:wasi",
    "constants",
    "node:constants",
    "vm",
    "node:vm",
    "zlib",
    "node:zlib",
    "lexe:hex",
    "lexe:timezone",
    "lexe:util",
    "lexe:qjs",
    "lexe:xml",
  ],
};

const requireProcessPlugin = {
  name: "require-process",
  setup(build) {
    build.onResolve({ filter: /^process\/$/ }, () => {
      return { path: "process", external: true };
    });
  },
};

// readable-stream 4 targets an older Node API. Keep the changes to its
// private stream state machines reviewable, without editing node_modules.
const streamPatch = {
  name: "node-stream-compat",
  async setup(build) {
    const file = new URL("./patches/readable-stream.patch", import.meta.url);
    const changes = parsePatch(await fs.readFile(file, "utf8"));
    const pending = new Map(changes.map(change => [change.newFileName, change]));
    build.onLoad({ filter: /[\\/]readable-stream[\\/]lib[\\/]/ }, async ({ path: source }) => {
      const key = source.split(path.sep).join("/").split("/readable-stream/").pop();
      if (!pending.has(key)) return;
      const contents = applyPatch(await fs.readFile(source, "utf8"), pending.get(key));
      if (contents === false) throw new Error(`Cannot apply stream compatibility patch to ${key}`);
      pending.delete(key);
      return { contents, loader: "js" };
    });
    build.onEnd(() => {
      if (pending.size) throw new Error(`Stream patches were not applied to ${[...pending.keys()].join(", ")}`);
    });
  },
};

async function createOutputDirectories() {
  await fs.rm(OUT_DIR, { recursive: true, force: true });
  await fs.mkdir(OUT_DIR, { recursive: true });
}

async function buildLibrary() {
  const defaultLibEsBuildOption = {
    chunkNames: "lexe-[name]-runtime-[hash]",
    ...ES_BUILD_OPTIONS,
    splitting: false,
    keepNames: true,
    nodePaths: ["."],
  };

  const entryPoints = {};
  ENTRYPOINTS.forEach((entry) => {
    entryPoints[entry] = path.join(SRC_DIR, entry);
  });
  await esbuild.build({
    ...defaultLibEsBuildOption,
    entryPoints,
    plugins: [requireProcessPlugin, streamPatch],
  });

  const testEntryPoints = TEST_FILES.reduce((acc, entry) => {
    const { name, dir } = path.parse(entry);
    const parentDir = path.basename(dir);
    acc[path.join("__tests__", parentDir, name)] = entry;
    return acc;
  }, {});

  await esbuild.build({
    ...defaultLibEsBuildOption,
    entryPoints: testEntryPoints,
    // Tests are bundled as ESM. esbuild leaves external and computed
    // CommonJS calls to be resolved relative to the output module.
    banner: { js: 'import { createRequire as __testCreateRequire } from "node:module"; var require = __testCreateRequire(import.meta.url);' },
  });
}

console.log("Building...");

await createOutputDirectories();
await buildLibrary();
