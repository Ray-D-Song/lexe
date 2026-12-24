// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//
// Embedded `node:test` — incremental Node 24.3-compatible test runner.

export type TestOptions = {
  concurrency?: boolean;
  only?: boolean;
  skip?: boolean;
  todo?: boolean;
  timeout?: number;
  signal?: AbortSignal;
};

export type RunOptions = {
  timeout?: number;
  files?: string[];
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

type HookFn = () => void | Promise<void>;

type TestCase = TestOptions & {
  name: string;
  fn?: TestFn;
  kind: "test" | "skip" | "todo" | "only";
};

type Suite = TestOptions & {
  name: string;
  kind: "suite" | "skip" | "todo" | "only";
  tests: TestCase[];
  suites: Suite[];
  before: HookFn[];
  after: HookFn[];
  beforeEach: HookFn[];
  afterEach: HookFn[];
};

export class TestContext {
  readonly #name: string;
  readonly #diagnostics: string[] = [];
  #skipped = false;
  #todo = false;

  constructor(name: string) {
    this.#name = name;
  }

  get name(): string {
    return this.#name;
  }

  diagnostic(message: string): void {
    this.#diagnostics.push(String(message));
  }

  skip(message?: string): void {
    this.#skipped = true;
    if (message) this.diagnostic(message);
  }

  todo(message?: string): void {
    this.#todo = true;
    if (message) this.diagnostic(message);
  }

  async test(
    name: string,
    fnOrOptions?: TestFn | TestOptions,
    optionsOrFn?: TestFn | TestOptions
  ): Promise<void> {
    const { fn, options } = parseTestArgs(fnOrOptions, optionsOrFn);
    if (!fn) {
      throw new TypeError("test(): fn is required");
    }
    const child: TestCase = {
      name,
      fn,
      kind: "test",
      ...options,
    };
    const outcome = await runTestCase(child, []);
    if (outcome.status === "fail") throw outcome.error;
  }

  get skipped(): boolean {
    return this.#skipped;
  }

  get markedTodo(): boolean {
    return this.#todo;
  }
}

const DEFAULT_TIMEOUT_MS =
  parseInt((process.env as { TEST_TIMEOUT?: string }).TEST_TIMEOUT || "", 10) ||
  5000;

let root: Suite = createSuite("root", "suite");
let currentSuite: Suite = root;
// During "lexe test" collection use the worker's existing suite tree so
// imports from node:test and globals share counts, timeouts and failures.
const collector = () => (globalThis as any)[Symbol.for("lexe.test.collector")];
let scheduled: {
  timer: ReturnType<typeof setImmediate>;
  completed: Promise<void>;
  finish: () => void;
} | undefined;

// Standalone scripts do not call run(). Schedule one run for the current
// registration turn. An explicit run() takes ownership of the same plan.
function schedule(): Promise<void> {
  if (!scheduled) {
    let finish!: () => void;
    const completed = new Promise<void>((resolve) => { finish = resolve; });
    const timer = setImmediate(async () => {
      try {
        const result = await run();
        for (const { name, error } of result.failed) console.error(name, error);
      } catch (error) {
        process.exitCode = 1;
        console.error(error);
      }
    });
    scheduled = {timer, completed, finish};
  }
  return scheduled.completed;
}

function takePlan() {
  const task = scheduled;
  if (task) clearImmediate(task.timer);
  scheduled = undefined;
  const plan = root;
  currentSuite = root = createSuite("root", "suite");
  return {plan, task};
}

function createSuite(name: string, kind: Suite["kind"]): Suite {
  return {
    name,
    kind,
    tests: [],
    suites: [],
    before: [],
    after: [],
    beforeEach: [],
    afterEach: [],
  };
}

function parseTestArgs(
  fnOrOptions?: TestFn | TestOptions,
  optionsOrFn?: TestFn | TestOptions
): { fn?: TestFn; options: TestOptions } {
  let fn: TestFn | undefined;
  let options: TestOptions = {};
  if (typeof fnOrOptions === "function") {
    fn = fnOrOptions;
    if (typeof optionsOrFn === "object" && optionsOrFn !== null) {
      options = optionsOrFn;
    }
  } else if (typeof fnOrOptions === "object" && fnOrOptions !== null) {
    options = fnOrOptions;
    if (typeof optionsOrFn === "function") {
      fn = optionsOrFn;
    }
  }
  return { fn, options };
}

function registerTest(
  name: string,
  fnOrOptions?: TestFn | TestOptions,
  optionsOrFn?: TestFn | TestOptions,
  kind: TestCase["kind"] = "test"
): Promise<void> {
  const { fn, options } = parseTestArgs(fnOrOptions, optionsOrFn);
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
  if (target) {
    const register = entry.kind === "only" ? target.test.only
      : entry.kind === "skip" || entry.kind === "todo" || !fn ? target.test.skip : target.test;
    register(name, async () => {
      const outcome = await runTestCase(entry, []);
      if (outcome.status === "fail") throw outcome.error;
    }, entry.timeout);
    return Promise.resolve();
  }
  currentSuite.tests.push(entry);
  return currentSuite === root ? schedule() : Promise.resolve();
}

function registerSuite(
  name: string,
  fnOrOptions?: (() => void) | TestOptions,
  callback?: () => void,
  kind: Suite["kind"] = "suite"
): void {
  const options = typeof fnOrOptions === "object" ? fnOrOptions : {};
  const fn = typeof fnOrOptions === "function" ? fnOrOptions : callback ?? (() => {});
  if (options?.skip) kind = "skip";
  else if (options?.todo) kind = "todo";
  else if (options?.only) kind = "only";
  const target = collector();
  if (target) {
    const register = kind === "only" ? target.describe.only
      : kind === "skip" || kind === "todo" ? target.describe.skip : target.describe;
    register(name, fn);
    return;
  }
  const suite = createSuite(name, kind);
  currentSuite.suites.push(suite);
  const prev = currentSuite;
  currentSuite = suite;
  try {
    fn();
  } finally {
    currentSuite = prev;
  }
  if (prev === root) schedule();
}

function suiteHasOnly(suite: Suite): boolean {
  if (suite.kind === "only") return true;
  for (const t of suite.tests) {
    if (t.kind === "only" || t.only) return true;
  }
  for (const s of suite.suites) {
    if (suiteHasOnly(s)) return true;
  }
  return false;
}

function shouldRun(entry: { kind: string; only?: boolean }, parentOnly: boolean): boolean {
  if (entry.kind === "skip" || entry.kind === "todo") return false;
  if (parentOnly && entry.kind !== "only" && !entry.only) return false;
  return true;
}

async function runHooks(hooks: HookFn[], timeout: number): Promise<void> {
  for (const hook of hooks) {
    await runFn(hook, timeout, undefined, true);
  }
}

async function runFn(
  fn: HookFn | TestFn,
  timeout: number,
  ctx?: TestContext,
  hook = false
): Promise<void> {
  // Node passes TestContext first. Parameter names do not survive minification.
  const usesDone = fn.length >= 2;

  let timeoutId: ReturnType<typeof setTimeout> | undefined;
  const timeoutPromise = new Promise<never>((_, reject) => {
    timeoutId = setTimeout(
      () => reject(new Error(`Timeout after ${timeout}ms`)),
      timeout
    );
  });

  try {
    if (usesDone && !hook) {
      await Promise.race([
        new Promise<void>((resolve, reject) => {
          const done = (err?: unknown) => {
            if (err) reject(err);
            else resolve();
          };
          try {
            const ret = (fn as TestFn)(ctx!, done);
            if (ret && typeof (ret as Promise<void>).then === "function") {
              reject(
                new Error(
                  "Test function returned a Promise and used done() callback"
                )
              );
            }
          } catch (e) {
            reject(e);
          }
        }),
        timeoutPromise,
      ]);
    } else if (hook || fn.length === 0) {
      await Promise.race([
        Promise.resolve((fn as HookFn)()),
        timeoutPromise,
      ]);
    } else {
      await Promise.race([
        Promise.resolve((fn as TestFn)(ctx!)),
        timeoutPromise,
      ]);
    }
  } finally {
    if (timeoutId !== undefined) clearTimeout(timeoutId);
  }
}

async function runTestCase(
  testCase: TestCase,
  beforeEachHooks: HookFn[],
  afterEachHooks: HookFn[] = []
): Promise<{ status: "pass" | "fail" | "skip" | "todo"; error?: unknown }> {
  if (testCase.kind === "skip" || testCase.skip) {
    return { status: "skip" };
  }
  if (testCase.kind === "todo" || testCase.todo) {
    return { status: "todo" };
  }
  if (!testCase.fn) {
    return { status: "todo" };
  }

  const timeout = testCase.timeout ?? DEFAULT_TIMEOUT_MS;
  const ctx = new TestContext(testCase.name);

  try {
    try {
      await runHooks(beforeEachHooks, timeout);
      await runFn(testCase.fn, timeout, ctx);
    } finally {
      await runHooks(afterEachHooks, timeout);
    }
    if (ctx.skipped) return { status: "skip" };
    if (ctx.markedTodo) return { status: "todo" };
    return { status: "pass" };
  } catch (error) {
    return { status: "fail", error };
  }
}

async function runSuite(
  suite: Suite,
  parentOnly: boolean,
  beforeParent: HookFn[] = [],
  afterParent: HookFn[] = []
): Promise<RunResult> {
  const result: RunResult = {
    pass: 0,
    fail: 0,
    skip: 0,
    todo: 0,
    failed: [],
  };
  const onlyMode = suite.kind !== "only" && (parentOnly || suiteHasOnly(suite));

  if (!shouldRun(suite, parentOnly) && suite.kind !== "suite") {
    if (suite.kind === "skip") return result;
    if (suite.kind === "todo") {
      result.todo++;
      return result;
    }
  }

  await runHooks(suite.before, DEFAULT_TIMEOUT_MS);

  const beforeEachHooks = [...beforeParent, ...suite.beforeEach];
  const afterEachHooks = [...suite.afterEach, ...afterParent];
  for (const child of suite.suites) {
    const sub = await runSuite(child, onlyMode, beforeEachHooks, afterEachHooks);
    mergeResults(result, sub);
  }

  for (const testCase of suite.tests) {
    if (!shouldRun(testCase, onlyMode)) {
      if (testCase.kind === "skip" || testCase.skip) result.skip++;
      else if (testCase.kind === "todo" || testCase.todo) result.todo++;
      continue;
    }
    const out = await runTestCase(testCase, beforeEachHooks, afterEachHooks);
    if (out.status === "pass") result.pass++;
    else if (out.status === "fail") {
      result.fail++;
      result.failed.push({ name: testCase.name, error: out.error });
    } else if (out.status === "skip") result.skip++;
    else if (out.status === "todo") result.todo++;
  }

  await runHooks(suite.after, DEFAULT_TIMEOUT_MS);
  return result;
}

function mergeResults(into: RunResult, from: RunResult): void {
  into.pass += from.pass;
  into.fail += from.fail;
  into.skip += from.skip;
  into.todo += from.todo;
  into.failed.push(...from.failed);
}

export async function run(options?: RunOptions): Promise<RunResult> {
  const timeout = options?.timeout ?? DEFAULT_TIMEOUT_MS;
  void timeout;
  const {plan, task} = takePlan();
  try {
    const result = await runSuite(plan, false);
    if (result.fail > 0) process.exitCode = 1;
    return result;
  } finally {
    task?.finish();
  }
}

export function test(
  name: string,
  fnOrOptions?: TestFn | TestOptions,
  optionsOrFn?: TestFn | TestOptions
): Promise<void> {
  return registerTest(name, fnOrOptions, optionsOrFn, "test");
}

export function suite(name: string, fnOrOptions?: (() => void) | TestOptions, callback?: () => void): void {
  registerSuite(name, fnOrOptions, callback);
}

export const describe = suite;

export const it = test;

function hook(name: keyof Pick<Suite, "before" | "after" | "beforeEach" | "afterEach">) {
  return (fn: HookFn) => {
    const target = collector();
    if (target) target[name === "before" ? "beforeAll" : name === "after" ? "afterAll" : name](fn);
    else currentSuite[name].push(fn);
  };
}

export const before = hook("before");
export const after = hook("after");
export const beforeEach = hook("beforeEach");
export const afterEach = hook("afterEach");

function defineTestVariant(kind: TestCase["kind"]) {
  return (
    name: string,
    fnOrOptions?: TestFn | TestOptions,
    optionsOrFn?: TestFn | TestOptions
  ) => registerTest(name, fnOrOptions, optionsOrFn, kind);
}

function defineSuiteVariant(kind: Suite["kind"]) {
  return (...args: Parameters<typeof suite>) => registerSuite(args[0], args[1], args[2], kind);
}

test.skip = defineTestVariant("skip");
test.todo = defineTestVariant("todo");
test.only = defineTestVariant("only");
describe.skip = defineSuiteVariant("skip");
describe.only = defineSuiteVariant("only");
describe.todo = defineSuiteVariant("todo");
suite.skip = describe.skip;
suite.only = describe.only;

/** Reset plan between programmatic `run()` calls in the same isolate (tests). */
export function __resetTestPlanForTests(): void {
  takePlan().task?.finish();
}

export default test;
