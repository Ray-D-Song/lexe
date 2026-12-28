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
  cliFiles,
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
Object.defineProperties(test, {
  assert: { configurable: true, enumerable: true, get: () => assert },
  mock: { configurable: true, enumerable: true, get: () => mock },
  snapshot: { configurable: true, enumerable: true, get: () => snapshot },
});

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
  testSkipPatterns?: RunOptions["testNamePatterns"];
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

type TestFn = (t: TestContext, done?: (err?: unknown) => void) => void | Promise<void>;

type HookFn = TestFn;

type TestCase = TestOptions & {
  name: string;
  fn?: TestFn;
  complete?: () => void;
  location?: Location;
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
  exclude?: RegExp[];
  nesting: number;
  emit?: Report;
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

// A context belongs to one scheduled test. It isn't a public constructor.
export type { TestContext };
class TestContext {
  #schedule?: ReturnType<typeof taskQueue>;
  #order?: ReturnType<typeof orderedEvents>;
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
    (this.#scope.emit ?? send)("test:diagnostic", {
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
    if (typeof count !== "number") argType('The "count" argument must be of type number');
    if (!Number.isSafeInteger(count) || count < 0) throw new RangeError("Invalid plan count");
    if (!options || typeof options !== "object") argType('The "options" argument must be of type object');
    const wait = options.wait;
    if (wait !== undefined && typeof wait !== "boolean" && typeof wait !== "number") {
      argType(`The "options.wait" property must be one of type boolean or number. Received type ${typeof wait}`);
    }
    this.#plan = count;
    this.#wait = wait ?? false;
  }

  #increment() {
    if (++this.#count === this.#plan) this.#notify?.();
  }

  waitFor<T>(fn: () => T, options: { interval?: number; timeout?: number } = {}): Promise<Awaited<T>> {
    if (typeof fn !== "function") argType('The "condition" argument must be of type function');
    if (!options || typeof options !== "object") argType('The "options" argument must be of type object');
    const { interval = 50, timeout = 1000 } = options;
    if (typeof interval !== "number") argType('The "options.interval" property must be of type number');
    if (typeof timeout !== "number") argType('The "options.timeout" property must be of type number');
    let retry: ReturnType<typeof setTimeout> | undefined;
    let deadline: ReturnType<typeof setTimeout>;
    let stopped = false;
    let cause: unknown;
    return new Promise<Awaited<T>>((resolve, reject) => {
      deadline = setTimeout(() => reject(new Error("waitFor() timed out", { cause })), timeout);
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
    const { name, fn, options } = parseTestArgs(label, fnOrOptions, optionsOrFn);
    if (this.#only && !options.only) return Promise.resolve();
    this.#increment();
    const number = this.#children.length + 1;
    const before = Promise.all(this.#before);
    const slot = (this.#order ??= orderedEvents(this.#scope.emit))();
    const schedule = (this.#schedule ??= taskQueue(this.#scope.concurrency ?? 1));
    const pending = schedule(async () => {
      await before;
      const scope = {
        ...this.#scope,
        emit: slot.emit,
        nesting: this.#scope.nesting + 1,
        fullName: this.fullName,
      };
      const outcome = await runTestCase({ name, fn, kind: "test", ...options, location: location() }, scope, number);
      if (scope.result) {
        scope.result[outcome.status]++;
        if (outcome.status === "fail") scope.result.failed.push({ name, error: outcome.error });
      }
      if (outcome.status === "fail") this.#failedChildren++;
    });
    pending.then(slot.done, slot.done);
    this.#children.push(pending);
    return pending;
  }

  async finish(owner?: Activity) {
    await Promise.all([...this.#before, ...this.#children]);
    if (this.#children.length)
      (this.#scope.emit ?? send)("test:plan", {
        nesting: this.#scope.nesting + 1,
        count: this.#children.length,
      });
    if (this.#failedChildren) throw new SubtestsFailed(this.#failedChildren);
    if (this.#plan === undefined) return;
    if (this.#count < this.#plan && this.#wait) {
      const wait = this.#wait === true ? this.#scope.timeout : this.#wait;
      await runFn(
        () =>
          new Promise<void>((resolve) => {
            this.#notify = resolve;
          }),
        wait,
        this,
        undefined,
        owner
      );
    }
    if (this.#count !== this.#plan) {
      throw new Error(`plan expected ${this.#plan} assertions but received ${this.#count}`);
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

const DEFAULT_TIMEOUT_MS = parseInt((process.env as { TEST_TIMEOUT?: string }).TEST_TIMEOUT || "", 10) || Infinity;

let root: Suite = createSuite("root", "suite");
const collecting = new AsyncLocalStorage<Suite>();
let standalone: Suite | undefined;
const currentSuite = () => collecting.getStore() ?? standalone ?? root;
function rootScope(timeout = child?.timeout ?? DEFAULT_TIMEOUT_MS): Scope {
  return { nesting: 0, fullName: "", timeout, beforeEach: [], afterEach: [] };
}
// During "lexe test" collection use the worker's existing suite tree so
// imports from node:test and globals share counts, timeouts and failures.
const collector = () => !localRun.getStore() && (globalThis as any)[Symbol.for("lexe.test.collector")];
let scheduled: ReturnType<typeof setImmediate> | undefined;

// Explicit run() and the CLI can claim a registration turn before this fires.
function schedule() {
  scheduled ??= setImmediate(async () => {
    try {
      monitorActivity();
      if (child) {
        const started = performance.now();
        const result = await runPlan({}, true);
        send("test:summary", {
          success: !result.fail,
          duration_ms: performance.now() - started,
          counts: {
            tests: result.pass + result.fail + result.skip + result.todo,
            passed: result.pass,
            failed: result.fail,
            skipped: result.skip,
            todo: result.todo,
          },
        });
        if (child.forceExit) process.exit(process.exitCode || 0);
      } else {
        const { options, reporters } = cliOptions();
        const stream = runFiles({ ...options, isolation: "none", files: [] }, async (_, __, report) => {
          await localRun.run({ report, file: filePath }, () => runPlan(options, true));
        });
        await reportToDestinations(stream, reporters);
        if (options.forceExit) process.exit(process.exitCode || 0);
      }
    } catch (error) {
      if (!process.exitCode) process.exitCode = 1;
      console.error(error);
    }
  });
}

function takePlan() {
  if (scheduled != null) clearImmediate(scheduled);
  scheduled = undefined;
  const plan = root;
  root = createSuite("root", "suite");
  return plan;
}

function completePlan(plan: Suite) {
  for (const entry of plan.entries) {
    if (!("entries" in entry)) entry.complete?.();
  }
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
function parseTestArgs(name: string | TestArg, first?: TestArg, second?: TestArg) {
  if (typeof name !== "string") {
    second = first;
    first = name;
  }
  const fn = typeof first === "function" ? first : typeof second === "function" ? second : undefined;
  const supplied = typeof first === "object" ? first : typeof second === "object" ? second : undefined;
  const options: TestOptions = Object.assign(Object.create(null), supplied);
  const { timeout, concurrency, signal } = options;
  if (signal !== undefined && (typeof signal?.aborted !== "boolean" || typeof signal.addEventListener !== "function"))
    argType('The "options.signal" property must be an instance of AbortSignal');
  if (timeout != null && timeout !== Infinity) {
    if (typeof timeout !== "number") argType('The "options.timeout" property must be of type number');
    if (!(timeout >= 0 && timeout <= 0x7fffffff))
      throw Object.assign(new RangeError('The value of "options.timeout" is out of range'), {
        code: "ERR_OUT_OF_RANGE",
      });
  }
  if (concurrency != null && typeof concurrency !== "boolean") {
    if (typeof concurrency !== "number")
      argType('The "options.concurrency" property must be one of type boolean or number');
    if (!Number.isInteger(concurrency) || concurrency < 1 || concurrency > 0xffffffff)
      throw Object.assign(new RangeError('The value of "options.concurrency" is out of range'), {
        code: "ERR_OUT_OF_RANGE",
      });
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
    location: location(),
  };
  if (options.skip || options.skip === "") entry.kind = "skip";
  else if (options.todo || options.todo === "") entry.kind = "todo";
  else if (options.only) entry.kind = "only";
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
  if (suite === root) schedule();
  if (suite !== root && suite !== standalone) return Promise.resolve();
  return new Promise<void>((resolve) => {
    entry.complete = resolve;
  });
}

function registerSuite(
  label: string | TestArg,
  fnOrOptions?: TestArg,
  callback?: TestFn,
  kind: Suite["kind"] = "suite"
): void {
  const { name, fn, options } = parseTestArgs(label, fnOrOptions, callback);
  if (options.skip || options.skip === "") kind = "skip";
  else if (options.todo || options.todo === "") kind = "todo";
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
  await Promise.all(suite.entries.filter((e): e is Suite => "entries" in e).map(prepare));
}

function hasOnly(entry: Suite | TestCase): boolean {
  return entry.kind === "only" || ("entries" in entry && entry.entries.some(hasOnly));
}

async function runHooks(hooks: HookFn[], timeout: number, ctx: TestContext) {
  for (const hook of hooks) await runFn(hook, timeout, ctx);
}

// A never-settling test without a deadline must not succeed just because
// there is no work left to keep the event loop alive.
type Location = { file: string; line: number; column: number };
type Activity = { name: string; loc?: Location; error?: unknown; reject?: (error: unknown) => void };
const hooks = new WeakMap<TestFn, Activity>();
const activity = new AsyncLocalStorage<Activity>();
let monitoring = false;

function location(): Location | undefined {
  const stack = new Error().stack;
  if (typeof stack !== "string") return;
  const match = /\(((?:file:\/\/|[A-Za-z]:[\\/]|\/).+?):(\d+):(\d+)\)/.exec(stack);
  if (!match) return;
  const file = match[1].startsWith("file:") ? require("node:url").fileURLToPath(match[1]) : match[1];
  return { file, line: Number(match[2]), column: Number(match[3]) };
}

// Only a CLI-owned plan owns process-wide errors. Keep the async context
// alive for timers and rejections even after the original test has settled.
function monitorActivity() {
  if (monitoring) return;
  monitoring = true;
  function onError(error: unknown, origin: string) {
    const owner = activity.getStore();
    if (!owner) throw error;
    if (owner.reject) {
      owner.error = error;
      return owner.reject(error);
    }
    process.exitCode = 1;
    const loc = owner.loc;
    const at = loc ? ` at ${loc.file}:${loc.line}:${loc.column}` : "";
    const message = `Error: ${owner.name}${at} generated asynchronous activity after the test ended. ${origin}: ${error}`;
    if (child) send("test:diagnostic", { message, level: "error", nesting: 0 });
    else console.log(message);
  }
  process.on("uncaughtException", onError);
  process.on("unhandledRejection", (error) => onError(error, "unhandledRejection"));
}

class TestTimeout extends Error {}
class SubtestsFailed extends Error {
  constructor(count: number) {
    super(`${count} subtest${count === 1 ? "" : "s"} failed`);
  }
}
const pendingTests = new Set<(reason: Error) => void>();
function cancelPending() {
  for (const reject of pendingTests)
    reject(new Error("Promise resolution is still pending but the event loop has already resolved"));
}
const deadline = setTimeout;
const cancelDeadline = clearTimeout;

async function runFn(fn: TestFn, timeout: number, ctx: TestContext, signal?: AbortSignal, owner?: Activity) {
  if (signal?.aborted) throw signal.reason;
  const hook = hooks.get(fn);
  if (hook) owner = { ...hook };
  let timer: ReturnType<typeof setTimeout> | undefined;
  let abort: (() => void) | undefined;
  let pending: ((reason: Error) => void) | undefined;
  try {
    const cancelled = new Promise<never>((_, reject) => {
      if (owner) owner.reject = reject;
      if (Number.isFinite(timeout)) {
        timer = deadline(() => reject(new TestTimeout(`test timed out after ${timeout}ms`)), timeout);
      } else {
        if (!pendingTests.size) process.on("beforeExit", cancelPending);
        pendingTests.add((pending = reject));
      }
      if (signal) {
        abort = () => reject(signal.reason);
        signal.addEventListener("abort", abort, { once: true });
      }
    });
    // Use arity for callback detection. Parameter names change during bundling.
    const invoke = () =>
      fn.length < 2
        ? fn.call(ctx, ctx)
        : new Promise<void>((resolve, reject) => {
            const ret = fn.call(ctx, ctx, (error) => (error ? reject(error) : resolve()));
            if (ret && typeof ret.then === "function") {
              reject(new Error("Test function returned a Promise and used done() callback"));
            }
          });
    const result = owner && monitoring ? activity.run(owner, invoke) : invoke();
    await Promise.race([result, cancelled]);
    // A planned assertion increments its counter before it can throw. A
    // synchronous error from that turn takes precedence over the wakeup.
    if (owner && Object.hasOwn(owner, "error")) throw owner.error;
  } finally {
    if (owner) owner.reject = undefined;
    if (timer !== undefined) cancelDeadline(timer);
    if (pending && pendingTests.delete(pending) && !pendingTests.size) process.off("beforeExit", cancelPending);
    if (abort) signal?.removeEventListener("abort", abort);
  }
}

// Siblings may finish in parallel. Flush public test results in declaration
// order while allowing scheduling and completion events to pass through.
function orderedEvents(deliver: Report = send) {
  type Slot = { events: Parameters<Report>[]; ready: boolean };
  const pending: Slot[] = [];
  return () => {
    const slot: Slot = { events: [], ready: false };
    pending.push(slot);
    return {
      emit(type: string, data: Record<string, any>) {
        if (pending[0] === slot || slot.ready) deliver(type, data);
        else slot.events.push([type, data]);
      },
      done() {
        slot.ready = true;
        while (pending[0]?.ready) {
          pending.shift();
          const next = pending[0];
          if (!next) break;
          for (const args of next.events) deliver(...args);
          next.events.length = 0;
        }
      },
    };
  };
}

function start(name: string, scope: Scope, testNumber: number, type: "suite" | "test", loc?: Location) {
  const nesting = scope.nesting;
  const data = { name, nesting, type, ...loc };
  send("test:enqueue", data);
  send("test:dequeue", data);
  const emit = scope.emit ?? send;
  let opened = false;
  const open = () => {
    if (!opened) emit("test:start", data);
    opened = true;
  };
  const started = performance.now();
  const finish = (outcome: Outcome, skip?: boolean | string, todo?: boolean | string) => {
    const failed = outcome.status === "fail";
    const details = {
      type,
      duration_ms: performance.now() - started,
      error: failed
        ? failure(
            outcome.error,
            outcome.error instanceof SubtestsFailed
              ? "subtestsFailed"
              : outcome.error instanceof TestTimeout
                ? "testTimeoutFailure"
                : "testCodeFailure"
          )
        : undefined,
    };
    const event = {
      name,
      ...loc,
      nesting,
      testNumber,
      details,
      skip: skip || undefined,
      todo: skip ? undefined : todo || undefined,
    };
    send("test:complete", { ...event, passed: !failed });
    open();
    emit(failed ? "test:fail" : "test:pass", event);
    return outcome;
  };
  return Object.assign(finish, {
    emit: ((type, data) => {
      open();
      emit(type, data);
    }) as Report,
  });
}

async function runTestCase(entry: TestCase, scope: Scope, number: number): Promise<Outcome> {
  const report = start(entry.name, scope, number, "test", entry.location);
  if (entry.kind === "skip" || (Object.hasOwn(entry, "skip") && (entry.skip || entry.skip === "")))
    return report({ status: "skip" }, entry.skip || true);
  const timeout = entry.timeout ?? scope.timeout;
  const ctx = new TestContext(entry.name, {
    ...scope,
    emit: report.emit,
    timeout,
    concurrency: childLimit(entry.concurrency, scope),
  });
  if (entry.kind === "todo" || (Object.hasOwn(entry, "todo") && (entry.todo || entry.todo === "")))
    ctx.markedTodo = entry.todo || true;
  try {
    try {
      if (entry.plan !== undefined) ctx.plan(entry.plan);
      await runHooks(scope.beforeEach, timeout, ctx);
      const owner = { name: `Test "${entry.name}"`, loc: entry.location };
      if (entry.fn) await runFn(entry.fn, timeout, ctx, entry.signal, owner);
      await ctx.finish(owner);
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

function matches(patterns: RegExp[] | undefined, name: string, full: string) {
  return patterns?.some((re) => {
    re.lastIndex = 0;
    if (re.test(name)) return true;
    re.lastIndex = 0;
    return full !== name && re.test(full);
  });
}

function selected(entry: TestCase | Suite, scope: Scope, parent: string, only: boolean): boolean {
  if (only && !hasOnly(entry)) return false;
  const full = parent ? parent + " " + entry.name : entry.name;
  if (matches(scope.exclude, entry.name, full)) return false;
  if (!scope.patterns?.length || matches(scope.patterns, entry.name, full)) return true;
  return "entries" in entry && entry.entries.some((e) => selected(e, scope, full, only && entry.kind !== "only"));
}

async function runSuite(suite: Suite, scope: Scope, only: boolean, result: RunResult, number = 0) {
  const report = number ? start(suite.name, scope, number, "suite") : undefined;
  if (suite.kind === "skip" || suite.kind === "todo") {
    result[suite.kind]++;
    report?.({ status: suite.kind }, suite.skip || suite.kind === "skip", suite.todo || suite.kind === "todo");
    return;
  }
  const timeout = suite.timeout ?? scope.timeout;
  const ctx = suite.context ?? new TestContext(suite.name, scope);
  const nested: Scope = {
    result,
    emit: report?.emit ?? scope.emit,
    patterns:
      number && matches(scope.patterns, suite.name, ctx.fullName.replaceAll(" > ", " ")) ? undefined : scope.patterns,
    exclude: scope.exclude,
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
      const order = orderedEvents(nested.emit);
      const parentName = nested.fullName.replaceAll(" > ", " ");
      // A top-level test's promise may register more tests in a continuation.
      let next = 0;
      while (next < suite.entries.length) {
        const entries: Promise<void>[] = [];
        while (next < suite.entries.length) {
          const entry = suite.entries[next++];
          if (!selected(entry, nested, parentName, only)) {
            if (!("entries" in entry)) entry.complete?.();
            continue;
          }
          const number = ++index;
          const slot = order();
          const entryScope = { ...nested, emit: slot.emit };
          entries.push(
            schedule(async () => {
              if ("entries" in entry) {
                // A failure in a parallel sibling must not fail this suite.
                const childResult: RunResult = { pass: 0, fail: 0, skip: 0, todo: 0, failed: [] };
                await prepare(entry);
                await runSuite(entry, entryScope, only && entry.kind !== "only", childResult, number);
                for (const key of ["pass", "fail", "skip", "todo"] as const) result[key] += childResult[key];
                for (const failure of childResult.failed) result.failed.push(failure);
              } else {
                const outcome = await runTestCase(entry, entryScope, number);
                result[outcome.status]++;
                if (outcome.status === "fail") result.failed.push({ name: entry.name, error: outcome.error });
                entry.complete?.();
              }
            }).finally(slot.done)
          );
        }
        await Promise.all(entries);
      }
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
    report.emit("test:plan", { nesting: nested.nesting, count: index });
    const failed = result.fail - failures;
    report(failed ? { status: "fail", error: new SubtestsFailed(failed) } : { status: "pass" });
  }
}

async function runPlan(options?: RunOptions, automatic = false): Promise<RunResult> {
  const plan = takePlan();
  if (automatic) standalone = plan;
  const result: RunResult = { pass: 0, fail: 0, skip: 0, todo: 0, failed: [] };
  try {
    await prepare(plan);
    const only = options?.only ?? child?.only ?? hasOnly(plan);
    const scope = rootScope(options?.timeout);
    scope.patterns =
      child?.patterns?.map(([source, flags]) => new RegExp(source, flags)) ??
      compilePatterns(options?.testNamePatterns);
    scope.exclude =
      child?.exclude?.map(([source, flags]) => new RegExp(source, flags)) ?? compilePatterns(options?.testSkipPatterns);
    await runSuite(plan, scope, only, result);
    if (result.fail > 0) process.exitCode = 1;
    return result;
  } finally {
    if (automatic) standalone = undefined;
    completePlan(plan);
  }
}

// Collect all files in one scope without consuming the caller's test plan.
async function runLocal(files: string[], options: RunOptions, report: Report, cli = false) {
  const plan = cli ? takePlan() : createSuite("<root>", "suite");
  plan.name = "<root>";
  const scope = rootScope(options.timeout);
  scope.patterns = compilePatterns(options.testNamePatterns);
  scope.exclude = compilePatterns(options.testSkipPatterns);
  plan.context = new TestContext(plan.name, scope);
  await localRun.run({ report }, () =>
    collecting.run(plan, async () => {
      if (cli) {
        const args = options.execArgv ?? [];
        const loader = require("node:module").createRequire(process.cwd() + "/.test-loader.cjs");
        const imports = [];
        for (let i = 0; i < args.length; i++) {
          const arg = args[i];
          const key = arg.split("=", 1)[0];
          if (key !== "--require" && key !== "-r" && key !== "--import") continue;
          const value = arg.includes("=") ? arg.slice(key.length + 1) : args[++i];
          if (key === "--import") imports.push(value);
          else loader(value);
        }
        for (const specifier of imports) {
          const spec = /^(?:file:|node:|data:)/.test(specifier) ? specifier : loader.resolve(specifier);
          await import(spec);
        }
      }
      for (const file of files) {
        if (options.signal?.aborted) break;
        try {
          await localRun.run({ report, file }, async () => {
            const count = plan.entries.length;
            await import(require("node:url").pathToFileURL(file).href);
            if (plan.entries.length === count) registerTest(require("node:path").relative(process.cwd(), file));
          });
        } catch (error) {
          registerTest(file, () => {
            throw error;
          });
        }
      }
      await prepare(plan);
      await runSuite(plan, scope, options.only ?? hasOnly(plan), { pass: 0, fail: 0, skip: 0, todo: 0, failed: [] });
    })
  );
}

// Keep the explicit in-process summary API for Lexe's existing callers.
export function run(options: RunOptions): ReturnType<typeof runFiles>;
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

export function suite(name: string | TestArg, fnOrOptions?: TestArg, callback?: TestFn): void {
  registerSuite(name, fnOrOptions, callback);
}

export const describe = suite;

export const it = test;

function hook(name: keyof Pick<Suite, "before" | "after" | "beforeEach" | "afterEach">) {
  return (fn: HookFn) => {
    const target = collector();
    if (!target) {
      if (typeof fn !== "function") argType('The "fn" argument must be a function');
      const hook = fn;
      fn = function (this: TestContext, ...args: Parameters<TestFn>) {
        return hook.apply(this, args);
      };
      Object.defineProperty(fn, "length", { value: hook.length });
      hooks.set(fn, { name: `Test hook "${name}"`, loc: location() });
    }
    const suite = currentSuite();
    if (name === "before" && localRun.getStore() && suite.name === "<root>") {
      const started = runFn(fn, suite.timeout ?? DEFAULT_TIMEOUT_MS, suite.context!);
      suite.ready = Promise.all([suite.ready, started]).then(
        () => {},
        (error) => {
          suite.buildError = error;
        }
      );
    } else if (target && (name === "before" || name === "after")) {
      const ctx = suite.context ?? new TestContext(suite.name);
      target[name === "before" ? "beforeAll" : "afterAll"](() => runFn(fn, suite.timeout ?? DEFAULT_TIMEOUT_MS, ctx));
    } else suite[name].push(fn);
  };
}

export const before = hook("before");
export const after = hook("after");
export const beforeEach = hook("beforeEach");
export const afterEach = hook("afterEach");

function defineTestVariant(kind: TestCase["kind"]) {
  return (name: string | TestArg, fnOrOptions?: TestFn | TestOptions, optionsOrFn?: TestFn | TestOptions) =>
    registerTest(name, fnOrOptions, optionsOrFn, kind);
}

function defineSuiteVariant(kind: Suite["kind"]) {
  return (...args: Parameters<typeof suite>) => registerSuite(args[0], args[1], args[2], kind);
}

export const skip = (test.skip = defineTestVariant("skip"));
export const todo = (test.todo = defineTestVariant("todo"));
export const only = (test.only = defineTestVariant("only"));
suite.skip = defineSuiteVariant("skip");
suite.only = defineSuiteVariant("only");
suite.todo = defineSuiteVariant("todo");

/** Reset plan between programmatic `run()` calls in the same isolate (tests). */
export function __resetTestPlanForTests(): void {
  completePlan(takePlan());
}

// The Node-compatible CLI owns one run of the selected files. Lexe's
// separate `test` subcommand continues to use its existing test collector.
Object.defineProperty(test, Symbol.for("lexe.test.cli"), {
  async value() {
    try {
      const { options, reporters } = cliOptions();
      options.concurrency = options.isolation === "none" ? 1 : (options.concurrency ?? true);
      const files = process.argv.slice(1);
      if (files.length) {
        options.files = cliFiles(files);
        if (!options.files) return;
      }
      require("node:util").debuglog("test_runner")("test runner configuration: %o", {
        concurrency: options.concurrency,
        timeout: options.timeout ?? Infinity,
        isolation: options.isolation ?? "process",
        files,
      });
      monitorActivity();
      if (child?.batch) {
        const { prefix } = child;
        options.only = child.only || undefined;
        options.timeout = child.timeout;
        options.testNamePatterns = child.patterns?.map(([source, flags]) => new RegExp(source, flags));
        options.testSkipPatterns = child.exclude?.map(([source, flags]) => new RegExp(source, flags));
        return await runLocal(
          files,
          options,
          (type, data) => {
            if (type === "test:fail" && !data.todo) process.exitCode = 1;
            process.stdout.write(prefix + JSON.stringify({ type, data }) + "\n");
          },
          true
        );
      }
      const controller = new AbortController();
      options.signal = controller.signal;
      const interrupt = () => {
        if (!options.watch) process.exitCode = 1;
        controller.abort();
      };
      process.once("SIGINT", interrupt);
      try {
        const stream = runFiles(options, (files, options, report) => runLocal(files, options, report, true), true);
        await reportToDestinations(stream, reporters);
      } finally {
        process.off("SIGINT", interrupt);
      }
      if (options.watch && process.connected) process.disconnect?.();
      if (options.forceExit) process.exit(process.exitCode || 0);
    } catch (error) {
      if (!process.exitCode) process.exitCode = 1;
      console.error(error);
    }
  },
});

export default test;
