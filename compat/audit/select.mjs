#!/usr/bin/env node
import { createReadStream } from "node:fs";
import { createInterface } from "node:readline";
import { parseArgs } from "node:util";

const { positionals, values } = parseArgs({
  allowPositionals: true,
  options: Object.fromEntries(
    ["kind", "group", "area", "priority", "origin", "status", "confidence", "ci"].map((k) => [
      k,
      { type: "string", multiple: true },
    ])
  ),
});
if (positionals.length !== 1 || values.kind?.length !== 1)
  throw Error(
    "node compat/audit/select.mjs cases.jsonl --kind LANE [--group GROUP] [--area MODULE] [--priority P0] [--origin LABEL] [--status STATUS] [--confidence LEVEL] [--ci EXPECTATION]"
  );
const selected = new Set();
for await (const line of createInterface({ input: createReadStream(positionals[0]), crlfDelay: Infinity })) {
  const row = JSON.parse(line);
  if (!row.group || !row.id || !row.kind) throw Error("Expected report cases.jsonl");
  if (Object.entries(values).every(([field, allowed]) => allowed.includes(row[field]))) selected.add(row.id);
}
if (!selected.size) throw Error("No cases match this selection");
console.log([...selected].sort().join("\n"));
