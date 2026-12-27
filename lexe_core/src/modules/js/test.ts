// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//
// Embedded `node:test` — incremental Node 24.3-compatible test runner.

import { AsyncLocalStorage } from "node:async_hooks";
import { assert, assertions, snapshot } from "./@lexe/test/node-assert";
import {
  child,
  localRun,
  cliOptions,
  reportToDestinations,
  compilePatterns,
  type Report,
  failure,
  filePath,
  runFiles,
  taskQueue,
  send,
} from "./@lexe/test/node-files";
import { MockTracker } from "./@lexe/test/node-mock";

export { assert, snapshot };
export const mock = new MockTracker();

export type TestOptions = {
  concurrency?: boolean | number;
  only?: boolean;
  skip?: boolean | string;
  todo?: boolean | string;
  plan?: number;
  timeout?: number;
  signal?: AbortSignal;
};

export type RunOptions = {
  concurrency?: boolean | number;
  timeout?: number;
  files?: string[];
  globPatterns?: string[];
  execArgv?: string[];
  argv?: string[];
  isolation?: "none" | "process";
  setup?: (stream: any) => unknown;
  globalSetupPath?: string;
  testNamePatterns?: string | RegExp | (string | RegExp)[];
  forceExit?: boolean;
  watch?: boolean;
  shard?: { index: number; total: number };
  cwd?: string;
  signal?: AbortSignal;
  only?: boolean;
};

export type RunResult = {
  pass: number;
  fail: number;
  skip: number;
  todo: number;
  failed: { name: string; error: unknown }[];
};

type TestFn = (
  t: TestContext,
  done?: (err?: unknown) => void
) => void | Promise<void>;

type HookFn = TestFn;

type TestCase = TestOptions & {
  name: string;
  fn?: TestFn;
  kind: "test" | "skip" | "todo" | "only";
};

type Suite = TestOptions & {
  name: string;
  kind: "suite" | "skip" | "todo" | "only";
  entries: (TestCase | Suite)[];
  parent?: Suite;
  context?: TestContext;
  ready?: Promise<void>;
  buildError?: unknown;
  before: HookFn[];
  after: HookFn[];
  beforeEach: HookFn[];
  afterEach: HookFn[];
};

type Scope = {
  concurrency?: number;
  result?: RunResult;
  patterns?: RegExp[];
  nesting: number;
  fullName: string;
  timeout: number;
  beforeEach: HookFn[];
  afterEach: HookFn[];
};

type Outcome = { status: "pass" | "fail" | "skip" | "todo"; error?: unknown };
function argType(message: string): never {
  throw Object.assign(new TypeError(message), { code: "ERR_INVALID_ARG_TYPE" });
}

function childLimit(setting: TestOptions["concurrency"], scope: Scope) {
  if (setting === true) return Infinity;
  if (setting === false) return 1;
  return setting ?? scope.concurrency ?? 1;
}

export class TestContext {
  #schedule?: ReturnType<typeof taskQueue>;
  readonly name: string;
  readonly fullName: string;
  readonly filePath = filePath;
  readonly #controller = new AbortController();
  readonly #scope: Scope;
  readonly #before: Promise<void>[] = [];
  readonly #after: HookFn[] = [];
  readonly #children: Promise<void>[] = [];
  #only = false;
  #mock?: MockTracker;
  #assert?: ReturnType<typeof assertions>;
  #plan?: number;
  #wait: number | boolean = false;
  #count = 0;
  #notify?: () => void;
  #failedChildren = 0;
  skipped: boolean | string = false;
  markedTodo: boolean | string = false;
  error?: unknown;
  passed = false;

