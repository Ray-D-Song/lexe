// SPDX-License-Identifier: Apache-2.0
import type { RunOptions } from "../../test";
import { AsyncLocalStorage } from "node:async_hooks";
import type { Readable } from "node:stream";

type EventData = Record<string, any>;
export type Report = (type: string, data: EventData) => void;
type ChildOptions = {
  file: string;
  prefix: string;
  timeout?: number;
  only: boolean;
  patterns?: [string, string][];
  forceExit?: boolean;
};

function entryPath(file: string) {
  try {
    return require("node:fs").realpathSync(file);
  } catch {
    // Eval scripts and missing entry points need not have a backing file.
    return file;
  }
}
export const filePath = entryPath(process.argv[1]);

// Run each file as a real entry point. Frame reports separately from arbitrary
// stdout (including partial lines), without requiring Unix-only fork IPC.
function childOptions(): ChildOptions | undefined {
  const value = process.env.LEXE_TEST_CONTEXT;
  if (!value) return;
  delete process.env.LEXE_TEST_CONTEXT;
  const options = JSON.parse(value);
  if (options.file === filePath) return options;
}
export const child = childOptions();

export const localRun = new AsyncLocalStorage<{ report: Report; file?: string }>();

export function send(type: string, data: EventData) {
  const local = localRun.getStore();
  if (local) local.report(type, { file: local.file, ...data });
  else if (child) process.stdout.write(child.prefix + JSON.stringify({ type, data }) + "\n");
}

export function failure(error: any, failureType = "testCodeFailure") {
  return {
    message: error?.message ?? String(error),
    stack: error?.stack,
    code: "ERR_TEST_FAILURE",
    failureType,
  };
}

// A slot is held until the returned promise settles, including cleanup.
// Transfer it directly to the oldest waiter so newer work cannot jump ahead.
export function taskQueue(limit: number) {
  const waiters: (() => void)[] = [];
  return async function schedule(task: () => Promise<void>) {
    if (limit > 0) limit--;
    else await new Promise<void>((resolve) => waiters.push(resolve));
    try {
      await task();
    } finally {
      const next = waiters.shift();
      if (next) next();
      else limit++;
    }
  };
}

function executeFile(file: string, options: RunOptions, report: Report, running: Set<() => void>) {
  const { spawn } = require("node:child_process");
  const { resolve } = require("node:path");
  const context: ChildOptions = {
    file: entryPath(resolve(options.cwd ?? process.cwd(), file)),
    prefix: "\x1elexe-" + Math.random().toString(36).slice(2) + ":",
    only: options.only === true,
    timeout: options.timeout,
    forceExit: options.forceExit,
    patterns: compilePatterns(options.testNamePatterns)?.map((re) => [re.source, re.flags]),
  };
  const { prefix } = context;
  const started = performance.now();
  return new Promise<void>((done, reject) => {
    const fileInfo = { name: file, file: context.file, type: "test", nesting: 0 };
    report("test:enqueue", fileInfo);
    report("test:dequeue", fileInfo);
    // A queued file still contributes one terminal event after abort.
    // Do not spawn a process after its signal has fired.
    if (options.signal?.aborted) {
      report("test:start", fileInfo);
      report("test:fail", {
        ...fileInfo,
        details: { type: "test", duration_ms: 0, error: failure(options.signal.reason, "testAborted") },
      });
      done();
      return;
    }
    const proc = spawn(process.execPath, [...(options.execArgv ?? []), context.file, ...(options.argv ?? [])], {
      cwd: options.cwd,
      env: {
        ...process.env,
        NODE_TEST_CONTEXT: "child-v8",
        LEXE_TEST_CONTEXT: JSON.stringify(context),
      },
      stdio: ["ignore", "pipe", "pipe"],
      timeout: options.timeout === Infinity ? undefined : options.timeout,
      signal: options.signal,
    });
    const stop = () => proc.kill();
    running.add(stop);
    let failureSeen = false;
    let completed = 0;
    let buffered = "";
    let error: Error | undefined;
    const stdout = (message: string) => {
      if (message) report("test:stdout", { file, message });
    };
    proc.once("error", (err: Error) => {
      error = err;
    });
    proc.stderr.setEncoding("utf8").on("data", (message: string) => {
      report("test:stderr", { file, message });
    });
    proc.stdout.setEncoding("utf8").on("data", (chunk: string) => {
      buffered += chunk;
      while (buffered) {
        const pos = buffered.indexOf(prefix);
        if (pos === -1) {
          const tail = buffered.lastIndexOf("\x1e");
          if (tail !== -1 && prefix.startsWith(buffered.slice(tail))) {
            stdout(buffered.slice(0, tail));
            buffered = buffered.slice(tail);
          } else {
            stdout(buffered);
            buffered = "";
          }
          return;
        }
        stdout(buffered.slice(0, pos));
        buffered = buffered.slice(pos);
        const end = buffered.indexOf("\n");
        if (end === -1) return;
        const record = buffered.slice(prefix.length, end);
        buffered = buffered.slice(end + 1);
        try {
          const { type, data } = JSON.parse(record);
          if (type === "test:fail" && !data.todo) failureSeen = true;
          if (type === "test:pass" || type === "test:fail") completed++;
          report(type, { file: context.file, ...data });
        } catch (err) {
          stop();
          reject(err);
          return;
        }
      }
    });
    proc.once("close", (code: number | null, signal: string | null) => {
      running.delete(stop);
      stdout(buffered);
      // A file can fail before it registers a test, or be an ordinary script.
      // Do not double-count a non-zero exit caused by a reported test failure.
      const failed = error || code !== 0 || signal;
      if (!completed || (failed && !failureSeen)) {
        const data = { file: context.file, name: file, line: 1, column: 1, nesting: 0 };
        report("test:start", data);
        const details: EventData = { type: "test", duration_ms: performance.now() - started };
        if (failed) {
          details.error = failure(error ?? new Error(`test failed (${signal ?? code})`), "testCodeFailure");
          Object.assign(details.error, { exitCode: code, signal });
        }
        report(failed ? "test:fail" : "test:pass", { ...data, details });
      }
      done();
    });
  });
}

