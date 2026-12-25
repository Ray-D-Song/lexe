import { pair } from "./compare.mjs";
import { generateKeyPairSync } from "node:crypto";

export function random(seed) {
  let x = seed;
  return (limit) => {
    x = (Math.imul(x, 1664525) + 1013904223) >>> 0;
    return Math.floor((x / 2 ** 32) * limit);
  };
}

export function cases({ seed }) {
  const result = [
    { id: "zlib/drain-order", script: "zlib-order.cjs", input: {} },
    { id: "zlib/drain-esm", script: "zlib-esm.mjs", input: {} },
  ];
  for (const api of ["console", "process"])
    for (const remove of [false, true])
      result.push({
        id: api + "/iterator/" + (remove ? "delete" : "intact"),
        script: "intrinsics.cjs",
        input: { api, remove },
      });
  function add(id, group, params = {}) {
    result.push({ id, script: "behavior.cjs", input: { group, ...params } });
  }
  for (const dir of ["dot", "slash", "relative", "absolute"])
    for (const recursive of [false, true])
      for (const types of [false, true])
        for (const encoding of ["utf8", "buffer"])
          for (const mode of ["sync", "callback", "promise"]) {
            add(
              [
                "fs/readdir",
                dir,
                recursive ? "tree" : "flat",
                types ? "dirent" : "name",
                encoding,
                mode,
              ].join("/"),
              "readdir",
              { dir, recursive, types, encoding, mode }
            );
          }
  for (const op of ["copyFile", "cp"])
    for (const dest of ["file", "self", "hard", "link", "existing-links", "folder", "missing"])
      for (const mode of ["sync", "promise"])
        add("fs/" + op + "/" + dest + "/" + mode, "copy", { op, dest, mode });
  for (const flags of ["r+", "w+", "a+", "ax", "wx", "x", "rs+"])
    for (const exists of [true, false])
      add("fs/open/" + flags + "/" + (exists ? "existing" : "missing"), "open", { flags, exists });
  for (const flags of ["r+", "a+"])
    for (const mode of ["sync", "callback", "promise"])
      for (const form of ["buffer", "string", "vector"])
        add(["fs/position", flags, mode, form].join("/"), "position", { flags, mode, form });
  const rand = random(seed);
  const steps = {
    fs: ["write", "position", "read", "append", "truncate", "resize", "readAll", "writeAll"],
    stream: ["push", "read", "unshift", "readByte", "readAll", "isPaused"],
    sqlite: ["begin", "insert", "rollback", "commit", "lookup", "replace", "blob"],
    buffer: ["set", "slice", "copy", "fill", "swap", "utf8", "share"],
  };
  for (const [group, alphabet] of Object.entries(steps)) {
    for (let i = 0; i < 16; i++) {
      const ops = Array.from({ length: 12 }, () => [alphabet[rand(alphabet.length)], rand(11)]);
      add(group + "/sequence/" + i, "sequence", { model: group, ops });
    }
  }
  for (const [i, value] of [
    "",
    "A",
    "a🌍b",
    "\ud800",
    "\udc00",
    "x\udc00a",
    "a\0b",
    "\uFEFF",
    "e\u0301",
    42,
    null,
  ].entries()) {
    add("text/convert/" + i, "text", { value });
  }
  for (const family of ["transform", "passthrough", "pipeline", "abort", "compose", "web"])
    add("stream/" + family, "streams", { family });
  for (const mode of ["terminate", "exit", "failure", "message", "transfer", "nested"])
    add("worker/" + mode, "worker", { mode });
  for (const mode of ["ok", "missing", "pipe", "backpressure", "timeout", "fork"])
    add("child_process/" + mode, "child", { mode });
  for (const api of [
    "http-close",
    "exit-timer",
    "brotli-flow",
    "dns",
    "net",
    "vm",
    "url",
    "mime",
    "encoding",
    "sqlite",
    "json",
    "buffer",
    "structuredClone",
    "web",
    "events",
    "timers",
    "async_hooks",
    "process",
    "module",
    "test",
    "zlib",
    "fs-stream",
    "util",
    "crypto-randomfill",
  ])
    add(api + "/contracts", "contracts", { api });
  const boundaries = {
    fs: ["lookup", "write-range"],
    buffer: ["shared-view"],
    http: ["response-pressure"],
    process: ["preload-argv", "async-throw"],
    vm: ["script", "runInThisContext", "runInNewContext", "runInContext", "compileFunction", "absolute"],
    worker: ["io-terminate", "stack-limit", "repeat-terminate", "environment", "queue"],
    module: ["conditions", "blocked", "json", "cycle", "boundary", "await", "failed-cache", "identity"],
    webcrypto: ["public-jwk"],
  };
  for (const [api, modes] of Object.entries(boundaries))
    for (const mode of modes) add(api + "/boundary/" + mode, "boundary", { api, mode });
  for (const [api, mode] of [
    ["net", "blocklist"],
    ["zlib", "flush-drain"],
    ["vm", "context-console"],
    ["worker", "execve-guard"],
    ["worker", "transfer-cancel"],
    ["module", "addon-condition"],
  ])
    add(api + "/regression/" + mode, "regression", { mode });
  return result;
}

// Remove contiguous subsequences, then individual steps. Keep the failure
// signature so a new error exposed by deletion cannot replace the original.
export async function reduceSequence(steps, reproduces) {
  let current = steps;
  for (let width = Math.ceil(steps.length / 2); width >= 1; width = Math.floor(width / 2)) {
    for (let i = 0; i + width <= current.length; ) {
      const shorter = [...current.slice(0, i), ...current.slice(i + width)];
      if (shorter.length && (await reproduces(shorter))) {
        current = shorter;
        if (width === 1) i = 0;
      } else i++;
    }
  }
  return current;
}

export async function run(t, opts) {
  if (t.input.api === "webcrypto") {
    // Both engines import the same public key. Compare the returned metadata only.
    const { publicKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
    const jwk = { ...publicKey.export({ format: "jwk" }), alg: "RSA-OAEP", key_ops: ["encrypt"], ext: true };
    t = { ...t, input: { ...t.input, jwk } };
  }
  const result = await pair("behavior", t, opts);
  if (!t.input.ops || result.status === "pass") return result;
  result.ops = t.input.ops;
  const first = result.diff?.[0];
  if (!first || opts.reduce === false) return result;
  const key = first.key.replace(/^\d+\./, "");
  const shorter = await reduceSequence(t.input.ops, async (ops) => {
    const row = await pair("behavior", { ...t, input: { ...t.input, ops } }, opts);
    const next = row.diff?.[0];
    return (
      next &&
      next.key.replace(/^\d+\./, "") === key &&
      next.type === first.type &&
      first.actual?.error === next.actual?.error &&
      first.expected?.error === next.expected?.error
    );
  });
  if (shorter.length < t.input.ops.length) result.reduced = shorter;
  return result;
}
