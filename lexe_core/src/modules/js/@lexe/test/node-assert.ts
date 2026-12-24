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

export const assert = {
  register(name: string, fn: Function) {
    if (typeof name !== "string" || typeof fn !== "function") {
      throw new TypeError("Expected an assertion name and function");
    }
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
    nodeAssert.strictEqual(
      serialize(actual, options),
      require("node:fs").readFileSync(path, "utf8")
    );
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
