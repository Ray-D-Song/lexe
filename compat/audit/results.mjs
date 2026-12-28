import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { isDeepStrictEqual } from "node:util";
import { classify, diagnostic } from "./classify.mjs";

export const digest = (b) => createHash("sha256").update(b).digest("hex");
export const selection = (ids) => digest([...ids].sort().join("\n"));
export function tally(items, by = (x) => x) {
  const counts = Object.create(null);
  for (const item of items) {
    const label = by(item);
    counts[label] = (counts[label] ?? 0) + 1;
  }
  return { ...counts };
}

const lanes = ["surface", "upstream", "behavior", "interop", "wpt", "test262", "safety"];
const statuses = new Set([
  "pass",
  "failed",
  "signal",
  "timeout",
  "launch-error",
  "bad-output",
  "skip",
  "diff",
  "test-count",
  "registration-blocked",
  "host-blocked",
  "unsupported-flag",
  "platform-skip",
]);

export function parseRun(contents, filename) {
  const lines = contents
    .trimEnd()
    .split("\n")
    .map((s, i) => {
      try {
        return JSON.parse(s);
      } catch {
        throw Error("Invalid JSON in " + filename + ":" + (i + 1));
      }
    });
  const head = lines.shift(),
    end = lines.pop();
  if (
    head?.kind !== "start" ||
    head.schema !== 1 ||
    !lanes.includes(head.lane) ||
    !head.arch ||
    !head.platform ||
    !head.lexe ||
    !head.node ||
    !/^[a-f0-9]{64}$/.test(head.lexeSha256) ||
    end?.kind !== "end" ||
    !lines.length ||
    head.count !== lines.length ||
    end.count !== lines.length
  )
    throw Error("Incomplete or unsupported run: " + filename);
  const ids = new Set();
  for (const [i, row] of lines.entries()) {
    if (
      row.kind !== head.lane ||
      typeof row.id !== "string" ||
      !row.id ||
      ids.has(row.id) ||
      typeof row.status !== "string" ||
      !statuses.has(row.status.replace(/^baseline-/, "")) ||
      (row.status.startsWith("baseline-") &&
        !/^baseline-(?:failed|signal|timeout|skip|launch-error|bad-output)$/.test(row.status)) ||
      (row.oracle !== undefined && (row.kind !== "test262" || !["test262", "node"].includes(row.oracle))) ||
      (row.oracle === "test262" &&
        (row.node || row.status.startsWith("baseline-") ||
          (row.status !== "host-blocked" && row.lexe?.status !== row.status))) ||
      (row.status === "diff" && !row.diff?.length)
    )
      throw Error("Duplicate ID or invalid row in " + filename + ":" + (i + 2));
    ids.add(row.id);
    row.raw = filename + ":" + (i + 2);
  }
  if (
    selection(ids) !== head.selection ||
    !isDeepStrictEqual(
      tally(lines, (r) => r.status),
      end.counts
    )
  )
    throw Error("Selection or status totals do not match in " + filename);
  return { header: { ...head, file: filename, counts: end.counts, finished: end.time }, rows: lines };
}

