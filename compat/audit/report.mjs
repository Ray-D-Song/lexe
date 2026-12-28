#!/usr/bin/env node
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { parseArgs } from "node:util";
import path from "node:path";
import { area, classify, diagnostic } from "./classify.mjs";
import { loadResults, origin, signature, tally } from "./results.mjs";

const many = { type: "string", multiple: true, default: [] };
const { values: opts, positionals: files } = parseArgs({
  allowPositionals: true,
  options: {
    out: { type: "string" },
    retry: many,
    previous: many,
    "previous-retry": many,
    review: { type: "string" },
    full: { type: "boolean" },
    help: { type: "boolean" },
  },
});
if (!files.length || !opts.out || opts.help) {
  console.error(
    "node compat/audit/report.mjs --out NEW_DIRECTORY [--full] [--retry FILE] [--previous FILE] [--previous-retry FILE] [--review FILE.json] RUN.jsonl ..."
  );
  process.exit(opts.help ? 0 : 2);
}
const { headers, runs, prior, control, reference, scope } = await loadResults({
  files,
  retry: opts.retry,
  previous: opts.previous,
  previousRetry: opts["previous-retry"],
  full: opts.full,
});
const manifest = JSON.parse(await readFile(new URL("../node-upstream/manifest.json", import.meta.url)));
const reviews = new Map();
for (const note of opts.review ? JSON.parse(await readFile(opts.review)) : []) {
  const key = note.kind + "\0" + note.id;
  const r = runs.get(key);
  if (
    !r ||
    reviews.has(key) ||
    !note.evidence ||
    note.signature !== signature(r) ||
    (r.status === "pass" && (!r.variable || note.priority || note.group || note.confidence || note.origin)) ||
    (note.priority && !["P0", "P1", "P2", "review"].includes(note.priority)) ||
    (note.confidence && !["confirmed", "observed", "candidate", "blocked"].includes(note.confidence))
  )
    throw Error("Invalid or stale review for " + note.id);
  reviews.set(key, note);
}

const short = (s, n = 220) => String(s).replace(/\s+/g, " ").trim().slice(0, n);
function evidence(r) {
  if (r.status === "pass") return "";
  if (r.prerequisite) return r.prerequisite + " · " + short(diagnostic(r), 175);
  if (r.observed)
    for (const side of ["client", "server"]) {
      const value = r.observed[side + ".exit"];
      if (typeof value === "string" && value.startsWith("SIG")) return side + " " + value;
    }
  const first = r.diff?.[0];
  if (first) {
    const show = (v) => (v === undefined ? "<absent>" : short(JSON.stringify(v), 125));
    return first.key + " " + show(first.expected) + " → " + show(first.actual);
  }
  if (r.status === "unsupported-flag") return r.flags.join(" ");
  if (r.status === "test-count") return "Node " + r.node.tests + " / Lexe " + (r.lexe.tests ?? "unknown");
  if (r.status === "platform-skip") return r.tags.join(",");
  const d = diagnostic(r)
    .split("\n")
    .filter((l) => !/^\s+at |^<node>.*:\d+$/.test(l))
    .join(" ");
  const who = r.status.startsWith("baseline-") ? r.node : r.lexe;
  return short(
    [r.reason, who?.timeout ? who.ms + "ms" : who?.signal, d].filter(Boolean).join(" ") || r.status
  );
}

const cases = [],
  members = [];
for (const [key, r] of runs) {
  const old = prior.get(key);
  const review = reviews.get(key);
  const initial = classify(r);
  const rule =
    r.variable && initial.priority !== "P0"
      ? {
          priority: "review",
          group: "variable",
          confidence: "blocked",
          action: "Verify run-to-run variance using the recorded control, resources and deadlines.",
        }
      : initial;
  const ci =
    r.kind === "upstream" && r.id.startsWith("test/parallel/")
      ? manifest.tests[r.id.split("/").at(-1)]?.expected
      : undefined;
  for (const k of ["priority", "group", "action", "confidence"]) if (review?.[k]) rule[k] = review[k];
  const location =
    r.kind === "upstream"
      ? diagnostic(r)
          .split(r.id + ":")[1]
          ?.match(/^(\d+)/)?.[1]
      : undefined;
  const entry = {
    kind: r.kind,
    id: r.id,
    oracle: r.oracle,
    status: r.status,
    area: area(r),
    ...rule,
    line: location ? Number(location) : undefined,
    origin: review?.origin ?? origin(r, old),
    ci,
    raw: r.raw,
    signature: signature(r),
    evidence: evidence(r),
    review: review?.evidence,
    previous: old?.raw,
    previousStatus: old?.status,
    attempts: r.attempts,
    previousAttempts: old?.attempts,
    variable: r.variable || undefined,
    checks: r.checks,
    differences: r.diff?.length,
  };
  cases.push(entry);
  if (r.diff)
    for (const d of r.diff)
      members.push({
        kind: r.kind,
        id: r.id,
        group: entry.group,
        priority: entry.priority,
        key: d.key,
        type: d.type,
        expected: JSON.stringify(d.expected),
        actual: JSON.stringify(d.actual),
        raw: r.raw,
      });
}

const byPriority = (a, b) =>
  a.priority.localeCompare(b.priority, "en", { caseFirst: "upper" }) ||
  a.group.localeCompare(b.group) ||
  a.id.localeCompare(b.id);
