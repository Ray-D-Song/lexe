import { readdir, symlink } from "node:fs/promises";
import path from "node:path";
import { program, decode } from "./compare.mjs";
import { brief, execute, outcome } from "./process.mjs";

async function launch(exe, opts, item) {
  return execute(exe, [program("wpt.mjs"), item.file, ...(item.name ? [item.name] : [])], {
    timeout: opts.timeout,
    setup: (dir) => symlink(path.join(opts.tree, "wpt"), path.join(dir, "wpt"), "junction"),
  });
}

export async function cases(opts) {
  const dir = path.join(opts.tree, "bundle/js/__tests__/wpt");
  const tests = [];
  for (const f of (await readdir(dir)).filter((f) => f.endsWith(".test.js")).sort()) {
    const id = "wpt/" + f;
    const file = path.join(dir, f);
    const r = decode(await launch(process.execPath, opts, { file }));
    if (r.status !== "pass" || !r.value.names.length) {
      tests.push({ id, file, registration: r });
      continue;
    }
    for (const name of r.value.names) tests.push({ id: id + "/" + name, file, name });
  }
  return tests;
}

export async function run(item, opts) {
  const row = { kind: "wpt", id: item.id };
  if (item.registration) {
    return { ...row, status: "registration-blocked", node: item.registration };
  }
  async function check(exe) {
    const r = await launch(exe, opts, item);
    const status = outcome(r) === "ok" ? decode(r).status : outcome(r);
    return { ...brief(r, status !== "pass"), status };
  }
  const node = await check(process.execPath);
  const lexe = await check(opts.lexe);
  return { ...row, node, lexe, status: node.status === "pass" ? lexe.status : "baseline-" + node.status };
}
