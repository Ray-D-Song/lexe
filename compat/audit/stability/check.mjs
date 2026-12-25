// The gate consumes the same raw observations as the discovery report.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { parseArgs } from "node:util";
import { cases as behavior } from "../behavior.mjs";
import { cases as interop } from "../interop.mjs";
import { classify } from "../classify.mjs";
import { loadResults, selection } from "../results.mjs";

const read = (name) => readFileSync(new URL(name, import.meta.url), "utf8");
const list = (name) => read(name + ".txt").trim().split(/\r?\n/);
const frozen = JSON.parse(read("../scope.json"));
const seed = 12345;
const pressure = list("../regressions/pressure");
const ids = {
  behavior: behavior({ seed })
    .map((t) => t.id)
    .filter((id) => !/^fs\/readdir\/[^/]+\/tree\/[^/]+\/buffer\//.test(id))
    .filter((id) => id !== "module/contracts" && id !== "test/contracts"),
  interop: interop().map((t) => t.id),
  upstream: [...list("../regressions/upstream"), ...list("upstream")],
  wpt: list("wpt"),
};
const required = { ...ids, upstream: [...ids.upstream, ...pressure] };
const pins = {
  behavior: [285, "ef2746021a40a189ea63df583e8217931f553dfc0d9ebd63418b9634f570ec03"],
  interop: [72, frozen.lanes.interop.selection],
  upstream: [51, "d5786f68d245800acc7ae2af0b50653c49d40fc9f3bdffb1edfcd746e7d9a644"],
  wpt: [7, "001acd3eb7797a9d8da553a0307ab40e1a989e844586ff9590770a12018fefad"],
};
for (const [lane, names] of Object.entries(required)) {
  assert.deepEqual([new Set(names).size, selection(names)], pins[lane], "Changed stable selection for " + lane);
  if (lane !== "wpt") {
    for (const id of list("../regressions/" + lane)) assert.ok(names.includes(id), "Missing regression " + id);
  }
}

export function check(runs, mode) {
  const missing = [];
  const failures = [];
  const blockers = [];
  let passed = 0;
  for (const [lane, names] of Object.entries(mode === "full" ? required : ids)) {
    if (mode === "ci" && lane === "wpt") continue;
    for (const id of names) {
      const row = runs.get(lane + "\0" + id);
      const key = lane + "/" + id;
      if (!row) missing.push(key);
      else if (row.status !== "pass" || row.variable || row.attempts?.some((a) => a.status !== "pass")) {
        failures.push([key, row.status, ...(row.attempts ?? []).map((a) => a.status)]);
      } else passed++;
    }
  }
  for (const row of runs.values()) {
    if (row.status === "pass") continue;
    const issue = classify(row);
    if (issue.priority === "P0") blockers.push([row.kind, row.id, issue.group]);
  }
  return { passed, missing, failures, blockers };
}

if (import.meta.main) {
  const { values, positionals: files } = parseArgs({
    options: {
      list: { type: "string" },
      mode: { type: "string", default: "full" },
      retry: { type: "string", multiple: true },
    },
    allowPositionals: true,
  });
  if (values.list) {
    assert.ok(Object.hasOwn(ids, values.list), "Unknown gate lane");
    console.log(ids[values.list].join("\n"));
  } else {
    const mode = values.mode;
    assert.ok(["ci", "native", "full"].includes(mode), "Use --mode ci|native|full");
    const { control, scope, runs } = await loadResults({ files, retry: values.retry, full: mode === "full" });
    assert.ok(control.node === frozen.node && control.seed === seed && !control.direct, "Wrong reference or mode");
    if (mode === "full") {
      assert.deepEqual(scope, frozen.lanes, "All six inventories are required");
      assert.equal(control.platform, "linux");
      assert.equal(control.arch, "arm64");
    }
    const result = check(runs, mode);
    console.log(JSON.stringify({ mode, observations: runs.size, ...result }, null, 2));
    if (result.missing.length || result.failures.length || result.blockers.length) process.exitCode = 1;
  }
}