export function compilePatterns(input: RunOptions["testNamePatterns"]) {
  if (input === undefined) return;
  return (Array.isArray(input) ? input : [input]).map((value) => (value instanceof RegExp ? value : new RegExp(value)));
}

function validate(options: RunOptions) {
  function invalid(message: string, code = "ERR_INVALID_ARG_TYPE"): never {
    throw Object.assign(new TypeError(message), { code });
  }
  if (!options || typeof options !== "object" || Array.isArray(options) || options instanceof Promise)
    invalid('The "options" argument must be of type object.');
  for (const key of ["files", "globPatterns", "execArgv", "argv"] as const) {
    const value = options[key];
    if (value !== undefined && (!Array.isArray(value) || value.some((v) => typeof v !== "string")))
      invalid(`The "options.${key}" property must be an array of strings.`);
  }
  const { concurrency, timeout } = options;
  if (concurrency != null && typeof concurrency !== "boolean") {
    if (typeof concurrency !== "number") invalid('The "options.concurrency" property must be a boolean or number.');
    if (!Number.isInteger(concurrency) || concurrency < 1 || concurrency > 0xffffffff)
      throw Object.assign(new RangeError('The value of "options.concurrency" is out of range'), {
        code: "ERR_OUT_OF_RANGE",
      });
  }
  if (timeout != null && timeout !== Infinity) {
    if (typeof timeout !== "number") invalid('The "options.timeout" property must be a number.');
    if (!(timeout >= 0 && timeout <= 0x7fffffff))
      throw Object.assign(new RangeError('The value of "options.timeout" is out of range'), {
        code: "ERR_OUT_OF_RANGE",
      });
  }
  if (options.files && options.globPatterns)
    invalid("Cannot specify files and globPatterns together", "ERR_INVALID_ARG_VALUE");
  for (const key of ["cwd", "globalSetupPath"] as const)
    if (options[key] !== undefined && typeof options[key] !== "string")
      invalid(`The "options.${key}" property must be of type string.`);
  for (const key of ["forceExit", "watch", "only"] as const)
    if (options[key] !== undefined && typeof options[key] !== "boolean")
      invalid(`The "options.${key}" property must be of type boolean.`);
  if (options.isolation !== undefined && !["none", "process"].includes(options.isolation))
    invalid("Unsupported test isolation", "ERR_INVALID_ARG_VALUE");
  if (options.setup !== undefined && typeof options.setup !== "function")
    invalid('The "options.setup" property must be of type function.');
  if (options.forceExit && options.watch)
    invalid("The property 'options.forceExit' is not supported with watch mode.", "ERR_INVALID_ARG_VALUE");
  if (options.shard !== undefined) {
    if (options.watch)
      invalid(
        "The property 'options.shard' shards not supported with watch mode. Received true",
        "ERR_INVALID_ARG_VALUE"
      );
    if (!options.shard || typeof options.shard !== "object") invalid('The "options.shard" property must be an object.');
    for (const key of ["total", "index"] as const) {
      const n = options.shard[key];
      const max = key === "total" ? Number.MAX_SAFE_INTEGER : options.shard.total;
      if (typeof n !== "number")
        invalid(`The "options.shard.${key}" property must be of type number. Received ${String(n)}`);
      if (!Number.isSafeInteger(n) || n < 1 || n > max)
        throw Object.assign(
          new RangeError(
            `The value of "options.shard.${key}" is out of range. It must be >= 1 && <= ${max}. Received ${n}`
          ),
          { code: "ERR_OUT_OF_RANGE" }
        );
    }
  }
}

