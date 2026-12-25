import { builtinModules } from "node:module";
import { pair } from "./compare.mjs";

export async function cases() {
  const names = builtinModules.map((n) => n.replace(/^node:/, "")).filter((n) => !n.startsWith("_"));
  const items = names.map((n) => ({ id: "node:" + n, script: "surface.mjs", input: { module: n } }));
  const globals = Object.getOwnPropertyNames(globalThis)
    .filter((n) => !n.startsWith("_"))
    .sort();
  return [...items, { id: "globals", script: "surface.mjs", input: { globals } }];
}

export const run = (test, opts) => pair("surface", test, opts);
