// Supplemental safety lane. Node controls every child and inspects the final fixture.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash, createHmac, generateKeyPairSync } from "node:crypto";
import fs from "node:fs";
import { isDeepStrictEqual } from "node:util";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { execute } from "./process.mjs";
import { program, decode, comparison } from "./compare.mjs";
import { selection } from "./results.mjs";
import { cases as inventory, upstream } from "./safety/scope.mjs";

export const pin = "186a588c8e606110189f0f935de34f7b79499d9a433ecdde0891561ff3c00adb";
assert.equal(selection(inventory.map((t) => t.id)), pin);
assert.equal(selection(upstream), "8b7353e844d095ef402606ff776e16c70b6e3854e1c00850fe86007f958e9a79");

export function cases() {
  return inventory.map((t) => ({ ...t, serial: t.boundary === "process" || t.group === "vm.budget" }));
}

const script = (name) => fileURLToPath(new URL("./safety/" + name, import.meta.url));
let chain, keys;
function prepare(dir, test) {
  if (test.group === "tls.trust" || test.id.startsWith("h2.download/tls/")) {
    if (!chain) {
      chain = fs.mkdtempSync(join(tmpdir(), "lexe-ca-"));
      process.once("exit", () => fs.rmSync(chain, { recursive: true, force: true }));
      execFileSync("sh", [script("chain.sh")], { cwd: chain, stdio: "pipe" });
    }
    for (const name of ["root.crt", "intermediate.crt", "localhost.crt", "localhost.key"])
      fs.copyFileSync(join(chain, name), join(dir, name));
  }
  if (test.group === "crypto.rsa") {
    keys ??= generateKeyPairSync("rsa", {
      modulusLength: 2048,
      publicKeyEncoding: { type: "spki", format: "pem" },
      privateKeyEncoding: { type: "pkcs8", format: "pem" },
    });
    fs.writeFileSync(join(dir, "public.pem"), keys.publicKey);
    fs.writeFileSync(join(dir, "private.pem"), keys.privateKey);
  }
  if (test.id.startsWith("fs.options/rmdir/")) fs.mkdirSync(join(dir, "sample"));
  else if (test.boundary === "files" || test.group === "worker.fds")
    fs.writeFileSync(join(dir, "sample"), "abcdef");
}

function snapshot(dir) {
  const path = join(dir, "sample");
  if (!fs.existsSync(path)) return null;
  return fs.lstatSync(path).isDirectory() ? fs.readdirSync(path) : fs.readFileSync(path, "hex");
}

async function probe(test, exe, timeout, server) {
  const cwd = fs.mkdtempSync(join(tmpdir(), "lexe-safety-"));
  const { group, id, boundary } = test;
  try {
    prepare(cwd, test);
    const network = boundary === "transport" || group === "tls.trust";
    let cmd = exe,
      args = [script("local.cjs"), id];
    if (network) {
      cmd = process.execPath;
      args = [program("peers.mjs"), id, server ? exe : cmd, server ? cmd : exe, "safety"];
    } else if (group === "worker.init") {
      cmd = "/bin/sh";
      args = ["-c", 'ulimit -n "$1" || exit 2; shift; exec "$@"', "worker", id.split("/")[1], exe, ...args];
    }
    const r = decode(await execute(cmd, args, { cwd, timeout }));
    if (boundary === "files") {
      const file = snapshot(cwd);
      if (r.status === "pass") r.value.file = file;
      else r.file = file;
    }
    return r;
  } finally {
    fs.rmSync(cwd, { recursive: true, force: true });
  }
}

// Compute the reference from raw bytes, independently of the string
// encoders and asynchronous input views exercised in the children.
function expectedDigest(id) {
  const [, op, encoding] = id.split("/");
  const bytes = Buffer.from("4100ff8042", "hex");
  const input = encoding === "utf8" ? Buffer.from("4100efbfbdefbfbd42", "hex") : bytes;
  const hash = op === "hash" || op === "digest"
    ? createHash("sha256")
    : createHmac("sha256", op === "sign" ? bytes : "fixture");
  return hash.update(input).digest("hex");
}

