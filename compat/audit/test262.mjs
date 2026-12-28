// Supplemental language checks. Use the Test262 revision pinned by the
// Node tree (deps/v8/DEPS), not the moving default branch.
import { readFile, readdir } from "node:fs/promises";
import path from "node:path";
import { execute, brief, pool, outcome } from "./process.mjs";
import { program } from "./compare.mjs";

// Only the list and negative forms used in this revision. Reject an unknown
// form to avoid turning a missing harness dependency into a test failure.
export function metadata(source) {
  const data = /\/\*---([\s\S]*?)---\*\//.exec(source)?.[1];
  if (!data) throw Error("No Test262 metadata");
  function list(field) {
    const line = new RegExp("^" + field + ":([^\\n]*)", "m").exec(data);
    if (!line) return [];
    const body = line[1].trim();
    if (body.startsWith("[") && body.endsWith("]"))
      return body
        .slice(1, -1)
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
    if (!body) {
      const lines = data.slice(line.index + line[0].length).match(/^(?:\n[ \t]+- [^\n]+)+/);
      if (lines)
        return lines[0]
          .trim()
          .split("\n")
          .map((s) => s.trim().slice(2));
    }
    throw Error("Unsupported Test262 " + field + " " + body);
  }
  const flags = list("flags");
  const includes = list("includes");
  if (includes.some((name) => !/^([\w.-]+\/)*[\w.-]+\.js$/.test(name) || name.includes("..")))
    throw Error("Invalid include");
  let negative;
  if (/^negative:/m.test(data)) {
    const phase = /^\s+phase:\s*(\w+)/m.exec(data)?.[1];
    const type = /^\s+type:\s*(\w+)/m.exec(data)?.[1];
    if (!type || !["parse", "runtime", "resolution"].includes(phase)) throw Error("Invalid negative test");
    negative = { phase, type };
  }
  const unsupported =
    source.match(/\$262\.(createRealm|agent|IsHTMLDDA|gc|AbstractModuleSource)\b/)?.[1] ||
    flags.find((f) => f === "CanBlockIsFalse");
  const modes = flags.includes("module")
    ? ["module"]
    : flags.includes("raw")
      ? ["raw"]
      : flags.includes("onlyStrict")
        ? ["strict"]
        : flags.includes("noStrict")
          ? ["sloppy"]
          : ["sloppy", "strict"];
  const temporal = data.includes("Temporal") && list("features").includes("Temporal");
  return { modes, includes, negative, async: flags.includes("async"), unsupported, temporal };
}

export async function cases(opts) {
  const dir = path.join(opts.tree, "test");
  const files = (await readdir(dir, { recursive: true }))
    .filter((f) => f.endsWith(".js") && !f.endsWith("_FIXTURE.js"))
    .sort();
  const batches = [];
  await pool(files, 16, async (rel) => {
    const file = path.join(dir, rel);
    try {
      const { modes, ...meta } = metadata(await readFile(file, "utf8"));
      const name = rel.split(path.sep).join("/");
      for (const mode of modes) {
        // A CommonJS diagnostic cannot distinguish parse and runtime negatives
        // and cannot preserve module resolution or a raw global environment.
        if (opts.direct && (meta.negative || !["sloppy", "strict"].includes(mode))) continue;
        batches.push({
          id: "test262/" + name + "#" + mode,
          file,
          mode,
          ...meta,
          temporal: meta.temporal || name.includes("/Temporal/"),
        });
      }
    } catch (error) {
      throw Error(rel + ": " + error.message);
    }
  });
  return batches.sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
}

export async function run(test, opts) {
  const { id, unsupported, temporal, ...input } = test;
  // The pinned Node runner does not expose Temporal. The standard's own
  // assertions are the oracle for these suites, including staging tests.
  const row = { kind: "test262", id, oracle: temporal ? "test262" : "node" };
  if (unsupported) return { ...row, status: "host-blocked", reason: unsupported };
  if (opts.direct) input.direct = true;
  async function one(exe) {
    // Diagnostic variant for VM referrers. Relative fixtures also exist under
    // cwd, so a runtime resolving from cwd can be distinguished from a syntax error.
    const cwd = opts.checkoutCwd && input.mode !== "module" ? path.dirname(input.file) : undefined;
    const r = await execute(
      exe,
      [program("test262.cjs"), path.join(opts.tree, "harness"), JSON.stringify(input)],
      { timeout: opts.timeout, cwd }
    );
    let status = outcome(r);
    if (status === "ok") {
      const done = test.async ? "Test262:AsyncTestComplete" : "Test262:Complete";
      const lines = r.stdout.split(/\r?\n/);
      status =
        lines.filter((l) => l === done).length === 1 && !r.stdout.includes("Test262:AsyncTestFailure")
          ? "pass"
          : "bad-output";
    }
    return { ...brief(r, status !== "pass"), status };
  }
  if (!temporal) {
    row.node = await one(process.execPath);
    if (row.node.status !== "pass") return { ...row, status: "baseline-" + row.node.status };
  }
  const lexe = await one(opts.lexe);
  return { ...row, lexe, status: lexe.status };
}