function discover(options: RunOptions): string[] {
  const fs = require("node:fs");
  const path = require("node:path");
  const cwd = options.cwd ?? process.cwd();
  if (!fs.statSync(cwd, { throwIfNoEntry: false })?.isDirectory()) return [];
  if (options.globPatterns) return fs.globSync(options.globPatterns, { cwd, exclude: ["**/node_modules/**"] }).sort();
  const files: string[] = [];
  function visit(dir: string, inTestDir: boolean) {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const name = entry.name;
      const file = path.join(dir, name);
      if (entry.isDirectory()) {
        if (name !== "node_modules" && name !== ".git") visit(file, inTestDir || name === "test");
      } else if (
        entry.isFile() &&
        /\.[cm]?[jt]s$/.test(name) &&
        (inTestDir || /^(test(?:-.+)?|.+[._-]test)\.[cm]?[jt]s$/.test(name))
      )
        files.push(file);
    }
  }
  visit(path.resolve(cwd), false);
  return files.sort();
}

type LocalRunner = (files: string[], options: RunOptions, report: Report) => Promise<void>;

export function runFiles(options: RunOptions, runLocal: LocalRunner): Readable {
  validate(options);
  const { Readable } = require("node:stream") as typeof import("node:stream");
  class TestsStream extends Readable {
    constructor() {
      super({ objectMode: true, read() {} });
    }
  }
  const stream = new TestsStream();
  const running = new Set<() => void>();
  stream.once("close", () => {
    for (const stop of running) stop();
  });
  const counts = {
    tests: 0,
    failed: 0,
    passed: 0,
    cancelled: 0,
    skipped: 0,
    todo: 0,
    topLevel: 0,
    suites: 0,
  };
  let success = true;
  const started = performance.now();
  const report: Report = (type, data) => {
    if (stream.destroyed) return;
    if (type === "test:pass" || type === "test:fail") {
      if (!data.nesting) data.testNumber = ++counts.topLevel;
      const err = data.details.error;
      if (err) {
        const cause = Object.assign(new Error(err.message), {
          stack: err.stack,
        });
        data.details.error = Object.assign(new Error(err.message, { cause }), err);
      }
      if (type === "test:fail" && !data.todo) success = false;
      if (data.details.type === "suite") counts.suites++;
      else {
        counts.tests++;
        if (data.skip) counts.skipped++;
        else if (data.todo) counts.todo++;
        else if (type === "test:fail") counts.failed++;
        else counts.passed++;
      }
    }
    stream.emit(type, data);
    stream.push({ type, data });
  };
  // A runner child may load the entry point that called run() in its
  // parent. Never recursively spawn another copy of the same test tree.
  const nested = child !== undefined || process.env.NODE_TEST_CONTEXT !== undefined;
  if (nested) {
    process.emitWarning("node:test run() is being called recursively within a test file. skipping running files.");
  }
  // Defer all events, even for an empty file list, until listeners can attach.
  queueMicrotask(async () => {
    try {
      await options.setup?.(stream);
      const path = require("node:path");
      const resolve = (file: string) => path.resolve(options.cwd ?? process.cwd(), file);
      const load = (file: string) => import(require("node:url").pathToFileURL(resolve(file)).href);
      const hooks = !nested && options.globalSetupPath ? await load(options.globalSetupPath) : undefined;
      const setup = hooks?.globalSetup ?? hooks?.default?.globalSetup;
      const teardown = hooks?.globalTeardown ?? hooks?.default?.globalTeardown;
      await setup?.();
      try {
        const shard = options.shard;
        const files = (nested ? [] : (options.files ?? discover(options))).filter(
          (_, index) => !shard || index % shard.total === shard.index - 1
        );
        const run = async (batch: string[]) => {
          if (options.isolation === "none") return runLocal(batch.map(resolve), options, report);
          const limit =
            options.concurrency === true
              ? Math.max(1, require("node:os").availableParallelism() - 1)
              : options.concurrency || 1;
          const schedule = taskQueue(limit);
          // File processes run concurrently, but terminal events must be
          // numbered and printed in discovery order.
          let first = 0;
          const results = batch.map(() => ({ done: false, events: [] as [string, EventData][] }));
          await Promise.all(
            batch.map((file, index) =>
              schedule(async () => {
                if (stream.destroyed) return;
                const slot = results[index];
                await executeFile(
                  file,
                  options,
                  (type, data) => {
                    if (index === first || type === "test:enqueue" || type === "test:dequeue") report(type, data);
                    else slot.events.push([type, data]);
                  },
                  running
                );
                slot.done = true;
                while (results[first]?.done && ++first < batch.length) {
                  const next = results[first];
                  for (const [type, data] of next.events) report(type, data);
                  next.events.length = 0;
                }
              })
            )
          );
        };
        await run(files);
        if (options.watch && !nested) {
          const fs = require("node:fs");
          const changes = new Set<string>();
          let resume: (() => void) | undefined;
          const wake = () => resume?.();
          const watchers = files
            .filter((f) => fs.existsSync(resolve(f)))
            .map((file) =>
              fs.watch(resolve(file), () => {
                changes.add(file);
                wake();
              })
            );
          stream.once("close", wake);
          options.signal?.addEventListener("abort", wake, { once: true });
          try {
            while (!stream.destroyed && !options.signal?.aborted) {
              report("test:diagnostic", {
                message: "duration_ms " + (performance.now() - started),
                nesting: 0,
                level: "info",
                summary: true,
              });
              report("test:watch:drained", {});
              if (options.signal?.aborted || stream.destroyed) break;
              if (!changes.size)
                await new Promise<void>((resolve) => {
                  resume = resolve;
                });
              if (options.signal?.aborted || stream.destroyed) break;
              const batch = [...changes];
              changes.clear();
              await run(batch);
            }
          } finally {
            for (const watcher of watchers) watcher.close();
            stream.off("close", wake);
            options.signal?.removeEventListener("abort", wake);
          }
        }
      } finally {
        await teardown?.();
      }
      report("test:plan", { nesting: 0, count: counts.topLevel });
      const duration_ms = performance.now() - started;
      for (const [key, value] of Object.entries({
        tests: counts.tests,
        suites: counts.suites,
        pass: counts.passed,
        fail: counts.failed,
        cancelled: counts.cancelled,
        skipped: counts.skipped,
        todo: counts.todo,
        duration_ms,
      }))
        report("test:diagnostic", { message: key + " " + value, level: "info", nesting: 0, summary: true });
      report("test:summary", { success, counts, duration_ms });
      stream.push(null);
    } catch (error) {
      stream.destroy(error as Error);
    }
  });
  return stream;
}

