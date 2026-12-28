// SPDX-License-Identifier: Apache-2.0
import assert from "node:assert/strict";
import test from "node:test";
import { inventory, compare } from "./check.mjs";

test("P2 accounting keeps incomplete surfaces, retries and new failures visible", () => {
  const rows = inventory();
  assert.equal(rows.length, 327);
  assert.equal(new Set(rows.map((row) => row.group)).size, 48);
  const current = rows.map((row) => ({
    ...row,
    priority: "pass",
    status: "pass",
  }));
  const surface = current.find((row) => row.kind === "surface");
  surface.priority = "P2";
  surface.status = "different";
  current[0].variable = true;
  current.pop();
  const known = {
    kind: "upstream",
    id: "test/parallel/test-crypto.js",
    priority: "P1",
  };
  const added = { kind: "upstream", id: "new", priority: "P2" };
  const result = compare(rows, [...current, known, added]);
  assert.deepEqual(result.open, [current[0], surface]);
  assert.deepEqual(result.missing, [rows.at(-1)]);
  assert.deepEqual(result.additions, [added]);
  const promoted = { ...known, priority: "P0" };
  assert.deepEqual(compare([], [promoted]).additions, [promoted]);
});

test("partial reports cannot close a group with a missing case", () => {
  const frozen = [
    { kind: "upstream", id: "a", group: "one" },
    { kind: "upstream", id: "b", group: "one" },
    { kind: "surface", id: "c", group: "two" },
  ];
  const first = { ...frozen[0], priority: "pass", status: "pass" };
  const { groups, missing } = compare(frozen, [first]);
  assert.deepEqual(groups.get("one"), { total: 2, passing: 1 });
  assert.deepEqual(groups.get("two"), { total: 1, passing: 0 });
  assert.deepEqual(missing, frozen.slice(1));
  assert.throws(() => compare([first, first], []), /Duplicate baseline/);
});
