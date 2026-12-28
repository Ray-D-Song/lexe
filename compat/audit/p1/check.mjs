// SPDX-License-Identifier: Apache-2.0
import { pathToFileURL } from "node:url";
import { check, compare as compareRows, readInventory } from "../inventory.mjs";

export function inventory() {
  return readInventory(
    new URL("./baseline.tsv", import.meta.url),
    "c945ed1d3c651215e3b42cae4f51b94cfda7e52fd3bf415d342a59ba14aad80c"
  );
}

export function compare(frozen, current) {
  return compareRows(
    frozen,
    current,
    ({ priority }) => priority === "P0" || priority === "P1"
  );
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url)
  check(process.argv.slice(2), inventory(), compare, "P1");
