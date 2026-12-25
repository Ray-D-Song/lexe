// SPDX-License-Identifier: Apache-2.0
import type { RunOptions } from "../../test";
import type { Readable } from "node:stream";

type EventData = Record<string, any>;
export type Report = (type: string, data: EventData) => void;
type ChildOptions = {
  file: string;
  prefix: string;
  timeout?: number;
  only: boolean;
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

export function send(type: string, data: EventData) {
  if (child)
    process.stdout.write(child.prefix + JSON.stringify({ type, data }) + "\n");
}

export function failure(error: any, failureType = "testCodeFailure") {
  return {
    message: error?.message ?? String(error),
    stack: error?.stack,
    code: "ERR_TEST_FAILURE",
    failureType,
  };
}

function executeFile(
  file: string,
  options: RunOptions,
  report: Report,
  stream: Readable
) {
  const { spawn } = require("node:child_process");
  const { resolve } = require("node:path");
  const context: ChildOptions = {
    file: entryPath(resolve(options.cwd ?? process.cwd(), file)),
    prefix: "\x1elexe-" + Math.random().toString(36).slice(2) + ":",
    only: options.only === true,
    timeout: options.timeout,
  };
  const { prefix } = context;
  return new Promise<void>((done, reject) => {
    const proc = spawn(process.execPath, [context.file], {
      cwd: options.cwd,
      env: {
        ...process.env,
        NODE_TEST_CONTEXT: "child-v8",
        LEXE_TEST_CONTEXT: JSON.stringify(context),
      },
      stdio: ["ignore", "pipe", "pipe"],
      timeout: options.timeout,
      signal: options.signal,
    });
    const stop = () => proc.kill();
    stream.once("close", stop);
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
      stream.off("close", stop);
      stdout(buffered);
      // A file can fail before it registers a test, or be an ordinary script.
      // Do not double-count a non-zero exit caused by a reported test failure.
      const failed = error || code !== 0 || signal;
      if (!completed || (failed && !failureSeen)) {
        const data = { file: context.file, name: file, line: 1, column: 1, nesting: 0 };
        report("test:start", data);
        const details: EventData = { type: "test" };
        if (failed) {
          details.error = failure(
            error ?? new Error(`test failed (${signal ?? code})`),
            "testCodeFailure"
          );
          Object.assign(details.error, { exitCode: code, signal });
        }
        report(failed ? "test:fail" : "test:pass", { ...data, details });
      }
      done();
    });
  });
}

export function runFiles(options: RunOptions & { files: string[] }): Readable {
  if (
    !Array.isArray(options.files) ||
    options.files.some((file) => typeof file !== "string")
  ) {
    throw new TypeError("files must be an array of file names");
  }
  const { Readable } = require("node:stream");
  const stream = new Readable({ objectMode: true, read() {} });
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
        data.details.error = Object.assign(
          new Error(err.message, { cause }),
          err
        );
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
      for (const file of nested ? [] : options.files) {
        if (stream.destroyed) return;
        await executeFile(file, options, report, stream);
      }
      report("test:plan", { nesting: 0, count: counts.topLevel });
      report("test:summary", {
        success,
        counts,
        duration_ms: performance.now() - started,
      });
      stream.push(null);
    } catch (error) {
      stream.destroy(error);
    }
  });
  return stream;
}
