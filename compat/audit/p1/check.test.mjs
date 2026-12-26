import assert from "node:assert/strict";
import test from "node:test";
import { compare, inventory } from "./check.mjs";

test("all strict and sloppy IDs remain independently accounted for", () => {
  const baseline = inventory();
  const passing = baseline.map((row) => ({
    ...row,
    priority: "pass",
    status: "pass",
  }));
  const result = compare(baseline, passing);
  assert.equal(baseline.length, 3184);
  assert.equal(
    result.missing.length + result.open.length + result.additions.length,
    0
  );
  assert.throws(() => compare(baseline, [...passing, passing[0]]), /Duplicate/);
});

test("moving a case to review, downgrading or retrying cannot close a P1 group", () => {
  const baseline = inventory().slice(0, 4);
  const current = [
    { ...baseline[0], priority: "review", status: "baseline-failed" },
    { ...baseline[1], priority: "P2", status: "failed" },
    {
      ...baseline[2],
      priority: "pass",
      status: "pass",
      attempts: [{ status: "timeout" }],
    },
    { kind: "wpt", id: "new", priority: "P1", status: "failed" },
  ];
  const result = compare(baseline, current);
  assert.deepEqual(result.missing, [baseline[3]]);
  assert.equal(result.open.length, 3);
  assert.equal(result.additions.length, 1);
  assert.equal(result.groups.get(baseline[0].group).passing, 0);
});
