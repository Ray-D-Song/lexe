// SPDX-License-Identifier: Apache-2.0
// Track individual observations through a fix, even if their failure signatures change.
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

const manifest = new URL("./baseline.tsv", import.meta.url);
const scopeHash =
  "df0901304dc29b10bf03e5c46e91f4c9b0e4d493b754b1314e10351cd519e091";
const p1Hash =
  "c945ed1d3c651215e3b42cae4f51b94cfda7e52fd3bf415d342a59ba14aad80c";
const key = ({ kind, id }) => kind + "\t" + id;
const lines = (path) => readFileSync(path, "utf8").trimEnd().split("\n");
const hash = (rows) =>
  createHash("sha256")
    .update(rows.map(key).sort().join("\n") + "\n")
    .digest("hex");

export function inventory() {
  const rows = lines(manifest).map((line) => {
    const [group, kind, id] = line.split("\t");
    if (!group || !kind || !id) throw new Error("Malformed P1 baseline");
    return { group, kind, id };
  });
  if (hash(rows) !== p1Hash) throw new Error("P1 inventory has changed");
  return rows;
}

export function compare(frozen, current) {
  const targets = new Map(frozen.map((row) => [key(row), row.group]));
  const seen = new Set();
  const groups = new Map();
  const open = [];
  const additions = [];
  for (const row of current) {
    const id = key(row);
    if (seen.has(id)) throw new Error("Duplicate observation " + id);
    seen.add(id);
    const group = targets.get(id);
    if (!group) {
      if (row.priority === "P0" || row.priority === "P1") additions.push(row);
      continue;
    }
    if (!groups.has(group)) groups.set(group, { total: 0, passing: 0 });
    const bucket = groups.get(group);
    bucket.total++;
    if (
      row.priority === "pass" &&
      row.status === "pass" &&
      !row.variable &&
      !row.attempts?.some((attempt) => attempt.status !== "pass")
    ) {
      bucket.passing++;
    } else {
      open.push({ ...row, group });
    }
  }
  const missing = frozen.filter((row) => !seen.has(key(row)));
  return { groups, open, additions, missing };
}

function main([file, lane, prefix]) {
  const frozen = inventory();
  if (file === "--list") {
    const selected = frozen.filter(
      (row) => row.kind === lane && (!prefix || row.group.startsWith(prefix))
    );
    if (!selected.length) throw new Error("Empty P1 selection");
    for (const row of selected) console.log(row.id);
    return;
  }
  if (!file)
    throw new Error(
      "Provide report/cases.jsonl or --list <lane> [group prefix]"
    );
  const current = lines(file).map((line) => JSON.parse(line));
  const { groups, open, additions, missing } = compare(frozen, current);
  const done = [...groups.values()].filter(
    ({ passing, total }) => passing === total
  ).length;
  const sameScope = hash(current) === scopeHash;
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
      newP0P1: additions.length,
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

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url)
  main(process.argv.slice(2));
