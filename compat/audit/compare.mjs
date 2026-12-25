import { isDeepStrictEqual } from "node:util";
import { fileURLToPath } from "node:url";
import { brief, execute, outcome } from "./process.mjs";

export const program = (name) => fileURLToPath(new URL("./probes/" + name, import.meta.url));
export function decode(r) {
  if (outcome(r) !== "ok") return { status: outcome(r), ...brief(r) };
  const matches = r.stdout.split(/\r?\n/).filter((s) => s.startsWith("@@audit "));
  if (matches.length === 1) {
    try {
      const value = JSON.parse(matches[0].slice(8));
      if (value && typeof value === "object" && !Array.isArray(value) && Object.keys(value).length) {
        return { status: "pass", ms: r.ms, value };
      }
    } catch {}
  }
  return { status: "bad-output", ...brief(r) };
}

export function compare(expected, actual) {
  const diff = [];
  for (const key of [...new Set([...Object.keys(expected), ...Object.keys(actual)])].sort()) {
    if (!Object.hasOwn(expected, key)) diff.push({ key, type: "extra", actual: actual[key] });
    else if (!Object.hasOwn(actual, key)) diff.push({ key, type: "missing", expected: expected[key] });
    else if (!isDeepStrictEqual(expected[key], actual[key]))
      diff.push({ key, type: "different", expected: expected[key], actual: actual[key] });
  }
  return diff;
}

export function comparison(kind, id, expected, actual) {
  if (expected.status !== "pass") return { kind, id, status: "baseline-" + expected.status, node: expected };
  if (actual.status !== "pass") return { kind, id, status: actual.status, lexe: actual };
  const diff = compare(expected.value, actual.value);
  return {
    kind,
    id,
    status: diff.length ? "diff" : "pass",
    checks: Object.keys(expected.value).length,
    diff,
  };
}

export async function pair(kind, test, opts) {
  const args = [program(test.script), JSON.stringify(test.input)];
  const options = { timeout: opts.timeout, limit: 2 ** 21 };
  const node = decode(await execute(process.execPath, args, options));
  const lexe = node.status === "pass" ? decode(await execute(opts.lexe, args, options)) : undefined;
  return comparison(kind, test.id, node, lexe);
}
