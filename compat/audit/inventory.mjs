// SPDX-License-Identifier: Apache-2.0
// Track individual observations through a fix, even if their failure signatures change.
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";

const scopeHash =
  "df0901304dc29b10bf03e5c46e91f4c9b0e4d493b754b1314e10351cd519e091";
const key = ({ kind, id }) => kind + "\t" + id;
const lines = (path) => readFileSync(path, "utf8").trimEnd().split("\n");
const hash = (rows) =>
  createHash("sha256")
    .update(rows.map(key).sort().join("\n") + "\n")
    .digest("hex");

export function readInventory(manifest, digest) {
  const rows = lines(manifest).map((line) => {
    const [group, kind, id] = line.split("\t");
    if (!group || !kind || !id) throw new Error("Malformed baseline");
    return { group, kind, id };
  });
  if (hash(rows) !== digest) throw new Error("Inventory has changed");
  return rows;
}

export function compare(frozen, current, isAddition) {
  const targets = new Map();
  const groups = new Map();
  // Every frozen observation contributes to its group's denominator, even
  // when the report omits part or all of that group.
  for (const row of frozen) {
    const id = key(row);
    if (targets.has(id)) throw new Error("Duplicate baseline " + id);
    targets.set(id, row.group);
    if (!groups.has(row.group)) groups.set(row.group, { total: 0, passing: 0 });
    groups.get(row.group).total++;
  }
  const seen = new Set();
  const open = [];
  const additions = [];
  for (const row of current) {
    const id = key(row);
    if (seen.has(id)) throw new Error("Duplicate observation " + id);
    seen.add(id);
    const group = targets.get(id);
    if (!group) {
      if (isAddition(row)) additions.push(row);
      continue;
    }
    if (
      row.priority === "pass" &&
      row.status === "pass" &&
      !row.variable &&
      !row.attempts?.some((attempt) => attempt.status !== "pass")
    ) {
      groups.get(group).passing++;
    } else {
      open.push({ ...row, group });
    }
  }
  const missing = frozen.filter((row) => !seen.has(key(row)));
  return { groups, open, additions, missing };
}

export function check([file, lane, prefix], frozen, compareRows, level) {
  if (file === "--list") {
    const selected = frozen.filter(
      (row) => row.kind === lane && (!prefix || row.group.startsWith(prefix))
    );
    if (!selected.length) throw new Error("Empty " + level + " selection");
    for (const row of selected) console.log(row.id);
    return;
  }
  if (!file)
    throw new Error(
      "Provide report/cases.jsonl or --list <lane> [group prefix]"
    );
  const current = lines(file).map((line) => JSON.parse(line));
  const { groups, open, additions, missing } = compareRows(frozen, current);
  const done = [...groups.values()].filter(
    ({ passing, total }) => passing === total
  ).length;
  const sameScope = hash(current) === scopeHash;
  const escalated = open.filter((r) =>
    level === "P2" ? ["P0", "P1"].includes(r.priority) : r.priority === "P0"
  ).length;
  console.log(
    JSON.stringify({
      sameScope,
      observations: current.length,
      baseline: frozen.length,
      passing: frozen.length - open.length - missing.length,
      groups: groups.size,
      closedGroups: done,
      open: open.length,
      missing: missing.length,
      newP0P1: additions.filter((r) => r.priority !== "P2").length + escalated,
      ...(level === "P2" && {
        newP2: additions.filter((r) => r.priority === "P2").length,
        escalated,
      }),
    })
  );
  for (const row of [...open, ...missing, ...additions]) {
    console.error(
      [row.group, row.priority ?? "missing", row.status ?? "-", row.id].join(
        "\t"
      )
    );
  }
  if (!sameScope || open.length || missing.length || additions.length)
    process.exitCode = 1;
}