cases.sort(byPriority);
const pending = cases.filter((r) => r.priority !== "pass");
const groups = Object.values(Object.groupBy(pending, (r) => r.priority + " " + r.group)).map((bucket) => {
  const { priority, group, action } = bucket[0];
  const example =
    bucket.find((r) => r.confidence === "confirmed") ??
    bucket.find((r) => r.confidence === "observed") ??
    bucket[0];
  return {
    priority,
    group,
    count: bucket.length,
    action,
    areas: tally(bucket, (r) => r.area),
    kinds: tally(bucket, (r) => r.kind),
    confidence: tally(bucket, (r) => r.confidence),
    origin: tally(bucket, (r) => r.origin || "n/a"),
    example: example.id,
  };
});
const lanes = {};
for (const [lane, items] of Object.entries(Object.groupBy(cases, (r) => r.kind))) {
  lanes[lane] = {
    ...scope[lane],
    status: tally(items, (r) => r.status),
    oracle: lane === "test262" ? tally(items, (r) => r.oracle ?? "node") : undefined,
    priority: tally(items, (r) => r.priority),
    origin: tally(
      items.filter((r) => r.origin),
      (r) => r.origin
    ),
    confidence: tally(items, (r) => r.confidence),
    checks: items.reduce((n, r) => n + (r.checks ?? 0), 0),
    differences: items.reduce((n, r) => n + (r.differences ?? 0), 0),
  };
}
const summary = {
  schema: 1,
  full: !!opts.full,
  node: control.node,
  lexe: control.lexe,
  platform: control.platform,
  arch: control.arch,
  seed: control.seed,
  previous: reference?.lexe,
  lanes,
  count: cases.length,
  priority: tally(cases, (r) => r.priority),
  groups: tally(groups, (r) => r.priority),
  origin: tally(
    pending.filter((r) => r.origin),
    (r) => r.origin
  ),
  ci: tally(
    cases.filter((r) => r.ci),
    (r) => r.ci + "/" + r.status
  ),
  headers,
};

const lines = [
  "# Lexe compatibility audit",
  "",
  control.lexe + " · Node " + control.node + " · seed " + control.seed,
  ...(lanes.test262?.oracle.test262
    ? [
        "",
        "Lexe runs the Test262 harness and assertions directly for " +
          lanes.test262.oracle.test262 +
          " Temporal cases. Node orchestrates these cases without supplying an expected result.",
      ]
    : []),
  "",
  opts.full
    ? "All required frozen selections verified."
    : "Partial selection. Check the recorded case sets before comparing totals.",
  "",
  "Each row is an invocation or registration outcome. Counts across lanes use different units. A group is a repair queue, and may involve multiple fixes.",
  "",
  "| Lane | Cases | Pass | P0 | P1 | P2 | Review |",
  "| --- | ---: | ---: | ---: | ---: | ---: | ---: |",
];
for (const [name, v] of Object.entries(lanes)) {
  lines.push(
    "| " +
      [name, v.count, ...["pass", "P0", "P1", "P2", "review"].map((p) => v.priority[p] ?? 0)].join(" | ") +
      " |"
  );
}
lines.push(
  "",
  "[Cases requiring attention](issues.csv) · [Per-field differences](differences.csv) · [All observations](cases.jsonl) · [Inputs and status totals](summary.json)",
  "",
  "A matching failure signature is evidence of prior behavior. A previous zero exit alone cannot prove a regression. Consult the raw file and line in the case list."
);
for (const p of ["P0", "P1", "P2", "review"]) {
  lines.push("", "## " + p, "");
  for (const g of groups.filter((g) => g.priority === p)) {
    lines.push(
      "- [ ] **" +
        g.group +
        "** · " +
        g.count +
        " · " +
        g.action +
        " Example `" +
        g.example.replaceAll("`", "'") +
        "`."
    );
  }
}

await mkdir(opts.out);
const save = (name, value) => writeFile(path.join(opts.out, name), value, { flag: "wx" });
const json = (name, value) => save(name, JSON.stringify(value, null, 2) + "\n");
function csv(name, items, columns) {
  // Some property names contain a literal NUL. Keep CSVs single-line and
  // spreadsheet readable. The JSONL records retain the exact original keys.
  function escape(value) {
    let s = String(value ?? "").replace(
      /[\x00-\x1f\x7f-\x9f\u2028\u2029]/g,
      (c) => "\\u" + c.charCodeAt(0).toString(16).padStart(4, "0")
    );
    if (/^\s*[+=@-]/.test(s)) s = "'" + s;
    return '"' + s.replaceAll('"', '""') + '"';
  }
  return save(
    name,
    "\uFEFF" +
      columns.join(",") +
      "\r\n" +
      items.map((r) => columns.map((k) => escape(r[k])).join(",") + "\r\n").join("")
  );
}
await json("summary.json", summary);
await json("groups.json", groups);
await save("cases.jsonl", cases.map((c) => JSON.stringify(c) + "\n").join(""));
await csv("issues.csv", pending, [
  "priority",
  "group",
  "area",
  "confidence",
  "kind",
  "id",
  "line",
  "status",
  "origin",
  "evidence",
  "action",
  "review",
  "ci",
  "signature",
  "raw",
  "previous",
  "previousStatus",
]);
await csv("differences.csv", members, [
  "kind",
  "id",
  "group",
  "priority",
  "key",
  "type",
  "expected",
  "actual",
  "raw",
]);
await save("REPORT.md", lines.join("\n") + "\n");
console.error(opts.out, cases.length, JSON.stringify(summary.priority));