// A pair of incomplete outputs must never count as an agreement.
export function validControl({ group, id, boundary }, v) {
  if (group === "worker.init")
    return v.accounted === true && v.healthy === true && isDeepStrictEqual(v.unexpected, []);
  if (group === "worker.fds") return v.exit === 0 && v.open === id.includes("/false/") && v.held === false;
  if (group === "vm.budget") {
    const success = id.endsWith("/success");
    const marks = success ? ["done"] : [];
    return v.error === (success ? null : "ERR_SCRIPT_EXECUTION_TIMEOUT") &&
      isDeepStrictEqual(v.atReturn, marks) && isDeepStrictEqual(v.later, marks);
  }
  if (group === "crypto.snapshot" || group === "crypto.update")
    return /\/(signature|verify)\//.test(id) ? v.value === true : v.value === expectedDigest(id);
  if (group === "crypto.rsa") return v.plaintext === "4100ff8042";
  if (group === "fs.write") {
    const mode = id.split("/").at(-1);
    if (mode === "stalled" || mode === "error")
      return (
        v.file === "" &&
        v.bytes === 0 &&
        v.attempts === (mode === "stalled" ? 6 : 1) &&
        v.error === (mode === "stalled" ? "ERR_SYSTEM_ERROR" : "EIO")
      );
    return (
      v.attempts === (mode === "full" ? 1 : 2) &&
      v.error === null &&
      v.bytes === 6 &&
      v.file === (id.includes("/writev/") ? "616263646566" : "00616263646566")
    );
  }
  if (group === "fs.options") {
    const valid = id.endsWith("/object") || id.includes("/handle/");
    if (valid ? v.error !== null : v.error !== "ERR_INVALID_ARG_TYPE") return false;
    if (valid && id.includes("/callback/") ? v.callbacks !== 1 || v.sync !== false : v.callbacks !== 0)
      return false;
    if (id.includes("/read/"))
      return (
        v.file === "616263646566" &&
        v.next === (valid ? "e" : "a") &&
        v.data === (valid ? "abcd" : "....") &&
        v.bytes === (valid ? 4 : undefined)
      );
    return valid ? v.file === null : isDeepStrictEqual(v.file, id.includes("/rmdir/") ? [] : "616263646566");
  }
  if (v["client.exit"] !== 0 || v["server.exit"] !== 0 || v["client.done"] !== true) return false;
  if (group === "tls.trust") {
    const [, ca, option] = id.split("/");
    return (
      v["client.authorized"] ===
      (["root", "both"].includes(ca) || (ca === "intermediate" && option === "true"))
    );
  }
  if (boundary !== "transport") return false;
  if (group !== "net.bytes" && v["client.status"] !== 200) return false;
  const exact = (name, length) => v[name]?.exact === true && v[name].length === length;
  if (group.startsWith("http.")) {
    const auth = id.endsWith("/auth") ? "Basic dXNlcjpwYXNzOg==" : "sample";
    return (
      exact("server.body", 3) &&
      exact("client.body", 3) &&
      isDeepStrictEqual(v["server.request"], ["POST", "/demo?q=1", auth, "ok"])
    );
  }
  const last = id.split("/").at(-1);
  const length = group.endsWith(".bytes") ? (last === "utf8" ? 6 : 5) : Number(last);
  if (group.startsWith("h2.") && !id.startsWith("h2.upload/early/") && v["client.finish"] !== true)
    return false;
  return exact(id.includes("download") ? "client.body" : "server.body", length);
}

// Node 24.3 can omit the local finish notification when an early response
// races an upload. Preserve that observation. Require Lexe to finish the
// writer as well as delivering every byte and closing both peers cleanly.
export function requiredObservation(test, control) {
  return test.id.startsWith("h2.upload/early/") ? { ...control, "client.finish": true } : control;
}

export async function run(test, { lexe, timeout }) {
  const { id, group, boundary } = test;
  const server = id.includes("download");
  const node = await probe(test, process.execPath, timeout, server);
  if (node.status === "pass" && !validControl(test, node.value)) node.status = "bad-output";
  if (node.status !== "pass") return { ...comparison("safety", id, node), group, boundary };
  const actual = await probe(test, lexe, timeout, server);
  const expected = { ...node, value: requiredObservation(test, node.value) };
  const result = comparison("safety", id, expected, actual);
  const row = { ...result, group, boundary, control: node.value, observed: actual.value };
  if (group === "http.pipe") {
    const reverse = await probe(test, lexe, timeout, true);
    const back = comparison("safety", id, node, reverse);
    row.reverse = reverse.value;
    if (back.status !== "pass") {
      if (result.status === "pass") Object.assign(row, back, { direction: "server" });
      else row.reverseFailure = back;
    }
  }
  return row;
}