type Destination = { format: string; destination: string };

export function cliOptions() {
  const formats: string[] = [];
  const destinations: string[] = [];
  const execArgv: string[] = [];
  const options: RunOptions = { execArgv };
  const args = process.execArgv;
  for (let i = 0; i < args.length; ++i) {
    const arg = args[i];
    const key = arg.split("=", 1)[0];
    const value = () => (arg.includes("=") ? arg.slice(key.length + 1) : args[++i]);
    switch (key) {
      case "--test":
        break;
      case "--test-concurrency":
        options.concurrency = Number(value()) || true;
        break;
      case "--test-timeout":
        options.timeout = Number(value()) || undefined;
        break;
      case "--test-isolation":
      case "--experimental-test-isolation":
        options.isolation = value() as RunOptions["isolation"];
        break;
      case "--test-force-exit":
        options.forceExit = true;
        break;
      case "--test-reporter":
        formats.push(value());
        break;
      case "--test-reporter-destination":
        destinations.push(value());
        break;
      default:
        execArgv.push(arg);
    }
  }
  if (!formats.length) formats.push(process.stdout.isTTY ? "spec" : "tap");
  if (!destinations.length && formats.length === 1) destinations.push("stdout");
  if (formats.length !== destinations.length)
    throw Object.assign(new TypeError("The number of reporters must match the number of destinations"), {
      code: "ERR_INVALID_ARG_VALUE",
    });
  return { options, reporters: formats.map((format, i) => ({ format, destination: destinations[i] })) };
}

export async function reportToDestinations(stream: Readable, reporters: Destination[]) {
  const { PassThrough } = require("node:stream");
  const formats = require("node:test/reporters");
  const fs = require("node:fs");
  stream.on("test:summary", ({ success }) => {
    if (!success) process.exitCode = 1;
  });
  await Promise.all(
    reporters.map(async ({ format, destination }) => {
      const reporter = Object.hasOwn(formats, format) ? formats[format] : require(format);
      const source = reporters.length === 1 ? stream : stream.pipe(new PassThrough({ objectMode: true }));
      const output = destination === "stdout" ? process.stdout : destination === "stderr" ? process.stderr : null;
      const fd = output ? undefined : fs.openSync(destination, "w");
      try {
        for await (const chunk of reporter(source)) {
          if (output) {
            await new Promise<void>((resolve, reject) => {
              output.write(chunk, (error?: Error | null) => (error ? reject(error) : resolve()));
            });
          } else {
            fs.writeFileSync(fd, chunk);
          }
        }
      } finally {
        if (fd !== undefined) fs.closeSync(fd);
      }
    })
  );
}
