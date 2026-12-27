// SPDX-License-Identifier: Apache-2.0
const NativeDate = Date;
const supported = ["Date", "setTimeout", "setInterval", "setImmediate", "scheduler.wait"];

type Job = {
  id: number;
  due: number;
  delay: number;
  repeat: boolean;
  callback: Function;
  args: unknown[];
};

function stateError(message: string): never {
  throw Object.assign(new Error(message), { code: "ERR_INVALID_STATE" });
}

function invalid(message: string, code = "ERR_INVALID_ARG_TYPE"): never {
  throw Object.assign(new TypeError(message), { code });
}

function time(value: number) {
  if (typeof value !== "number") invalid("Time must be a number");
  if (!Number.isFinite(value) || value < 0) invalid("Time must be finite and non-negative", "ERR_INVALID_ARG_VALUE");
  return value;
}

export class MockTimers {
  #now = 0;
  #id = 0;
  #enabled = false;
  #restore: (() => void)[] = [];
  #jobs = new Map<number, Job>();
  // Latest first, so advancing the clock only needs to pop due jobs.
  #queue: Job[] = [];

  #patch(object: any, key: string, value: unknown) {
    const original = Object.getOwnPropertyDescriptor(object, key);
    Object.defineProperty(object, key, {
      configurable: true,
      writable: true,
      enumerable: original?.enumerable ?? true,
      value,
    });
    this.#restore.push(() => {
      if (original) Object.defineProperty(object, key, original);
      else Reflect.deleteProperty(object, key);
    });
  }

  enable({ apis = supported, now = 0 }: { apis?: string[]; now?: number | Date } = {}) {
    if (this.#enabled) stateError("MockTimers is already enabled");
    if (!Array.isArray(apis)) invalid("options.apis must be an array");
    for (const api of apis) {
      if (typeof api !== "string") invalid("Timer name must be a string");
      if (!supported.includes(api)) invalid(`Unsupported timer ${api}`, "ERR_INVALID_ARG_VALUE");
    }
    this.#now = time(now instanceof NativeDate ? now.getTime() : now);
    const timers = require("node:timers");
    this.#enabled = true;
    try {
      for (const api of new Set(apis)) {
        if (api === "Date") {
          if ((Date as any).isMock) stateError("Date is already mocked");
          const clock = () => this.#now;
          this.#patch(
            globalThis,
            "Date",
            new Proxy(NativeDate, {
              apply: () => new NativeDate(clock()).toString(),
              construct: (target, args, ctor) => Reflect.construct(target, args.length ? args : [clock()], ctor),
              get(target, key, receiver) {
                if (key === "isMock") return true;
                if (key === "now") return clock;
                if (key === "toString") return () => "function Date() { [native code] }";
                return Reflect.get(target, key, receiver);
              },
            })
          );
        } else if (api === "scheduler.wait") {
          this.#patch(
            require("node:timers/promises").scheduler,
            "wait",
            (ms: number, options?: { signal?: AbortSignal }) => this.#wait(ms, options)
          );
        } else {
          const immediate = api === "setImmediate";
          const schedule = (fn: Function, ...args: unknown[]) =>
            this.#add(fn, immediate ? 0 : Number(args.shift()), api === "setInterval", args, immediate);
          const clear = (handle: unknown) => this.#cancel(Number(handle));
          for (const object of [globalThis, timers]) {
            this.#patch(object, api, schedule);
            this.#patch(object, "clear" + api.slice(3), clear);
          }
        }
      }
    } catch (error) {
      this.reset();
      throw error;
    }
  }

  #wait(delay: number, { signal }: { signal?: AbortSignal } = {}) {
    return new Promise<void>((resolve, reject) => {
      if (
        signal !== undefined &&
        (typeof signal?.aborted !== "boolean" || typeof signal?.addEventListener !== "function")
      )
        invalid("options.signal must be an AbortSignal");
      const abort = () => {
        handle[Symbol.dispose]();
        reject(
          Object.assign(new Error("The operation was aborted", { cause: signal?.reason }), {
            name: "AbortError",
            code: "ABORT_ERR",
          })
        );
      };
      const handle = this.#add(
        () => {
          signal?.removeEventListener("abort", abort);
          resolve();
        },
        delay,
        false,
        []
      );
      if (signal?.aborted) abort();
      else signal?.addEventListener("abort", abort, { once: true });
    });
  }

  #insert(job: Job) {
    let lo = 0,
      hi = this.#queue.length;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      const other = this.#queue[mid];
      if (other.due > job.due || (other.due === job.due && other.id > job.id)) lo = mid + 1;
      else hi = mid;
    }
    this.#queue.splice(lo, 0, job);
    this.#jobs.set(job.id, job);
  }

  #cancel(id: number) {
    const job = this.#jobs.get(id);
    if (!job) return;
    this.#jobs.delete(id);
    const index = this.#queue.indexOf(job);
    if (index >= 0) this.#queue.splice(index, 1);
  }

  #add(callback: Function, ms: number, repeat: boolean, args: unknown[], immediate = false) {
    const delay = immediate ? 0 : ms >= 1 && ms <= 0x7fffffff ? Math.trunc(ms) : 1;
    const job = { id: ++this.#id, callback, args, repeat, due: this.#now + delay, delay };
    this.#insert(job);
    let referenced = true;
    const handle = {
      ref() {
        referenced = true;
        return this;
      },
      unref() {
        referenced = false;
        return this;
      },
      hasRef() {
        return referenced;
      },
      refresh: () => {
        this.#cancel(job.id);
        job.due = this.#now + delay;
        this.#insert(job);
        return handle;
      },
      [Symbol.toPrimitive]: () => job.id,
      [Symbol.dispose]: () => this.#cancel(job.id),
    };
    return handle;
  }

  setTime(now = 0) {
    if (!this.#enabled) stateError("MockTimers is not enabled");
    this.#now = time(now);
  }

  tick(ms = 1) {
    if (!this.#enabled) stateError("MockTimers is not enabled");
    this.#now += time(ms);
    while (this.#queue.length) {
      const job = this.#queue.at(-1)!;
      if (job.due > this.#now) break;
      this.#queue.pop();
      if (job.repeat) {
        job.due += job.delay;
        this.#insert(job);
      } else {
        this.#jobs.delete(job.id);
      }
      Reflect.apply(job.callback, undefined, job.args);
    }
  }

  runAll() {
    this.tick(Math.max(0, (this.#queue[0]?.due ?? this.#now) - this.#now));
  }

  reset() {
    while (this.#restore.length) this.#restore.pop()!();
    this.#jobs.clear();
    this.#queue.length = 0;
    this.#enabled = false;
  }

  [Symbol.dispose]() {
    this.reset();
  }
}
