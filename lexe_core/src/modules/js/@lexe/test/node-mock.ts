// SPDX-License-Identifier: Apache-2.0

type Options = { times?: number; getter?: boolean; setter?: boolean };
type Replacement = Function | Options;
type Call = {
  arguments: unknown[];
  this: unknown;
  target?: Function;
  stack: Error;
  result?: unknown;
  error?: unknown;
};

function descriptorOf(object: object, key: PropertyKey) {
  for (
    let current = object;
    current;
    current = Object.getPrototypeOf(current)
  ) {
    const descriptor = Object.getOwnPropertyDescriptor(current, key);
    if (descriptor) return descriptor;
  }
  throw new TypeError(`Unknown property ${String(key)}`);
}

// Track the original descriptor separately from the current implementation.
// Mocking an inherited method must not leave an own property on the receiver.
export class MockTracker {
  #restore = new Set<() => void>();

  fn(
    original: Function = () => {},
    replacement?: Replacement,
    options?: Options
  ) {
    return this.#wrap(original, replacement, options);
  }

  method(
    object: object,
    key: PropertyKey,
    replacement?: Replacement,
    options?: Options
  ) {
    if (typeof replacement === "object") options = replacement;
    const type = options?.getter ? "get" : options?.setter ? "set" : "value";
    const descriptor = descriptorOf(object, key);
    const own = Object.getOwnPropertyDescriptor(object, key);
    const mock = this.#wrap(descriptor[type], replacement, options, () => {
      if (own) Object.defineProperty(object, key, own);
      else Reflect.deleteProperty(object, key);
    });
    Object.defineProperty(object, key, { ...descriptor, [type]: mock });
    return mock;
  }

  getter(
    object: object,
    key: PropertyKey,
    replacement?: Function,
    options?: Options
  ) {
    return this.method(object, key, replacement, { ...options, getter: true });
  }

  setter(
    object: object,
    key: PropertyKey,
    replacement?: Function,
    options?: Options
  ) {
    return this.method(object, key, replacement, { ...options, setter: true });
  }

  #wrap(
    original: Function,
    replacement?: Replacement,
    options?: Options,
    undo?: () => void
  ) {
    if (typeof original !== "function")
      throw new TypeError("Expected a function to mock");
    if (typeof replacement === "object") options = replacement;
    let implementation =
      typeof replacement === "function" ? replacement : original;
    const times = options?.times ?? Infinity;
    if (times !== Infinity && (!Number.isInteger(times) || times < 1)) {
      throw new RangeError("times must be a positive integer");
    }
    const calls: Call[] = [];
    const overrides = new Map<number, Function>();
    const restore = () => {
      implementation = original;
      overrides.clear();
      if (this.#restore.delete(restore)) undo?.();
    };
    this.#restore.add(restore);
    const mock = {
      get calls() {
        return calls.slice();
      },
      callCount: () => calls.length,
      resetCalls() {
        calls.length = 0;
      },
      mockImplementation(fn: Function) {
        implementation = fn;
      },
      mockImplementationOnce(fn: Function, onCall = calls.length) {
        if (onCall < calls.length)
          throw new RangeError("call already recorded");
        overrides.set(onCall, fn);
      },
      restore,
    };
    function invoke(self: unknown, args: unknown[], target?: Function) {
      const call: Call = {
        arguments: args,
        this: self,
        target,
        stack: new Error(),
      };
      const fn = overrides.get(calls.length) ?? implementation;
      overrides.delete(calls.length);
      if (calls.push(call) === times) restore();
      try {
        if (target)
          call.this = call.result = Reflect.construct(fn, args, target);
        else call.result = Reflect.apply(fn, self, args);
        return call.result;
      } catch (error) {
        call.error = error;
        throw error;
      }
    }
    return new Proxy(original, {
      get: (target, key, receiver) =>
        key === "mock" ? mock : Reflect.get(target, key, receiver),
      apply: (_, self, args) => invoke(self, args),
      construct: (_, args, target) => invoke(undefined, args, target) as object,
    });
  }

  restoreAll() {
    for (const restore of Array.from(this.#restore).reverse()) restore();
  }

  reset() {
    this.restoreAll();
  }
}
