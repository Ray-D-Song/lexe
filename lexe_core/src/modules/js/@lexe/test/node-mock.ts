// SPDX-License-Identifier: Apache-2.0

import { MockTimers } from "./node-mock-timers";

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

function invalid(message: string, code = "ERR_INVALID_ARG_TYPE"): never {
  throw Object.assign(new TypeError(message), { code });
}

function outOfRange(name: string, min: number): never {
  throw Object.assign(new RangeError(`The value of "${name}" is out of range. It must be >= ${min}`), {
    code: "ERR_OUT_OF_RANGE",
  });
}

function checkIndex(name: string, index: number, min: number) {
  if (typeof index !== "number")
    invalid(`The "${name}" ${name.includes(".") ? "property" : "argument"} must be of type number`);
  if (!Number.isSafeInteger(index) || index < min) outOfRange(name, min);
}

function descriptorOf(object: object, key: PropertyKey, method: boolean) {
  if (!object || (typeof object !== "object" && typeof object !== "function"))
    invalid('The "object" argument must be an object');
  const name = method ? "methodName" : "propertyName";
  if (typeof key !== "string" && typeof key !== "symbol")
    invalid(`The "${name}" argument must be one of type string or symbol`);
  for (let target = object; target; target = Object.getPrototypeOf(target)) {
    const descriptor = Object.getOwnPropertyDescriptor(target, key);
    if (descriptor) return descriptor;
  }
  invalid(`The argument '${name}' must be a ${method ? "method" : "property"}`, "ERR_INVALID_ARG_VALUE");
}

type Access = { type: "get" | "set"; value: unknown };

type ModuleOptions = {
  cache?: boolean;
  defaultExport?: unknown;
  namedExports?: Record<string, unknown>;
};

const activeModules = new Set<string>();
const mockBindings = new Map<number, { named: Record<string, unknown>; value: unknown }>();
let nextModuleId = 0;
let warnedModuleMocks = false;

