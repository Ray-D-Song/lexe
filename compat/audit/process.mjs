import { spawn } from "node:child_process";
import { mkdtemp, open, rm, symlink } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

export async function pool(items, jobs, f) {
  let i = 0;
  await Promise.all(
    Array.from({ length: Math.min(jobs, items.length) }, async () => {
      while (i < items.length) await f(items[i++]);
    })
  );
}

// Keep the beginning and end. Huge TAP diagnostics must not exhaust the parent.
function capture(limit) {
  let head = Buffer.alloc(0),
    tail = Buffer.alloc(0),
    total = 0;
  return {
    add(chunk) {
      total += chunk.length;
      const take = Math.min(limit / 2 - head.length, chunk.length);
      if (take) head = Buffer.concat([head, chunk.subarray(0, take)]);
      if (take < chunk.length) tail = Buffer.concat([tail, chunk.subarray(take)]).subarray(-limit / 2);
    },
    read() {
      return head.toString() + (total > limit ? "\n...[truncated]...\n" : "") + tail.toString();
    },
  };
}

function reap(child) {
  if (!child.pid) return;
  try {
    if (process.platform === "win32") child.kill("SIGKILL");
    else process.kill(-child.pid, "SIGKILL");
  } catch (e) {
    if (e.code !== "ESRCH") throw e;
  }
}

// A private cwd/HOME for *each* process, including both sides of a comparison.
// This controls state leakage, not host access. Run untrusted suites in a container.
export async function execute(
  exe,
  args,
  { timeout, tree, env = {}, limit = 32768, setup, cwd, fileStdio = false } = {}
) {
  const dir = await mkdtemp(path.join(os.tmpdir(), "lxa-"));
  const files = [];
  try {
    if (tree && !cwd) {
      // Node's // Flags: --import ./test/... is relative to the checkout root.
      await symlink(path.join(tree, "test"), path.join(dir, "test"), "junction");
    }
    if (setup) await setup(dir);
    const runEnv = {
      PATH: process.env.PATH,
      ...(process.platform === "win32" ? { SystemRoot: process.env.SystemRoot } : {}),
      LANG: "en_US.UTF-8",
      LC_ALL: "en_US.UTF-8",
      TZ: "UTC",
      HOME: dir,
      TMPDIR: dir,
      TMP: dir,
      TEMP: dir,
      NODE_TEST_DIR: dir,
      ...env,
    };
    // PipeWrap changes the result of process.getActiveResourcesInfo(). Only
    // request file-backed stdio for a bounded recheck in the isolated runner.
    if (fileStdio)
      for (const name of ["stdout", "stderr"]) files.push(await open(path.join(dir, name), "wx+"));
    const start = performance.now();
    const child = spawn(exe, args, {
      cwd: cwd ?? dir,
      env: runEnv,
      detached: process.platform !== "win32",
      stdio: ["ignore", ...(fileStdio ? files.map((f) => f.fd) : ["pipe", "pipe"])],
    });
    const stdout = capture(limit),
      stderr = capture(limit);
    const clean = (s) => s.replaceAll("/private" + dir, "<tmp>").replaceAll(dir, "<tmp>");
    child.stdout?.on("data", stdout.add);
    child.stderr?.on("data", stderr.add);
    let timeoutHit = false,
      fault;
    const timer = setTimeout(() => {
      timeoutHit = true;
      reap(child);
      // A detached grandchild may keep the parent end of a pipe open.
      child.stdout?.destroy();
      child.stderr?.destroy();
    }, timeout ?? 15000);
    child.once("error", (e) => {
      fault = e.message;
    });
    // Descendants may still be holding our pipes after the leader exited.
    child.once("exit", () => reap(child));
    const [code, signal] = await new Promise((r) => child.once("close", (...a) => r(a)));
    clearTimeout(timer);
    for (const [i, f] of files.entries()) {
      const buffer = Buffer.alloc(limit);
      const { bytesRead } = await f.read(buffer, 0, limit, 0);
      [stdout, stderr][i].add(buffer.subarray(0, bytesRead));
    }
    return {
      code,
      signal,
      ms: Math.round(performance.now() - start),
      timeout: timeoutHit,
      stdout: clean(stdout.read()),
      stderr: clean(stderr.read()),
      fault,
    };
  } finally {
    await Promise.all(files.map((f) => f.close()));
    await rm(dir, { recursive: true, force: true, maxRetries: 3 });
  }
}

const fatal =
  /LEXE_QJS_GC_DIAGNOSTICS: residual|SIGABRT|SIGSEGV|shutdown incomplete|driver has not finished|retained JS owners|panicked at|fatal runtime error|^free\(\): invalid pointer\s*$/im;

export function outcome(r) {
  if (r.fault) return "launch-error";
  if (r.timeout) return "timeout";
  if (r.signal) return "signal";
  if (r.code !== 0 || fatal.test(r.stderr)) return "failed";
  return "ok";
}

export function clip(text, limit = 3000) {
  if (text.length <= limit) return text;
  return text.slice(0, limit * 0.7) + "\n...[truncated]...\n" + text.slice(-limit * 0.3);
}

export function brief(r, details = true) {
  const { stdout, stderr, ...info } = r;
  if (details && stderr) info.stderr = clip(stderr.trim());
  if (details && stdout) info.stdout = clip(stdout.trim());
  return info;
}