  constructor(name: string, scope = rootScope()) {
    this.name = name;
    this.fullName = scope.fullName ? scope.fullName + " > " + name : name;
    this.#scope = {
      ...scope,
      beforeEach: scope.beforeEach.slice(),
      afterEach: scope.afterEach.slice(),
    };
  }

  get signal() {
    return this.#controller.signal;
  }
  get mock() {
    return (this.#mock ??= new MockTracker());
  }
  get assert() {
    return (this.#assert ??= assertions(this, () => this.#increment()));
  }

  diagnostic(message: string) {
    send("test:diagnostic", {
      nesting: this.#scope.nesting,
      message: String(message),
      level: "info",
    });
  }

  skip(message?: string) {
    this.skipped = message || true;
  }
  todo(message?: string) {
    this.markedTodo = message || true;
  }
  runOnly(value: boolean) {
    this.#only = value;
  }

  plan(count: number, options: { wait?: boolean | number } = {}) {
    if (typeof count !== "number")
      argType('The "count" argument must be of type number');
    if (!Number.isSafeInteger(count) || count < 0)
      throw new RangeError("Invalid plan count");
    if (!options || typeof options !== "object")
      argType('The "options" argument must be of type object');
    const wait = options.wait;
    if (
      wait !== undefined &&
      typeof wait !== "boolean" &&
      typeof wait !== "number"
    ) {
      argType(
        `The "options.wait" property must be one of type boolean or number. Received type ${typeof wait}`
      );
    }
    this.#plan = count;
    this.#wait = wait ?? false;
  }

  #increment() {
    if (++this.#count === this.#plan) this.#notify?.();
  }

  waitFor<T>(
    fn: () => T,
    options: { interval?: number; timeout?: number } = {}
  ): Promise<Awaited<T>> {
    if (typeof fn !== "function")
      argType('The "condition" argument must be of type function');
    if (!options || typeof options !== "object")
      argType('The "options" argument must be of type object');
    const { interval = 50, timeout = 1000 } = options;
    if (typeof interval !== "number")
      argType('The "options.interval" property must be of type number');
    if (typeof timeout !== "number")
      argType('The "options.timeout" property must be of type number');
    let retry: ReturnType<typeof setTimeout> | undefined;
    let deadline: ReturnType<typeof setTimeout>;
    let stopped = false;
    let cause: unknown;
    return new Promise<Awaited<T>>((resolve, reject) => {
      deadline = setTimeout(
        () => reject(new Error("waitFor() timed out", { cause })),
        timeout
      );
      async function check() {
        try {
          resolve(await fn());
        } catch (error) {
          cause = error;
          if (!stopped) retry = setTimeout(check, interval);
        }
      }
      check();
    }).finally(() => {
      stopped = true;
      clearTimeout(deadline);
      if (retry !== undefined) clearTimeout(retry);
    });
  }

  before(fn: HookFn) {
    const pending = runFn(fn, this.#scope.timeout, this);
    // A synchronous test can register and return before an async hook settles.
    pending.catch(() => {});
    this.#before.push(pending);
    return pending;
  }
  after(fn: HookFn) {
    this.#after.push(fn);
  }
  beforeEach(fn: HookFn) {
    this.#scope.beforeEach.push(fn);
  }
  afterEach(fn: HookFn) {
    this.#scope.afterEach.push(fn);
  }

  test(label: string | TestArg, fnOrOptions?: TestArg, optionsOrFn?: TestArg) {
    const { name, fn, options } = parseTestArgs(
      label,
      fnOrOptions,
      optionsOrFn
    );
    if (this.#only && !options.only) return Promise.resolve();
    this.#increment();
    const number = this.#children.length + 1;
    const before = Promise.all(this.#before);
    const schedule = (this.#schedule ??= taskQueue(this.#scope.concurrency ?? 1));
    const pending = schedule(async () => {
      await before;
      const scope = {
        ...this.#scope,
        nesting: this.#scope.nesting + 1,
        fullName: this.fullName,
      };
      const outcome = await runTestCase(
        { name, fn, kind: "test", ...options },
        scope,
        number
      );
      if (scope.result) {
        scope.result[outcome.status]++;
        if (outcome.status === "fail")
          scope.result.failed.push({ name, error: outcome.error });
      }
      if (outcome.status === "fail") this.#failedChildren++;
    });
    pending.catch(() => {});
    this.#children.push(pending);
    return pending;
  }

  async finish() {
    await Promise.all([...this.#before, ...this.#children]);
    if (this.#children.length)
      send("test:plan", {
        nesting: this.#scope.nesting + 1,
        count: this.#children.length,
      });
    if (this.#failedChildren)
      throw new Error(`${this.#failedChildren} subtest(s) failed`);
    if (this.#plan === undefined) return;
    if (this.#count < this.#plan && this.#wait) {
      const wait = this.#wait === true ? this.#scope.timeout : this.#wait;
      await runFn(
        () =>
          new Promise<void>((resolve) => {
            this.#notify = resolve;
          }),
        wait,
        this
      );
    }
    if (this.#count !== this.#plan) {
      throw new Error(
        `plan expected ${this.#plan} assertions but received ${this.#count}`
      );
    }
  }

  async cleanup() {
    try {
      await runHooks(this.#after, this.#scope.timeout, this);
    } finally {
      this.#mock?.reset();
      this.#controller.abort();
    }
  }
}

const DEFAULT_TIMEOUT_MS =
  parseInt((process.env as { TEST_TIMEOUT?: string }).TEST_TIMEOUT || "", 10) ||
  Infinity;

let root: Suite = createSuite("root", "suite");
const collecting = new AsyncLocalStorage<Suite>();
const currentSuite = () => collecting.getStore() ?? root;
function rootScope(timeout = child?.timeout ?? DEFAULT_TIMEOUT_MS): Scope {
  return { nesting: 0, fullName: "", timeout, beforeEach: [], afterEach: [] };
}
// During "lexe test" collection use the worker's existing suite tree so
// imports from node:test and globals share counts, timeouts and failures.
const collector = () => !localRun.getStore() && (globalThis as any)[Symbol.for("lexe.test.collector")];
let scheduled:
  | {
      timer: ReturnType<typeof setImmediate>;
      completed: Promise<void>;
      finish: () => void;
    }
  | undefined;

// Standalone scripts do not call run(). Schedule one run for the current
// registration turn. An explicit run() takes ownership of the same plan.
function schedule(): Promise<void> {
  if (!scheduled) {
    let finish!: () => void;
    const completed = new Promise<void>((resolve) => {
      finish = resolve;
    });
    const timer = setImmediate(async () => {
      try {
        if (!child && process.execArgv.some(arg => arg === "--test-force-exit" || arg.startsWith("--test-reporter"))) {
          const { options, reporters } = cliOptions();
          const stream = runFiles({ isolation: "none", files: [] }, async (_, __, report) => {
            await localRun.run({ report, file: filePath }, () => runPlan());
          });
          await reportToDestinations(stream, reporters);
          if (options.forceExit) process.exit(process.exitCode || 0);
          return;
        }
        const result = await run();
        if (child?.forceExit) process.exit(process.exitCode || 0);
        if (!child) {
          for (const { name, error } of result.failed) {
            if (error instanceof Error && Object.keys(error).length) {
              const head = error.name + ": " + error.message;
              console.log("not ok -", name, error.stack?.startsWith("    at ") ? head + "\n" + error.stack : error.stack || head);
              console.log({ ...error });
            } else {
              console.log("not ok -", name, error);
            }
          }
          console.log("# tests", result.pass + result.fail + result.skip + result.todo);
          console.log("# pass", result.pass);
          console.log("# fail", result.fail);
          console.log("# skipped", result.skip);
          console.log("# todo", result.todo);
        }
      } catch (error) {
        process.exitCode = 1;
        console.error(error);
      }
    });
    scheduled = { timer, completed, finish };
  }
  return scheduled.completed;
}

function takePlan() {
  const task = scheduled;
  if (task) clearImmediate(task.timer);
  scheduled = undefined;
  const plan = root;
  root = createSuite("root", "suite");
  return { plan, task };
}

function createSuite(name: string, kind: Suite["kind"]): Suite {
  return {
    name,
    kind,
    entries: [],
    before: [],
    after: [],
    beforeEach: [],
    afterEach: [],
  };
}

type TestArg = TestFn | TestOptions;
function parseTestArgs(
  name: string | TestArg,
  first?: TestArg,
  second?: TestArg
) {
  if (typeof name !== "string") {
    second = first;
    first = name;
  }
  const fn =
    typeof first === "function"
      ? first
      : typeof second === "function"
        ? second
        : undefined;
  const options =
    (typeof first === "object"
      ? first
      : typeof second === "object"
        ? second
        : undefined) ?? {};
  const { timeout, concurrency } = options;
  if (timeout != null && timeout !== Infinity) {
    if (typeof timeout !== "number") argType('The "options.timeout" property must be of type number');
    if (!(timeout >= 0 && timeout <= 0x7fffffff))
      throw Object.assign(new RangeError('The value of "options.timeout" is out of range'), { code: "ERR_OUT_OF_RANGE" });
  }
  if (concurrency != null && typeof concurrency !== "boolean") {
    if (typeof concurrency !== "number") argType('The "options.concurrency" property must be one of type boolean or number');
    if (!Number.isInteger(concurrency) || concurrency < 1 || concurrency > 0xffffffff)
      throw Object.assign(new RangeError('The value of "options.concurrency" is out of range'), { code: "ERR_OUT_OF_RANGE" });
  }
  return {
    name: typeof name === "string" ? name : fn?.name || "<anonymous>",
    fn,
    options,
  };
}

function collectorScope(suite: Suite): Scope {
  const scope = suite.parent ? collectorScope(suite.parent) : rootScope();
  return {
    nesting: scope.nesting + (suite.parent ? 1 : 0),
    fullName: suite.context?.fullName ?? "",
    beforeEach: [...scope.beforeEach, ...suite.beforeEach],
    afterEach: [...suite.afterEach, ...scope.afterEach],
    timeout: suite.timeout ?? scope.timeout,
  };
}

function registerTest(
  label: string | TestArg,
  fnOrOptions?: TestArg,
  optionsOrFn?: TestArg,
  kind: TestCase["kind"] = "test"
): Promise<void> {
  const { name, fn, options } = parseTestArgs(label, fnOrOptions, optionsOrFn);
  const entry: TestCase = {
    name,
    fn,
    kind,
    ...options,
  };
  if (options.skip) entry.kind = "skip";
  if (options.todo) entry.kind = "todo";
  if (options.only) entry.kind = "only";
  const target = collector();
  const suite = currentSuite();
  if (target) {
    const register =
      entry.kind === "only"
        ? target.test.only
        : entry.kind === "skip" || entry.kind === "todo" || !fn
          ? target.test.skip
          : target.test;
    register(
      name,
      async () => {
        const outcome = await runTestCase(entry, collectorScope(suite), 1);
        if (outcome.status === "fail") throw outcome.error;
      },
      entry.timeout
    );
    return Promise.resolve();
  }
  suite.entries.push(entry);
  return suite === root ? schedule() : Promise.resolve();
}

function registerSuite(
  label: string | TestArg,
  fnOrOptions?: TestArg,
  callback?: TestFn,
  kind: Suite["kind"] = "suite"
): void {
  const { name, fn, options } = parseTestArgs(label, fnOrOptions, callback);
  if (options?.skip) kind = "skip";
  else if (options?.todo) kind = "todo";
  else if (options?.only) kind = "only";
  const target = collector();
  const suite = Object.assign(createSuite(name, kind), options);
  const parent = currentSuite();
  const scope = rootScope(suite.timeout);
  scope.fullName = parent.context?.fullName ?? "";
  const context = (suite.context = new TestContext(name, scope));
  const collect = () => collecting.run(suite, () => fn?.call(context, context));
  if (target) {
    suite.parent = parent;
    const register =
      kind === "only"
        ? target.describe.only
        : kind === "skip" || kind === "todo"
          ? target.describe.skip
          : target.describe;
    register(name, async () => {
      await collect();
      target.afterAll(() => context.cleanup());
    });
    return;
  }
  parent.entries.push(suite);
  if (kind !== "skip") {
    // Keep registrations after await attached to this suite. Siblings can
    // finish loading in any order without changing the declaration order.
    try {
      const value = collect();
      suite.ready = Promise.resolve(value).catch((error) => {
        suite.buildError = error;
      });
    } catch (error) {
      suite.buildError = error;
    }
  }
  if (parent === root) schedule();
}

async function prepare(suite: Suite) {
  await suite.ready;
  await Promise.all(
    suite.entries.filter((e): e is Suite => "entries" in e).map(prepare)
  );
}

function hasOnly(entry: Suite | TestCase): boolean {
  return (
    entry.kind === "only" || ("entries" in entry && entry.entries.some(hasOnly))
  );
}

async function runHooks(hooks: HookFn[], timeout: number, ctx: TestContext) {
  for (const hook of hooks) await runFn(hook, timeout, ctx);
}

// A never-settling test without a deadline must not succeed just because
// there is no work left to keep the event loop alive.
const pendingTests = new Set<(reason: Error) => void>();
function cancelPending() {
  for (const reject of pendingTests)
    reject(new Error("Promise resolution is still pending but the event loop has already resolved"));
}
const deadline = setTimeout;
const cancelDeadline = clearTimeout;

async function runFn(
  fn: TestFn,
  timeout: number,
  ctx: TestContext,
  signal?: AbortSignal
) {
  if (signal?.aborted) throw signal.reason;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let abort: (() => void) | undefined;
  let pending: ((reason: Error) => void) | undefined;
  try {
    const cancelled = new Promise<never>((_, reject) => {
      if (Number.isFinite(timeout)) {
        timer = deadline(
          () => reject(new Error(`Timeout after ${timeout}ms`)),
          timeout
        );
      } else {
        if (!pendingTests.size) process.on("beforeExit", cancelPending);
        pendingTests.add(pending = reject);
      }
      if (signal) {
        abort = () => reject(signal.reason);
        signal.addEventListener("abort", abort, { once: true });
      }
    });
    // Use arity for callback detection. Parameter names change during bundling.
    const result =
      fn.length < 2
        ? fn.call(ctx, ctx)
        : new Promise<void>((resolve, reject) => {
            const ret = fn.call(ctx, ctx, (error) =>
              error ? reject(error) : resolve()
            );
            if (ret && typeof ret.then === "function") {
              reject(
                new Error(
                  "Test function returned a Promise and used done() callback"
                )
              );
            }
          });
    await Promise.race([result, cancelled]);
  } finally {
    if (timer !== undefined) cancelDeadline(timer);
    if (pending && pendingTests.delete(pending) && !pendingTests.size)
      process.off("beforeExit", cancelPending);
    if (abort) signal?.removeEventListener("abort", abort);
  }
}

function start(
  name: string,
  scope: Scope,
  testNumber: number,
  type: "suite" | "test"
) {
  const nesting = scope.nesting;
  const data = { name, nesting, type };
  send("test:enqueue", data);
  send("test:dequeue", data);
  send("test:start", { name, nesting });
  const started = performance.now();
  return (
    outcome: Outcome,
    skip?: boolean | string,
    todo?: boolean | string
  ) => {
    const failed = outcome.status === "fail";
    const details = {
      type,
      duration_ms: performance.now() - started,
      error: failed
        ? failure(
            outcome.error,
            type === "suite" ? "subtestsFailed" : "testCodeFailure"
          )
        : undefined,
    };
    send(failed ? "test:fail" : "test:pass", {
      name,
      nesting,
      testNumber,
      details,
      skip: skip || undefined,
      todo: skip ? undefined : todo || undefined,
    });
    return outcome;
  };
}

async function runTestCase(
  entry: TestCase,
  scope: Scope,
  number: number
): Promise<Outcome> {
  const report = start(entry.name, scope, number, "test");
  if (entry.kind === "skip" || entry.skip)
    return report({ status: "skip" }, entry.skip || true);
  const timeout = entry.timeout ?? scope.timeout;
  const ctx = new TestContext(entry.name, { ...scope, timeout, concurrency: childLimit(entry.concurrency, scope) });
  if (entry.todo || entry.kind === "todo") ctx.markedTodo = entry.todo || true;
  try {
    try {
      if (entry.plan !== undefined) ctx.plan(entry.plan);
      await runHooks(scope.beforeEach, timeout, ctx);
      if (entry.fn) await runFn(entry.fn, timeout, ctx, entry.signal);
      await ctx.finish();
      ctx.passed = true;
    } catch (error) {
      ctx.error = error;
      throw error;
    } finally {
      try {
        await runHooks(scope.afterEach, timeout, ctx);
      } finally {
        await ctx.cleanup();
      }
    }
  } catch (error) {
    if (!ctx.markedTodo) return report({ status: "fail", error });
  }
  if (ctx.skipped) return report({ status: "skip" }, ctx.skipped);
  if (ctx.markedTodo) return report({ status: "todo" }, false, ctx.markedTodo);
  return report({ status: "pass" });
}

async function runSuite(
  suite: Suite,
  scope: Scope,
  only: boolean,
  result: RunResult,
  number = 0
) {
  const report = number ? start(suite.name, scope, number, "suite") : undefined;
  if (suite.kind === "skip" || suite.kind === "todo") {
    result[suite.kind]++;
    report?.(
      { status: suite.kind },
      suite.skip || suite.kind === "skip",
      suite.todo || suite.kind === "todo"
    );
    return;
  }
  const timeout = suite.timeout ?? scope.timeout;
  const ctx = suite.context ?? new TestContext(suite.name, scope);
  const nested: Scope = {
    result,
    patterns: scope.patterns,
    concurrency: childLimit(suite.concurrency, scope),
    timeout,
    nesting: scope.nesting + (number ? 1 : 0),
    fullName: number ? ctx.fullName : "",
    beforeEach: [...scope.beforeEach, ...suite.beforeEach],
    afterEach: [...suite.afterEach, ...scope.afterEach],
  };
  const failures = result.fail;
  let index = 0;
  try {
    try {
      if (suite.buildError !== undefined) throw suite.buildError;
      await runHooks(suite.before, timeout, ctx);
      const schedule = taskQueue(nested.concurrency!);
      const entries: Promise<void>[] = [];
      for (const entry of suite.entries) {
        if (only && !hasOnly(entry)) continue;
        if (scope.patterns?.length && !("entries" in entry)) {
          const full = nested.fullName ? nested.fullName + " " + entry.name : entry.name;
          if (!scope.patterns.some(re => {
            re.lastIndex = 0;
            return re.test(full);
          })) continue;
        }
        const number = ++index;
        entries.push(schedule(async () => {
          if ("entries" in entry) {
            // A failure in a parallel sibling must not fail this suite.
            const childResult: RunResult = { pass: 0, fail: 0, skip: 0, todo: 0, failed: [] };
            await runSuite(entry, nested, only && entry.kind !== "only", childResult, number);
            for (const key of ["pass", "fail", "skip", "todo"] as const) result[key] += childResult[key];
            for (const failure of childResult.failed) result.failed.push(failure);
          } else {
            const outcome = await runTestCase(entry, nested, number);
            result[outcome.status]++;
            if (outcome.status === "fail")
              result.failed.push({ name: entry.name, error: outcome.error });
          }
        }));
      }
      await Promise.all(entries);
    } finally {
      try {
        await runHooks(suite.after, timeout, ctx);
      } finally {
        await ctx.cleanup();
      }
    }
  } catch (error) {
    result.fail++;
    result.failed.push({ name: suite.name, error });
    if (report) report({ status: "fail", error });
    else start(suite.name, scope, ++index, "test")({ status: "fail", error });
    return;
  }
  if (report) {
    send("test:plan", { nesting: nested.nesting, count: index });
    const failed = result.fail - failures;
    report(
      failed
        ? { status: "fail", error: new Error(`${failed} subtest(s) failed`) }
        : { status: "pass" }
    );
  }
}

async function runPlan(options?: RunOptions): Promise<RunResult> {
  const { plan, task } = takePlan();
  const result: RunResult = { pass: 0, fail: 0, skip: 0, todo: 0, failed: [] };
  try {
    await prepare(plan);
    const only = options?.only ?? child?.only ?? hasOnly(plan);
    const scope = rootScope(options?.timeout);
    scope.patterns = child?.patterns?.map(([source, flags]) => new RegExp(source, flags));
    await runSuite(plan, scope, only, result);
    if (result.fail > 0) process.exitCode = 1;
    return result;
  } finally {
    task?.finish();
  }
}

// Collect all files in one scope without consuming the caller's test plan.
async function runLocal(files: string[], options: RunOptions, report: Report) {
  const plan = createSuite("<root>", "suite");
  const scope = rootScope(options.timeout);
  scope.patterns = compilePatterns(options.testNamePatterns);
  plan.context = new TestContext(plan.name, scope);
  await localRun.run({ report }, () => collecting.run(plan, async () => {
    for (const file of files) {
      if (options.signal?.aborted) break;
      try {
        await localRun.run({ report, file }, async () => {
          await import(require("node:url").pathToFileURL(file).href);
        });
      } catch (error) {
        report("test:fail", { file, name: file, nesting: 0,
          details: { type: "test", duration_ms: 0, error: failure(error) } });
      }
    }
    await prepare(plan);
    await runSuite(plan, scope, options.only ?? hasOnly(plan),
      { pass: 0, fail: 0, skip: 0, todo: 0, failed: [] });
  }));
}

// Keep the explicit in-process summary API for Lexe's existing callers.
export function run(
  options: RunOptions
): ReturnType<typeof runFiles>;
export function run(): Promise<RunResult>;
export function run(options?: RunOptions) {
  if (options !== undefined) return runFiles(options, runLocal);
  return runPlan();
}

export function test(
  name: string | TestArg,
  fnOrOptions?: TestFn | TestOptions,
  optionsOrFn?: TestFn | TestOptions
): Promise<void> {
  return registerTest(name, fnOrOptions, optionsOrFn, "test");
}

export function suite(
  name: string | TestArg,
  fnOrOptions?: TestArg,
  callback?: TestFn
): void {
  registerSuite(name, fnOrOptions, callback);
}

export const describe = suite;

export const it = test;

function hook(
  name: keyof Pick<Suite, "before" | "after" | "beforeEach" | "afterEach">
) {
  return (fn: HookFn) => {
    const target = collector();
    const suite = currentSuite();
    if (name === "before" && localRun.getStore() && suite.name === "<root>") {
      const started = runFn(fn, suite.timeout ?? DEFAULT_TIMEOUT_MS, suite.context!);
      suite.ready = Promise.all([suite.ready, started]).then(() => {}, error => { suite.buildError = error; });
    } else if (target && (name === "before" || name === "after")) {
      const ctx = suite.context ?? new TestContext(suite.name);
      target[name === "before" ? "beforeAll" : "afterAll"](() =>
        runFn(fn, suite.timeout ?? DEFAULT_TIMEOUT_MS, ctx)
      );
    } else suite[name].push(fn);
  };
}

export const before = hook("before");
export const after = hook("after");
export const beforeEach = hook("beforeEach");
export const afterEach = hook("afterEach");

function defineTestVariant(kind: TestCase["kind"]) {
  return (
    name: string | TestArg,
    fnOrOptions?: TestFn | TestOptions,
    optionsOrFn?: TestFn | TestOptions
  ) => registerTest(name, fnOrOptions, optionsOrFn, kind);
}

function defineSuiteVariant(kind: Suite["kind"]) {
  return (...args: Parameters<typeof suite>) =>
    registerSuite(args[0], args[1], args[2], kind);
}

export const skip = (test.skip = defineTestVariant("skip"));
export const todo = (test.todo = defineTestVariant("todo"));
export const only = (test.only = defineTestVariant("only"));
describe.skip = defineSuiteVariant("skip");
describe.only = defineSuiteVariant("only");
describe.todo = defineSuiteVariant("todo");
suite.skip = describe.skip;
suite.only = describe.only;

/** Reset plan between programmatic `run()` calls in the same isolate (tests). */
export function __resetTestPlanForTests(): void {
  takePlan().task?.finish();
}

// The Node-compatible CLI owns one run of the selected files. Lexe's
// separate `test` subcommand continues to use its existing test collector.
Object.defineProperty(test, Symbol.for("lexe.test.cli"), {
  async value() {
    try {
      const { options, reporters } = cliOptions();
      options.concurrency = options.isolation === "none" ? 1 : options.concurrency ?? true;
      const files = process.argv.slice(1);
      if (files.length) options.files = files;
      require("node:util").debuglog("test_runner")("test runner configuration: %o", {
        concurrency: options.concurrency,
        timeout: options.timeout ?? Infinity,
        isolation: options.isolation ?? "process",
        files,
      });
      await reportToDestinations(run(options), reporters);
    } catch (error) {
      process.exitCode = 1;
      console.error(error);
    }
  },
});

export default test;