// Use the same synchronous loader chain as normal imports and require().
// Unique URLs keep the application's module cache intact across restore().
function mockModule(specifier: string | URL, options: ModuleOptions = {}) {
  if (typeof specifier !== "string" && !(specifier instanceof URL))
    invalid('The "specifier" argument must be a string or URL');
  if (!options || typeof options !== "object" || Array.isArray(options))
    invalid('The "options" argument must be an object');
  const { cache = false, namedExports = {} } = options;
  if (typeof cache !== "boolean") invalid('The "options.cache" property must be a boolean');
  if (!namedExports || typeof namedExports !== "object" || Array.isArray(namedExports))
    invalid('The "options.namedExports" property must be an object');
  if (process.permission && !process.permission.has("worker")) {
    throw Object.assign(new Error("Access to this API has been restricted by the permission model"), {
      code: "ERR_ACCESS_DENIED",
      permission: "WorkerThreads",
      resource: "",
    });
  }

  const { createRequire, isBuiltin, registerHooks } = require("node:module");
  const { fileURLToPath, pathToFileURL } = require("node:url");
  const { isAbsolute } = require("node:path");
  const site = require("node:util")
    .getCallSites()
    .find(({ scriptName }: { scriptName: string }) => isAbsolute(scriptName) || scriptName.startsWith("file:"));
  const parent = site?.scriptName ?? process.argv[1] ?? process.cwd() + "/[eval]";
  const relative = createRequire(parent);
  const url = (value: string) =>
    isBuiltin(value)
      ? value.startsWith("node:")
        ? value
        : "node:" + value
      : value.startsWith("file:")
        ? value
        : pathToFileURL(value).href;
  const request = String(specifier);
  const name = url(relative.resolve(request.startsWith("file:") ? fileURLToPath(request) : request));
  if (activeModules.has(name))
    throw Object.assign(new Error("The module is already mocked: " + name), { code: "ERR_INVALID_STATE" });
  if (!warnedModuleMocks) {
    warnedModuleMocks = true;
    process.emitWarning(
      "Module mocking is an experimental feature and might change at any time",
      "ExperimentalWarning"
    );
  }

  const id = ++nextModuleId;
  const prefix = "lexe:mock/" + id + "/";
  const keys = Object.keys(namedExports);
  // Keep values in this realm so mock functions, symbols and object identity
  // survive the trip through generated module source. Only keys are serialized.
  const bindings = { named: namedExports, value: options.defaultExport };
  const access = `process.getBuiltinModule("node:test").mock[Symbol.for("lexe.test.binding")](${id})`;
  let index = 0;
  const hook = registerHooks({
    resolve(input: string, context: any, next: Function) {
      const resolved = next(input, context);
      if (url(resolved.url) !== name) return resolved;
      const cjs = context.conditions.includes("require");
      // The Node mocking API accepts file URLs as ESM specifiers only.
      if (cjs && input.startsWith("file:"))
        throw Object.assign(new Error("Cannot find module '" + input + "'"), { code: "MODULE_NOT_FOUND" });
      const format = cjs ? "commonjs" : "module";
      const interop =
        resolved.format === "commonjs" ||
        resolved.format === "commonjs-typescript" ||
        (!resolved.format && /\.[cm]?js$/.test(name) && !name.endsWith(".mjs"));
      const key = prefix + format + "/" + (cache ? 0 : ++index);
      return { url: interop ? key + "/cjs" : key, format, shortCircuit: true };
    },
    load(input: string, context: any, next: Function) {
      if (!input.startsWith(prefix)) return next(input, context);
      if (context.format === "commonjs" || input.endsWith("/cjs")) {
        const result = options.defaultExport === undefined ? {} : options.defaultExport;
        if (keys.length && (!result || !["object", "function"].includes(typeof result)))
          throw new TypeError("Cannot create mock with named exports on a non-object default export");
        // Named exports (including "__proto__") are data, not setters.
        for (const key of keys) {
          Object.defineProperty(result as object, key, {
            value: namedExports[key],
            writable: true,
            enumerable: true,
            configurable: true,
          });
        }
        bindings.value = result;
        if (context.format === "commonjs")
          return { format: "commonjs", source: "module.exports = " + access + ".value;", shortCircuit: true };
      }
      if (name.endsWith(".json") && context.importAttributes?.type !== "json")
        throw Object.assign(new TypeError("Module needs an import attribute of type json"), {
          code: "ERR_IMPORT_ATTRIBUTE_MISSING",
        });
      const statements = ["const mock = " + access + ";"];
      if (Object.hasOwn(options, "defaultExport")) statements.push("export default mock.value;");
      keys.forEach((key, i) => {
        const quoted = JSON.stringify(key);
        statements.push(
          "const item" + i + " = mock.named[" + quoted + "]; export { item" + i + " as " + quoted + " };"
        );
      });
      return { format: "module", source: statements.join("\n"), shortCircuit: true };
    },
  });
  mockBindings.set(id, bindings);
  activeModules.add(name);
  let restored = false;
  return {
    restore() {
      if (restored) return;
      restored = true;
      hook.deregister();
      mockBindings.delete(id);
      activeModules.delete(name);
    },
  };
}

export class MockTracker {
  #restore = new Set<() => void>();
  #timers?: MockTimers;

  static {
    if (
      process.execArgv.findLast((arg) => /^--(?:no-)?experimental-test-module-mocks$/.test(arg)) ===
      "--experimental-test-module-mocks"
    ) {
      Object.defineProperty(this.prototype, Symbol.for("lexe.test.binding"), {
        value: (id: number) => mockBindings.get(id),
      });
      Object.defineProperty(this.prototype, "module", {
        configurable: true,
        writable: true,
        value(this: MockTracker, specifier: string | URL, options?: ModuleOptions) {
          const context = mockModule(specifier, options);
          const restore = () => {
            if (this.#restore.delete(restore)) context.restore();
          };
          this.#restore.add(restore);
          return { restore };
        },
      });
    }
  }
  get timers() {
    return (this.#timers ??= new MockTimers());
  }

  fn(original: Function | Options = () => {}, replacement?: Replacement, options?: Options) {
    if (typeof original === "object") return this.#wrap(() => {}, undefined, original);
    return this.#wrap(original, replacement, options);
  }

  method(object: object, key: PropertyKey, replacement?: Replacement, options?: Options) {
    if (typeof replacement === "object") options = replacement;
    const type = options?.getter ? "get" : options?.setter ? "set" : "value";
    if (options?.getter && options?.setter)
      invalid("The property 'options.setter' cannot be used with 'options.getter'", "ERR_INVALID_ARG_VALUE");
    const descriptor = descriptorOf(object, key, true);
    const original = descriptor[type];
    if (typeof original !== "function") invalid("The argument 'methodName' must be a method", "ERR_INVALID_ARG_VALUE");
    const own = Object.hasOwn(object, key);
    if (own && !descriptor.configurable && !descriptor.writable)
      throw new TypeError(`Cannot redefine property: ${String(key)}`);
    const mock = this.#wrap(original, replacement, options, () => {
      Object.defineProperty(object, key, descriptor);
    });
    // Shadow inherited accessors on the receiver. Only the temporary
    // descriptor must allow redefinition when we restore the original.
    Object.defineProperty(object, key, { ...descriptor, configurable: !own || descriptor.configurable, [type]: mock });
    return mock;
  }

