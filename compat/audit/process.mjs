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

// A shell can report a dying grandchild while its parent succeeds or hangs.
// Match diagnostics, not test names or bare exit codes such as process.exit(133).
const termination = /(?:^|\n)\s*(?:(?:child )?stderr:\s*|(?:\S*sh:\s*)?(?:line \d+:\s*)?(?:\d+\s+)?)(?:Trace\/breakpoint trap|Segmentation fault|Illegal instruction|Bus error|Floating point exception|File size limit exceeded|Abort trap|Aborted \(core dumped\)|fatal runtime error|free\(\): invalid pointer|thread [^\n]{0,120}panicked at)(?=\W|$)|\b(?:child (?:signal|stderr)|terminated by signal|signal)[:= ]+['"]?SIG(?:TRAP|SEGV|BUS|ILL|ABRT|FPE|XFSZ)\b/i;
// The parent may only print the failed runtime invariant, without the
// signal. Keep this specific to native diagnostics so JS assertions stay JS.
const invariant =
  /Assertion failed: [^\n]{1,200}, function \w+, file quickjs\.c, line \d+|quickjs\.c:\d+: \w+: Assertion [^\n]{1,200} failed|LEXE_QJS_GC_DIAGNOSTICS: residual|N-API (?:shutdown incomplete:|Env \d+ (?:driver has not finished|retained JS owners after dispose))/;
export function nativeDiagnostic(text) {
  return (text?.match(termination) ?? text?.match(invariant))?.[0].trim();
}

// The async job runner used to print uncaught exceptions to stdout, continue
// invoking callbacks and let the process exit successfully.
export function jobDiagnostic(text) {
  return text?.match(/^[ \t]*(?:child (?:stderr|stdout):[ \t]*)?error executing job:[^\n]{0,160}/m)?.[0].trim();
}

// Keep the beginning and end. Huge TAP diagnostics must not exhaust the parent.
function capture(limit) {
  let head = Buffer.alloc(0),
    tail = Buffer.alloc(0),
    total = 0,
    overlap = "",
    native,
    jobError;

  return {
    get native() { return native; },
    get jobError() { return jobError; },
    add(chunk) {
      if (!native || !jobError) {
        const window = overlap + chunk.toString();
        native ??= nativeDiagnostic(window);
        jobError ??= jobDiagnostic(window);
        overlap = window.slice(-512);
      }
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
    if (e.code === "ESRCH") return;
    // A failed group cleanup belongs to this observation. Throwing from
    // the exit listener would discard the rest of the inventory.
    if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
    return `process group cleanup: ${e.message}`;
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
      fault,
      reaped = false;
    const cleanup = () => {
      if (reaped) return;
      reaped = true;
      const error = reap(child);
      if (error) fault ??= error;
    };
    const timer = setTimeout(() => {
      timeoutHit = true;
      cleanup();
      // A detached grandchild may keep the parent end of a pipe open.
      child.stdout?.destroy();
      child.stderr?.destroy();
    }, timeout ?? 15000);
    child.once("error", (e) => {
      fault = e.message;
    });
    // Descendants may still be holding our pipes after the leader exited.
    child.once("exit", cleanup);
    const [code, signal] = await new Promise((r) => child.once("close", (...a) => r(a)));
    clearTimeout(timer);
    for (const [i, f] of files.entries()) {
      // File-backed stdio can hide a native diagnostic beyond the first
      // block as well. Scan everything with bounded memory, like pipes.
      const output = i === 0 ? stdout : stderr;
      const buffer = Buffer.alloc(65536);
      let offset = 0;
      for (;;) {
        const { bytesRead } = await f.read(buffer, 0, buffer.length, offset);
        if (!bytesRead) break;
        output.add(buffer.subarray(0, bytesRead));
        offset += bytesRead;
      }
    }
    return {
      code,
      signal,
      ms: Math.round(performance.now() - start),
      timeout: timeoutHit,
      stdout: clean(stdout.read()),
      stderr: clean(stderr.read()),
      fault,
      native: stderr.native || stdout.native,
      jobError: stderr.jobError || stdout.jobError,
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
  if (r.code !== 0 || r.native || r.jobError || fatal.test(r.stderr) ||
      nativeDiagnostic(r.stderr) || nativeDiagnostic(r.stdout) ||
      jobDiagnostic(r.stderr) || jobDiagnostic(r.stdout)) return "failed";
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
