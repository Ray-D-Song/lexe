// SPDX-License-Identifier: Apache-2.0
import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { check, compare as compareRows, readInventory } from "../inventory.mjs";

export function inventory() {
  return readInventory(
    new URL("./baseline.tsv", import.meta.url),
    "ec4732d1d3fa2fa3d9b4ae8623966110777188be46c69b23d9cbc4d7aa5041b8"
  );
}

export function compare(frozen, current) {
  // Existing P1 failures have a separate acceptance gate. A promotion to P0
  // or a new P2 outside the inventory must still be reported.
  const previous = readFileSync(
    new URL("../p1/remaining.tsv", import.meta.url),
    "utf8"
  );
  const knownP1 = new Set(
    previous
      .trimEnd()
      .split("\n")
      .slice(1)
      .map((line) => line.split("\t")[3])
  );
  return compareRows(
    frozen,
    current,
    ({ priority, kind, id }) =>
      priority === "P0" ||
      priority === "P2" ||
      (priority === "P1" && (kind !== "upstream" || !knownP1.has(id)))
  );
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url)
  check(process.argv.slice(2), inventory(), compare, "P2");