  getter(object: object, key: PropertyKey, replacement?: Replacement, options?: Options) {
    if (typeof replacement === "object") {
      options = replacement;
      replacement = undefined;
    }
    if (options?.getter === false) invalid("The property 'options.getter' cannot be false", "ERR_INVALID_ARG_VALUE");
    return this.method(object, key, replacement, { ...options, getter: true });
  }

  setter(object: object, key: PropertyKey, replacement?: Replacement, options?: Options) {
    if (typeof replacement === "object") {
      options = replacement;
      replacement = undefined;
    }
    if (options?.setter === false) invalid("The property 'options.setter' cannot be false", "ERR_INVALID_ARG_VALUE");
    return this.method(object, key, replacement, { ...options, setter: true });
  }

  property(object: object, key: PropertyKey, initial?: unknown) {
    const original = descriptorOf(object, key, false);
    const own = Object.getOwnPropertyDescriptor(object, key);
    let value = arguments.length > 2 ? initial : Reflect.get(object, key);
    const accesses: Access[] = [];
    const overrides = new Map<number, unknown>();
    const restore = () => {
      if (!this.#restore.delete(restore)) return;
      if (own) Object.defineProperty(object, key, own);
      else Reflect.deleteProperty(object, key);
    };
    const set = (next: unknown) => {
      if (!original.writable && !original.set)
        invalid(`The property '${String(key)}' is not writable`, "ERR_INVALID_ARG_VALUE");
      value = next;
      accesses.push({ type: "set", value });
    };
    Object.defineProperty(object, key, {
      configurable: true,
      enumerable: original.enumerable,
      get() {
        const index = accesses.length;
        const result = overrides.has(index) ? overrides.get(index) : value;
        overrides.delete(index);
        accesses.push({ type: "get", value: result });
        return result;
      },
      set,
    });
    this.#restore.add(restore);
    return {
      mock: {
        get accesses() {
          return accesses.slice();
        },
        accessCount: () => accesses.length,
        resetAccesses() {
          accesses.length = 0;
        },
        mockImplementation: set,
        mockImplementationOnce(next: unknown, onAccess = accesses.length) {
          checkIndex("onAccess", onAccess, accesses.length);
          overrides.set(onAccess, next);
        },
        restore,
      },
    };
  }

  #wrap(original: Function, replacement?: Replacement, options?: Options, undo?: () => void) {
    if (typeof original !== "function") throw new TypeError("Expected a function to mock");
    if (typeof replacement === "object") options = replacement;
    let implementation = typeof replacement === "function" ? replacement : original;
    const times = options?.times === undefined ? Infinity : options.times;
    if (times !== Infinity) checkIndex("options.times", times, 1);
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
        checkIndex("onCall", onCall, calls.length);
        overrides.set(onCall, fn);
      },
      restore,
    };
    function invoke(self: unknown, args: unknown[], target?: Function) {
      const call: Call = {
        arguments: args,
        this: self,
        target: target ? original : undefined,
        stack: new Error(),
      };
      const fn = overrides.get(calls.length) ?? implementation;
      overrides.delete(calls.length);
      if (calls.push(call) === times) restore();
      try {
        if (target) call.this = call.result = Reflect.construct(fn, args, target);
        else call.result = Reflect.apply(fn, self, args);
        return call.result;
      } catch (error) {
        call.error = error;
        throw error;
      }
    }
    return new Proxy(original, {
      get: (target, key, receiver) => (key === "mock" ? mock : Reflect.get(target, key, receiver)),
      apply: (_, self, args) => invoke(self, args),
      construct: (_, args, target) => invoke(undefined, args, target) as object,
    });
  }

  restoreAll() {
    for (const restore of Array.from(this.#restore).reverse()) restore();
  }

  reset() {
    this.#timers?.reset();
    this.restoreAll();
  }
}
