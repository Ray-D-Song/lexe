#!/usr/bin/env node
import { readFile, open, realpath } from "node:fs/promises";
import { digest, selection } from "./results.mjs";
import path from "node:path";
import { parseArgs } from "node:util";
import { readFileSync } from "node:fs";
import { once } from "node:events";
import { execute, pool } from "./process.mjs";
import { inventory, runUpstream } from "./upstream.mjs";

const { values: args, positionals } = parseArgs({
  options: {
    tree: { type: "string", default: "refs/node" },
    lane: { type: "string", default: "upstream" },
    jobs: { type: "string", default: "6" },
    "timeout-ms": { type: "string", default: "15000" },
    seed: { type: "string", default: "12345" },
    out: { type: "string", default: "-" },
    filter: { type: "string" },
    select: { type: "string" },
    direct: { type: "boolean" },
    temporal: { type: "boolean" },
    "checkout-cwd": { type: "boolean" },
    "file-stdio": { type: "boolean" },
    list: { type: "boolean" },
    "require-pass": { type: "boolean" },
    help: { type: "boolean" },
  },
  allowPositionals: true,
});
const usage =
  "node compat/audit/run.mjs <lexe> --lane upstream|behavior|surface|interop|wpt|test262|safety [--tree refs/node] [--out FILE] [--jobs 6] [--timeout-ms 15000] [--seed 12345] [--list] [--require-pass] [--filter REGEXP | --select FILE] [--temporal] [--direct] [--checkout-cwd] [--file-stdio]";
if (args.help) {
  console.log(usage);
  process.exit(0);
}
if (positionals.length !== 1 || (args.select && args.filter)) throw Error(usage);
function integer(name, max) {
  const n = Number(args[name]);
  if (!Number.isSafeInteger(n) || n <= 0 || n > max) throw Error("Invalid --" + name);
  return n;
}
const opts = {
  tree: path.resolve(args.tree),
  lexe: await realpath(positionals[0]),
  checkoutCwd: !!args["checkout-cwd"],
  fileStdio: !!args["file-stdio"],
  timeout: integer("timeout-ms", 600000),
  seed: integer("seed", 4294967295),
  direct: !!args.direct,
};
const jobs = integer("jobs", 64);
const lane = args.lane;
if (
  !["upstream", "surface", "behavior", "interop", "wpt", "test262", "safety"].includes(lane) ||
  (opts.fileStdio && lane !== "upstream") ||
  (args.temporal && lane !== "test262") ||
  (opts.direct && lane !== "upstream" && (lane !== "test262" || opts.checkoutCwd)) ||
  (opts.checkoutCwd && !["upstream", "test262"].includes(lane))
)
  throw Error(usage);
const version = await execute(opts.lexe, ["--version"]);
if (version.code !== 0 || !version.stdout.trim()) throw Error("Lexe version check failed: " + version.stderr);
let run, items;
if (lane === "upstream") {
  items = await inventory(opts.tree);
  run = runUpstream;
} else {
  const module = await import("./" + lane + ".mjs");
  items = await module.cases(opts);
  run = module.run;
}
if (args.temporal) items = items.filter((t) => t.temporal);
const names = new Set(items.map((t) => t.id));
if (names.size !== items.length) throw Error("Duplicate case ID");
if (args.filter) {
  const pattern = new RegExp(args.filter);
  items = items.filter((t) => pattern.test(t.id));
}
if (args.select) {
  const ids = new Set(
    (args.select === "-" ? readFileSync(0, "utf8") : await readFile(args.select, "utf8"))
      .split(/\r?\n/)
      .filter(Boolean)
  );
  for (const id of ids) if (!names.has(id)) throw Error("Unknown case ID: " + id);
  items = items.filter((t) => ids.has(t.id));
}
if (!items.length) throw Error("Empty selection");
// For a standards-only selection Node orchestrates processes, but its own
// implementation of the feature (and its pinned version) is irrelevant.
if (lane !== "test262" || items.some((test) => !test.temporal)) {
  const baseline = JSON.parse(
    await readFile(new URL("../node-upstream/manifest.json", import.meta.url))
  ).nodeVersion;
  if (process.version !== baseline) throw Error("Use Node " + baseline + " (observed " + process.version + ")");
}
const out = args.out === "-" ? null : await open(args.out, "wx");
let writing = Promise.resolve();
async function line(s) {
  if (out) await (writing = writing.then(() => out.writeFile(s + "\n")));
  else if (!process.stdout.write(s + "\n")) await once(process.stdout, "drain");
}
const emit = (data) => line(JSON.stringify(data));
try {
  if (args.list) {
    await line(items.map((t) => t.id).join("\n"));
  } else {
    await emit({
      kind: "start",
      schema: 1,
      lane,
      platform: process.platform,
      arch: process.arch,
      node: process.version,
      lexe: version.stdout.trim(),
      lexeSha256: digest(await readFile(opts.lexe)),
      checkoutCwd: opts.checkoutCwd,
      fileStdio: opts.fileStdio,
      seed: opts.seed,
      direct: opts.direct,
      timeout: opts.timeout,
      jobs,
      count: items.length,
      selection: selection(items.map((t) => t.id)),
      time: new Date().toISOString(),
    });
    let n = 0;
    const counts = {};
    async function record(t) {
      const row = await run(t, opts);
      if (row.id !== t.id || !row.status) throw Error("Invalid result for " + t.id);
      counts[row.status] = (counts[row.status] ?? 0) + 1;
      if (args["require-pass"] && row.status !== "pass") {
        console.error(row.status, row.id);
        process.exitCode = 1;
      }
      await emit(row);
      if (++n % 250 === 0) console.error(lane, n, "/", items.length, JSON.stringify(counts));
    }
    await pool(
      items.filter((t) => !t.serial),
      jobs,
      record
    );
    for (const item of items.filter((t) => t.serial)) await record(item);
    await emit({ kind: "end", count: n, counts, time: new Date().toISOString() });
    console.error(lane, n, JSON.stringify(counts));
  }
} finally {
  await out?.close();
}
