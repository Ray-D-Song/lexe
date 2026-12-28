// SPDX-License-Identifier: Apache-2.0
import type { RunOptions } from "../../test";
import { AsyncLocalStorage } from "node:async_hooks";
import type { Readable } from "node:stream";

type EventData = Record<string, any>;
export type Report = (type: string, data: EventData) => void;
type ChildOptions = {
  file: string;
  prefix: string;
  watch?: boolean;
  batch?: boolean;
  timeout?: number;
  only: boolean;
  patterns?: [string, string][];
  exclude?: [string, string][];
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
  // Child test reports travel over JSON. Preserve scalar diagnostics (code,
  // errno, path, permission, etc.) without invoking accessors or toJSON,
  // or trying to serialize an arbitrary graph attached to a thrown error.
  const causeFields = Object.create(null);
  if (Error.isError(error)) {
    for (const key of Object.keys(error)) {
      const desc = Object.getOwnPropertyDescriptor(error, key);
      if (!desc || !("value" in desc) || key === "stack" || key === "message") continue;
      const value = desc.value;
      if (value === null || ["string", "number", "boolean"].includes(typeof value))
        causeFields[key] = value;
    }
  }
  return {
    causeFields,
    message: error?.message ?? String(error),
    stack:
      typeof error?.stack === "string"
        ? error.stack.replace(/^(\s+at )<anonymous>(?= \()/m, "$1TestContext.<anonymous>")
        : undefined,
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

function executeFile(file: string, options: RunOptions, report: Report, running: Set<() => void>, batch?: string[]) {
  const { spawn } = require("node:child_process");
  const { resolve } = require("node:path");
  const context: ChildOptions = {
    file: entryPath(resolve(options.cwd ?? process.cwd(), file)),
    prefix: "\x1elexe-" + Math.random().toString(36).slice(2) + ":",
    watch: !!options.watch,
    batch: !!batch,
    only: options.only === true,
    timeout: options.timeout,
    forceExit: options.forceExit,
    exclude: compilePatterns(options.testSkipPatterns)?.map((re) => [re.source, re.flags]),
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
    const args = batch ? ["--test", "--test-isolation=none", ...batch] : [context.file, ...(options.argv ?? [])];
    const proc = spawn(process.execPath, [...(options.execArgv ?? []), ...args], {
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
      const fileDetails: EventData = { type: "test", duration_ms: performance.now() - started };
      if (failed) {
        fileDetails.error = failure(error ?? new Error(`test failed (${signal ?? code})`), "testCodeFailure");
        Object.assign(fileDetails.error, { exitCode: code, signal });
      }
      report("test:complete", { ...fileInfo, details: fileDetails, passed: !failed });
      if (!completed || (failed && !failureSeen)) {
        const data = { file: context.file, name: file, line: 1, column: 1, nesting: 0 };
        report("test:start", data);
        report(failed ? "test:fail" : "test:pass", { ...data, details: fileDetails });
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

// Resolve CLI globs before starting any reporters, so a miss cannot leave
// a partial TAP document or truncate a reporter destination.
export function cliFiles(paths: string[]) {
  const fs = require("node:fs");
  const path = require("node:path");
  const files = new Set<string>();
  for (const input of paths) {
    const explicit = fs.statSync(input, { throwIfNoEntry: false });
    const found = explicit ? [input] : fs.globSync(input);
    if (!found.length) {
      console.error(`Could not find '${path.resolve(input)}'`);
      process.exitCode = 1;
      return;
    }
    for (const file of found) files.add(file);
  }
  return [...files].sort();
}

function discover(options: RunOptions): string[] {
  const fs = require("node:fs");
  const path = require("node:path");
  const cwd = options.cwd ?? process.cwd();
  if (!fs.statSync(cwd, { throwIfNoEntry: false })?.isDirectory()) return [];
  if (options.globPatterns) return fs.globSync(options.globPatterns, { cwd, exclude: ["**/node_modules/**"] }).sort();
  const stripTypes = !options.execArgv?.includes("--no-experimental-strip-types");
  const files: string[] = [];
  function visit(dir: string, inTestDir: boolean) {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const name = entry.name;
      const file = path.join(dir, name);
      if (entry.isDirectory()) {
        if (name !== "node_modules" && name !== ".git") visit(file, inTestDir || name === "test");
      } else if (
        entry.isFile() &&
        (stripTypes || name.endsWith("js")) &&
        /\.[cm]?[jt]s$/.test(name) &&
        (inTestDir || /^(test(?:-.+)?|.+[._-]test)\.[cm]?[jt]s$/.test(name))
      )
        files.push(file);
    }
  }
  visit(path.resolve(cwd), false);
  return files.map((file) => path.relative(cwd, file)).sort();
}

type LocalRunner = (files: string[], options: RunOptions, report: Report) => Promise<void>;

export function runFiles(options: RunOptions, runLocal: LocalRunner, cli = false): Readable {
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
  const emptyCounts = {
    tests: 0,
    failed: 0,
    passed: 0,
    cancelled: 0,
    skipped: 0,
    todo: 0,
    topLevel: 0,
    suites: 0,
  };
  let counts = { ...emptyCounts };
  let success = true;
  let started = performance.now();
  const report: Report = (type, data) => {
    if (stream.destroyed || (cli && options.signal?.aborted)) return;
    if (type === "test:pass" || type === "test:fail") {
      if (!data.nesting) data.testNumber = ++counts.topLevel;
      const err = data.details.error;
      if (err) {
        const { causeFields, ...failure } = err;
        const cause = new Error(err.message);
        cause.stack = err.stack;
        if (causeFields) Object.defineProperties(cause, Object.getOwnPropertyDescriptors(causeFields));
        data.details.error = Object.assign(new Error(err.message, { cause }), failure);
      }
      if (type === "test:fail" && !data.todo) success = false;
      if (data.details.type === "suite") counts.suites++;
      else {
        counts.tests++;
        if (data.skip) counts.skipped++;
        else if (data.todo) counts.todo++;
        else if (err?.failureType === "testTimeoutFailure" || err?.failureType === "cancelledByParent")
          counts.cancelled++;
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
      function summarize() {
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
      }
      await setup?.();
      try {
        const shard = options.shard;
        const listFiles = () =>
          (nested ? [] : (options.files ?? discover(options))).filter(
            (_, index) => !shard || index % shard.total === shard.index - 1
          );

        let files = listFiles();
        const dependencies = new Map<string, Set<string>>();
        const run = async (batch: string[]) => {
          if (options.isolation === "none" && !options.watch) return runLocal(batch.map(resolve), options, report);
          // Recreate the shared module graph in a fresh process each time,
          // retaining global setup/teardown and IPC in the watching parent.
          const shared = options.isolation === "none" && options.watch ? batch.map(resolve) : undefined;
          if (shared) batch = batch.slice(0, 1);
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
                if (options.watch) dependencies.set(file, new Set([resolve(file)]));
                await executeFile(
                  file,
                  options,
                  (type, data) => {
                    if (type === "dependency") {
                      dependencies.get(file)?.add(data.file);
                      return;
                    }
                    if (index === first || type === "test:enqueue" || type === "test:dequeue") report(type, data);
                    else slot.events.push([type, data]);
                  },
                  running,
                  shared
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
          const watchers = new Map<string, ReturnType<typeof fs.watch>>();
          const changes = new Set<string>();
          let resume: (() => void) | undefined;
          const wake = () => resume?.();
          stream.once("close", wake);
          options.signal?.addEventListener("abort", wake, { once: true });
          const active = () => !stream.destroyed && !options.signal?.aborted;
          function refresh() {
            const dirs = new Set<string>([resolve(".")]);
            for (const file of files) dirs.add(path.dirname(resolve(file)));
            for (const paths of dependencies.values()) for (const dep of paths) dirs.add(path.dirname(dep));
            for (const [dir, watcher] of watchers) {
              if (dirs.has(dir)) continue;
              watcher.close();
              watchers.delete(dir);
            }
            for (const dir of dirs) {
              if (watchers.has(dir) || !fs.existsSync(dir)) continue;
              watchers.set(
                dir,
                fs.watch(dir, (_event: string, name: string) => {
                  changes.add(name ? path.resolve(dir, name) : dir);
                  wake();
                })
              );
            }
          }
          try {
            while (active()) {
              refresh();
              summarize();
              report("test:watch:drained", {});
              let batch: string[] = [];
              while (!batch.length && active()) {
                if (!changes.size)
                  await new Promise<void>((resolve) => {
                    resume = resolve;
                  });
                if (!active()) break;
                // Replacements often arrive as a remove/create pair.
                await new Promise<void>((resolve) => setTimeout(resolve, 40));
                const present = listFiles().filter((file) => fs.existsSync(resolve(file)));
                batch = present.filter((file) => {
                  if (!files.includes(file) || changes.has(resolve(file))) return true;
                  const paths = dependencies.get(file);
                  return paths && [...paths].some((dep) => changes.has(dep) || changes.has(path.dirname(dep)));
                });
                for (const file of files) if (!present.includes(file)) dependencies.delete(file);
                changes.clear();
                files = present;
                if (batch.length && options.isolation === "none") batch = files;
                refresh();
              }
              if (!active()) break;
              counts = { ...emptyCounts };
              success = true;
              started = performance.now();
              await run(batch);
            }
          } finally {
            for (const watcher of watchers.values()) watcher.close();
            stream.off("close", wake);
            options.signal?.removeEventListener("abort", wake);
          }
        }
      } finally {
        await teardown?.();
      }
      if (!options.watch || nested) summarize();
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
  const patterns: RegExp[] = [];
  const exclude: RegExp[] = [];
  function pattern(value: string) {
    const parsed = /^\/(.*)\/([a-z]*)$/.exec(value);
    return parsed ? new RegExp(parsed[1], parsed[2]) : new RegExp(value);
  }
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
      case "--test-shard": {
        const shard = value();
        const parts = /^(\d+)\/(\d+)$/.exec(shard);
        if (!parts)
          throw Object.assign(
            new TypeError(`The argument '--test-shard' must be in the form of <index>/<total>. Received '${shard}'`),
            { code: "ERR_INVALID_ARG_VALUE" }
          );
        options.shard = { index: Number(parts[1]), total: Number(parts[2]) };
        break;
      }
      case "--watch":
        options.watch = true;
        break;
      case "--test-only":
        options.only = true;
        break;
      case "--test-name-pattern":
        patterns.push(pattern(value()));
        options.testNamePatterns = patterns;
        break;
      case "--test-skip-pattern":
        exclude.push(pattern(value()));
        options.testSkipPatterns = exclude;
        break;
      case "--test-global-setup":
        options.globalSetupPath = value();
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
  if (!formats.length && !destinations.length) formats.push("spec");
  if (!destinations.length && formats.length === 1) destinations.push("stdout");
  if (formats.length !== destinations.length)
    throw Object.assign(
      new TypeError(
        `The argument '--test-reporter' must match the number of specified '--test-reporter-destination'. Received ${require("node:util").inspect(formats)}`
      ),
      {
        code: "ERR_INVALID_ARG_VALUE",
      }
    );
  return { options, reporters: formats.map((format, i) => ({ format, destination: destinations[i] })) };
}

export async function reportToDestinations(stream: Readable, reporters: Destination[]) {
  const { PassThrough } = require("node:stream");
  const formats = require("node:test/reporters");
  const fs = require("node:fs");
  stream.on("test:summary", ({ success }) => {
    if (!success && !process.exitCode) process.exitCode = 1;
  });
  // Attach every destination before importing the first custom reporter.
  const sources = reporters.map(() =>
    reporters.length === 1 ? stream : stream.pipe(new PassThrough({ objectMode: true }))
  );
  await Promise.all(
    reporters.map(async ({ format, destination }, index) => {
      let reporter = Object.hasOwn(formats, format) ? formats[format] : undefined;
      if (!reporter) {
        const loader = require("node:module").createRequire(process.cwd() + "/.test-reporter.cjs");
        let spec = format;
        if (!/^(file|node|data):/.test(format)) {
          try {
            spec = loader.resolve(format);
          } catch (error: any) {
            if (error.code === "MODULE_NOT_FOUND") error.code = "ERR_MODULE_NOT_FOUND";
            throw error;
          }
        }
        const mod = await import(spec);
        reporter = mod.default ?? mod;
      }
      const source = sources[index];
      const output = destination === "stdout" ? process.stdout : destination === "stderr" ? process.stderr : null;
      const fd = output ? undefined : fs.openSync(destination, "w");
      try {
        if (typeof reporter !== "function" && typeof reporter?.write !== "function") {
          throw Object.assign(new TypeError("A test reporter must be a transform or a function"), {
            code: "ERR_INVALID_ARG_TYPE",
          });
        }
        if (!Object.hasOwn(formats, format)) {
          // A reporter may finish without consuming its input. Stream
          // composition owns cancellation and propagates errors in both directions.
          const chunks = require("node:stream").compose(source, reporter);
          await new Promise<void>((resolve) => {
            chunks.on("data", (chunk: string | Uint8Array) => {
              if (output) {
                if (!output.write(chunk)) {
                  chunks.pause();
                  output.once("drain", () => chunks.resume());
                }
              } else fs.writeFileSync(fd, chunk);
            });
            chunks.once("end", resolve);
          });
          return;
        }
        const chunks = typeof reporter === "function" ? reporter(source) : source.pipe(reporter);
        for await (const chunk of chunks) {
          if (output) {
            await new Promise<void>((resolve, reject) => {
              output.write(chunk, (error?: Error | null) => (error ? reject(error) : resolve()));
            });
          } else {
            fs.writeFileSync(fd, chunk);
          }
        }
      } catch (error) {
        if (!Object.hasOwn(formats, format)) process.exitCode = 7;
        throw error;
      } finally {
        if (fd !== undefined) fs.closeSync(fd);
      }
    })
  );
}
