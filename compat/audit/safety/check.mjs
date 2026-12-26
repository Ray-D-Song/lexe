import assert from "node:assert/strict";
import { isDeepStrictEqual } from "node:util";
import { classify } from "../classify.mjs";
import { loadResults, tally } from "../results.mjs";
import { cases, pin, requiredObservation, validControl } from "../safety.mjs";
import { upstream } from "./scope.mjs";

export function checkSafety(runs) {
  const failures = [];
  const complete = (r) =>
    r?.status === "pass" && !r.variable && !r.attempts?.some((a) => a.status !== "pass");
  const probes = cases();
  for (const t of probes) {
    const r = runs.get("safety\0" + t.id);
    if (
      !complete(r) ||
      t.group !== r.group ||
      t.boundary !== r.boundary ||
      !r.control ||
      !validControl(t, r.control) ||
      !isDeepStrictEqual(requiredObservation(t, r.control), r.observed) ||
      (t.group === "http.pipe" && !isDeepStrictEqual(r.control, r.reverse))
    )
      failures.push([t.id, r?.status ?? "missing"]);
  }
  for (const id of upstream) {
    const r = runs.get("upstream\0" + id);
    if (!complete(r) || r.node?.status !== "pass" || r.lexe?.status !== "pass")
      failures.push([id, r?.status ?? "missing"]);
  }
  const blockers = [];
  for (const r of runs.values()) {
    const x = classify(r);
    if (x.priority === "P0") blockers.push([r.id, x.group]);
  }
  return { paths: tally(probes, (t) => t.boundary), upstream: upstream.length, failures, blockers };
}

if (import.meta.main) {
  const { runs, scope, control } = await loadResults({ files: process.argv.slice(2) });
  assert.equal(control.node, "v24.3.0");
  assert.equal(control.seed, 12345);
  assert.ok(!control.direct);
  assert.deepEqual(scope.safety, { count: cases().length, selection: pin });
  const result = checkSafety(runs);
  console.log(JSON.stringify(result, null, 2));
  if (result.failures.length || result.blockers.length) process.exitCode = 1;
}
