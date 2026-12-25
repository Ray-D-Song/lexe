// Only the controller creates and inspects fixtures. Each child gets a fresh cwd.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual } from "node:util";
import { selection } from "../results.mjs";

const { nodeVersion } = JSON.parse(
  fs.readFileSync(new URL("../../node-upstream/manifest.json", import.meta.url))
);
assert.equal(process.version, nodeVersion);
if (process.argv.length !== 3) throw Error("Usage: node fs.mjs <lexe>");
const lexe = resolve(process.argv[2]);
const probe = fileURLToPath(new URL("./file-probe.cjs", import.meta.url));
const forms = (name, promise = "promises." + name) => [
  name + "Sync",
  name,
  promise,
];
const retries = ["maxRetries", "retryDelay", "recursive", "valid"];
const modes = ["octal", "fraction", "overflow", "nan", "valid"];
const families = [
  [
    [...forms("truncate"), ...forms("ftruncate", "handle.truncate")],
    [
      "numericString",
      "string",
      "null",
      "false",
      "fraction",
      "nan",
      "valid",
      "omitted",
    ],
  ],
  [
    [...forms("readv", "handle.readv"), ...forms("writev", "handle.writev")],
    [
      "mixed",
      "nonArray",
      "valid",
      "fraction",
      "bigint",
      "numericString",
      "offset",
      "nan",
      "zero",
      "multiple",
    ],
  ],
  [
    forms("rm"),
    ["empty", "directory", "force", "invalidForce", "file", ...retries],
  ],
  [forms("rmdir"), retries],
  [
    forms("cp"),
    [
      "force",
      "filter",
      "mode",
      "recursive",
      "incompatible",
      "keep",
      "overwrite",
    ],
  ],
  [forms("open"), modes],
  [
    [...forms("writeFile"), ...forms("appendFile")],
    [...modes, "encoding", "signal"],
  ],
];

function snapshot(path) {
  const stat = fs.lstatSync(path);
  if (stat.isSymbolicLink()) return { link: fs.readlinkSync(path) };
  if (stat.isDirectory())
    return Object.fromEntries(
      fs.readdirSync(path).map((k) => [k, snapshot(join(path, k))])
    );
  assert.ok(stat.isFile() && stat.size <= 32, "Unexpected file type or size");
  return fs.readFileSync(path, "hex");
}

function check(exe, api, input) {
  const cwd = fs.mkdtempSync(join(tmpdir(), "lexe-fs-"));
  try {
    const file = join(cwd, "target");
    if (api.includes("rm") && input !== "file") {
      fs.mkdirSync(file);
      if (input !== "empty") fs.writeFileSync(join(file, "child"), "abcd");
    } else fs.writeFileSync(file, "abcd");
    if (api.includes("cp")) fs.writeFileSync(join(cwd, "source"), "new");

    const { status, signal, error, stdout, stderr } = spawnSync(
      exe,
      [probe, api, input],
      {
        cwd,
        encoding: "utf8",
        timeout: 5000,
        killSignal: "SIGKILL",
        maxBuffer: 65536,
      }
    );
    const files = snapshot(cwd);
    if (error || status !== 0 || !stdout.trim())
      return {
        files,
        failed: error?.message || signal || stderr || "No result",
      };
    return { files, result: JSON.parse(stdout) };
  } finally {
    fs.rmSync(cwd, { force: true, recursive: true });
  }
}

let failures = 0;
const seen = new Set();
for (const [apis, inputs] of families)
  for (const api of apis)
    for (const input of inputs) {
      const id = api + "/" + input;
      assert.ok(!seen.has(id));
      seen.add(id);
      const expected = check(process.execPath, api, input);
      const actual = check(lexe, api, input);
      if (!expected.result || !isDeepStrictEqual(expected, actual)) {
        console.error(JSON.stringify({ id, expected, actual }));
        failures++;
      }
    }
assert.equal(seen.size, 225);
assert.equal(
  selection(seen),
  "462b006e1214edace9581bf5c5ecf098351c329b74c5f32144fe711afdff4937",
  "Changed file safety selection"
);
console.log("File safety", seen.size - failures, "passed,", failures, "failed");
if (failures) process.exitCode = 1;
