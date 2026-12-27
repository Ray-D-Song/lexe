// SPDX-License-Identifier: Apache-2.0
import nodeAssert from "node:assert";
import type { TestContext } from "../../test";

type Serializer = (value: unknown) => unknown;
type Options = { serializers?: Serializer[] };
const registered = new Map<string, Function>();
let defaultSerializers: Serializer[] = [
  (value) => JSON.stringify(value, null, 2),
];
let snapshotPath = (file: string) => file + ".snapshot";

function invalid(name: string, expected: string, value: unknown): never {
  const label = name.includes(".") ? "property" : "argument";
  const received = value == null ? String(value) : `type ${typeof value} (${require("node:util").inspect(value)})`;
  throw Object.assign(new TypeError(`The "${name}" ${label} must be ${expected}. Received ${received}`), {
    code: "ERR_INVALID_ARG_TYPE",
  });
}

function validateOptions(options?: Options) {
  if (options === undefined) return;
  if (!options || typeof options !== "object" || Array.isArray(options)) invalid("options", "of type object", options);
  const { serializers } = options;
  if (serializers === undefined) return;
  if (!Array.isArray(serializers)) invalid("options.serializers", "an instance of Array", serializers);
  for (let i = 0; i < serializers.length; i++) {
    if (typeof serializers[i] !== "function") invalid(`options.serializers[${i}]`, "of type function", serializers[i]);
  }
}

export const assert = {
  register(name: string, fn: Function) {
    if (typeof name !== "string") invalid("name", "of type string", name);
    if (typeof fn !== "function") invalid("fn", "of type function", fn);
    registered.set(name, fn);
  },
};

export const snapshot = {
  setDefaultSnapshotSerializers(serializers: Serializer[]) {
    if (
      !Array.isArray(serializers) ||
      serializers.some((fn) => typeof fn !== "function")
    ) {
      throw new TypeError("Expected an array of serializer functions");
    }
    defaultSerializers = serializers.slice();
  },
  setResolveSnapshotPath(resolve: typeof snapshotPath) {
    if (typeof resolve !== "function")
      throw new TypeError("Expected a snapshot path resolver");
    snapshotPath = resolve;
  },
};

function serialize(value: unknown, options?: Options) {
  for (const fn of options?.serializers ?? defaultSerializers)
    value = fn(value);
  if (typeof value !== "string")
    throw new TypeError("Snapshot must serialize to a string");
  return value;
}

export function assertions(context: TestContext, count: () => void) {
  const methods = Object.create(null);
  let index = 0;

  // Compare the serialized entries directly. Reading a .snapshot file should
  // never execute it as JavaScript.
  function checkSnapshot(actual: unknown, options?: Options) {
    validateOptions(options);
    const path = snapshotPath(context.filePath);
    const source = require("node:fs").readFileSync(path, "utf8");
    const escape = (s: string) => s.replace(/`|\$\{/g, "\\$&");
    const id = escape(
      JSON.stringify(`${context.fullName} ${++index}`).slice(1, -1)
    );
    const value = escape(serialize(actual, options).replaceAll("\\", "\\\\"));
    const prefix = "exports[`" + id + "`] = `\n";
    const start = source.indexOf(prefix);
    if (start === -1) throw new Error(`Missing snapshot ${id} in ${path}`);
    const pos = start + prefix.length;
    const end = source.indexOf("\n`;", pos);
    if (end === -1) throw new Error(`Malformed snapshot in ${path}`);
    nodeAssert.strictEqual(value, source.slice(pos, end));
  }

  function fileSnapshot(actual: unknown, path: string, options?: Options) {
    if (typeof path !== "string") invalid("path", "of type string", path);
    validateOptions(options);
    const value = serialize(actual, options);
    const fs = require("node:fs");
    if (process.execArgv.includes("--test-update-snapshots")) {
      fs.mkdirSync(require("node:path").dirname(path), { recursive: true });
      fs.writeFileSync(path, value);
      return;
    }
    try {
      nodeAssert.strictEqual(value, fs.readFileSync(path, "utf8"));
    } catch (error: any) {
      if (error?.code !== "ENOENT") throw error;
      throw Object.assign(new Error(`Cannot read snapshot ${path}. Missing snapshots can be generated with --test-update-snapshots.`, { cause: error }), {
        code: "ERR_INVALID_STATE",
      });
    }
  }

  const strict = nodeAssert.strict;
  const entries = Object.entries({
    ...strict,
    snapshot: checkSnapshot,
    fileSnapshot,
  });
  for (const [key, fn] of [...entries, ...registered]) {
    if (
      typeof fn !== "function" ||
      ["strict", "AssertionError", "CallTracker"].includes(key)
    )
      continue;
    methods[key] = (...args: unknown[]) => {
      count();
      return fn.apply(context, args);
    };
  }
  return methods;
}
