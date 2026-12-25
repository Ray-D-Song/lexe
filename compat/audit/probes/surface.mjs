import { createRequire, isBuiltin, builtinModules } from "node:module";
const require = createRequire(import.meta.url);
const input = JSON.parse(process.argv[2]);
const out = Object.create(null);
function observe(k, fn) {
  try {
    const v = fn();
    out[k] = v;
    return v;
  } catch (e) {
    out[k] = { error: e.code ?? e.name };
  }
}

function properties(prefix, obj, visit) {
  if (obj == null) return;
  for (const key of Reflect.ownKeys(obj)) {
    const name = typeof key === "string" ? key : String(key);
    if (typeof key === "symbol" && !name.startsWith("Symbol(Symbol.")) continue;
    if (
      name.startsWith("_") ||
      ["length", "arguments", "caller", "constructor", "prototype", "name"].includes(name)
    )
      continue;
    const k = prefix + "." + name;
    let desc;
    try {
      desc = Object.getOwnPropertyDescriptor(obj, key);
    } catch {
      continue;
    }
    if (!desc) continue;
    const kind =
      "value" in desc ? typeof desc.value : [desc.get ? "get" : "", desc.set ? "set" : ""].join("/");
    out[k] = [kind, +desc.enumerable, +desc.configurable, +!!desc.writable];
    if (visit && typeof desc.value === "function") ctor(k, desc.value);
    if (visit && name === "constants" && desc.value && typeof desc.value === "object") {
      properties(k, desc.value, false);
    }
  }
}

function ctor(prefix, value) {
  properties(prefix, value, false);
  if (value.prototype) properties(prefix + ".prototype", value.prototype, false);
}
if (input.module) {
  const n = input.module,
    spec = "node:" + n;
  observe("builtin.list", () => builtinModules.includes(spec) || builtinModules.includes(n));
  observe("builtin.prefixed", () => isBuiltin(spec));
  observe("builtin.bare", () => isBuiltin(n));
  observe("getBuiltinModule", () => typeof process.getBuiltinModule(spec));
  observe("require.bare", () => typeof require(n));
  let m;
  observe("require.prefixed", () => typeof (m = require(spec)));
  if (m != null) {
    properties("cjs", m, true);
    if (typeof m === "function" && m.prototype) properties("cjs.prototype", m.prototype, false);
  }
  try {
    const ns = await import(spec);
    out.import = typeof ns;
    for (const k of Object.keys(ns)) {
      if (!k.startsWith("_")) observe("esm." + k, () => typeof ns[k]);
    }
  } catch (e) {
    out.import = { error: e.code ?? e.name };
  }
} else {
  for (const k of input.globals) {
    const key = "global." + k;
    let v;
    observe(key, () => typeof (v = globalThis[k]));
    if (typeof v === "function") ctor(key, v);
    if (["Atomics", "Math", "JSON", "Reflect", "WebAssembly", "Intl", "console"].includes(k))
      properties(key, v, true);
  }
}
console.log("@@audit " + JSON.stringify(out));