export function signature(r) {
  const clean = (s) =>
    s
      .replace(/\x1b\[[0-9;]+m/g, "")
      .replace(/0x[0-9a-f]{8,}/gi, "<address>")
      .replace(/\/(?:app|upstream)\/test\//g, "<source>/test/")
      .replace(/(?:127\.0\.0\.1|\[::1\]|localhost):\d+/g, "<endpoint>")
      .replace(/\/(?:private\/)?tmp\/lxa-[\w-]+/g, "<tmp>")
      .replace(/\(\d+(\.\d+)?ms\)/g, "(<ms>)")
      .replace(/\n +at [^\n]+/g, "")
      .trim();
  const key = r.diff ? JSON.stringify(r.diff) : diagnostic(r).slice(0, 1200);
  return digest(JSON.stringify([r.status, r.lexe?.signal, r.lexe?.code, clean(key)])).slice(0, 16);
}
const comparable = (r) =>
  r &&
  !r.status.startsWith("baseline-") &&
  ![
    "platform-skip",
    "skip",
    "unsupported-flag",
    "launch-error",
    "host-blocked",
    "registration-blocked",
    "test-count",
  ].includes(r.status);
export function origin(current, previous) {
  if (!comparable(current) || current.status === "pass") return "";
  if (!previous) return "uncompared";
  if (!comparable(previous)) return "previous-blocked";
  if (previous.variable) return "previous-variable";
  if (previous.status === "pass") return "regression-candidate";
  return signature(current) === signature(previous) ? "same-signature" : "different-failure";
}

export function mergeAttempt(before, after) {
  const variable =
    before.variable ||
    (comparable(before) && comparable(after) && (before.status === "pass") !== (after.status === "pass"));
  // A successful rerun must not hide a host crash or a wrong-target write.
  // Keep the strongest observation and record the other attempt verbatim by reference.
  const keep =
    (comparable(before) && after.status.startsWith("baseline-")) ||
    (classify(before).priority === "P0" && classify(after).priority !== "P0");
  const [primary, other] = keep ? [before, after] : [after, before];
  const attempts = [
    ...(before.attempts ?? []),
    { raw: other.raw, status: other.status, signature: signature(other) },
  ];
  return { ...primary, attempts, variable: !!variable };
}

export async function loadResults({ files, retry = [], previous = [], previousRetry = [], full = false }) {
  const headers = [],
    runs = new Map(),
    prior = new Map(),
    seen = new Set();
  let control, reference;
  async function include(filename, map, recheck) {
    const name = path.basename(filename);
    if (seen.has(name)) throw Error("Ambiguous raw filename: " + name);
    seen.add(name);
    const { header, rows } = parseRun(await readFile(filename, "utf8"), name);
    const isOld = map === prior;
    control ??= header;
    if (isOld) reference ??= header;
    const target = isOld ? reference : control;
    if (
      ["platform", "arch", "node", "seed", "direct"].some((k) => control[k] !== header[k]) ||
      target.lexeSha256 !== header.lexeSha256 ||
      target.lexe !== header.lexe ||
      (isOld && control.lexeSha256 === header.lexeSha256)
    )
      throw Error("Incompatible runtime, seed or platform in " + name);
    headers.push({ ...header, previous: isOld, recheck });
    for (const row of rows) {
      const key = row.kind + "\0" + row.id;
      const before = map.get(key);
      if (isOld && !runs.has(key)) throw Error("No current result for " + row.id);
      if (recheck !== !!before) throw Error((recheck ? "Unexpected retry: " : "Duplicate case: ") + row.id);
      map.set(key, before ? mergeAttempt(before, row) : row);
    }
  }
  for (const f of files) await include(f, runs, false);
  for (const f of retry) await include(f, runs, true);
  for (const f of previous) await include(f, prior, false);
  for (const f of previousRetry) await include(f, prior, true);
  if (!control) throw Error("No primary inputs");
  const scope = {};
  for (const lane of lanes) {
    const ids = [];
    for (const r of runs.values()) if (r.kind === lane) ids.push(r.id);
    if (ids.length) scope[lane] = { count: ids.length, selection: selection(ids) };
  }
  if (full) {
    const expected = JSON.parse(await readFile(new URL("./scope.json", import.meta.url)));
    for (const [lane, spec] of Object.entries(expected.lanes)) {
      if (!scope[lane] && expected.optional.includes(lane)) continue;
      if (!isDeepStrictEqual(spec, scope[lane])) throw Error("Incomplete frozen selection: " + lane);
    }
    if (scope.test262) {
      const ids = [...runs.values()].filter((r) => r.oracle === "test262").map((r) => r.id);
      if (ids.length !== expected.temporal.count || selection(ids) !== expected.temporal.selection)
        throw Error("Missing or incorrect Temporal assertion coverage");
    }
    if (control.node !== expected.node || control.direct)
      throw Error("Wrong Node or harness mode for --full");
  }
  return { headers, runs, prior, control, reference, scope };
}
