import { readFile, readdir } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { brief, execute, outcome } from "./process.mjs";

const harness = fileURLToPath(new URL("../node-upstream/harness.mjs", import.meta.url));
const suites = ["parallel", "async-hooks", "es-module", "module-hooks", "sequential"];

// The conditional grammar in the pinned suites is intentionally small.
// Stop on an unknown predicate rather than skimming over new exclusions.
export function statuses(source, vars) {
  const names = new Map();
  let enabled = true;
  for (const raw of source.split("\n")) {
    const line = raw.split("#")[0].trim();
    if (!line || line.startsWith("prefix ")) continue;
    if (line.startsWith("[")) {
      const checks = line
        .slice(1, -1)
        .split("||")
        .map((or) =>
          or
            .split("&&")
            .map((s) => {
              if (s.trim() === "true") return true;
              const p = /^\$(\w+)\s*==\s*(\w+)$/.exec(s.trim());
              if (!p || !Object.hasOwn(vars, p[1])) throw Error("Unknown upstream condition: " + line);
              return vars[p[1]] === p[2];
            })
            .every(Boolean)
        );
      enabled = checks.some(Boolean);
    } else if (enabled) {
      const [name, flags] = line.split(":");
      if (!flags) throw Error("Unknown status rule: " + line);
      names.set(name.trim(), flags.trim().split(/\s*,\s*/));
    }
  }
  return names;
}

export function headers(source) {
  const flags =
    source
      .match(/^\/\/[ \t]*Flags:(.*)/m)?.[1]
      .trim()
      .split(/\s+/)
      .filter(Boolean) ?? [];
  const env = {};
  for (const pair of source
    .match(/^\/\/[ \t]*Env:(.*)/m)?.[1]
    .trim()
    .split(/\s+/)
    .filter(Boolean) ?? []) {
    const i = pair.indexOf("=");
    if (i < 1) throw Error("Invalid upstream Env");
    env[pair.slice(0, i)] = pair.slice(i + 1);
  }
  return { flags, env };
}

export async function inventory(tree) {
  const vars = {
    system: { darwin: "macos", sunos: "solaris" }[process.platform] ?? process.platform,
    arch: process.arch,
    mode: process.features.debug ? "debug" : "release",
    type: "simple",
    asan: "off",
  };
  const status = async (file) => statuses(await readFile(path.join(tree, "test", file), "utf8"), vars);
  const global = await status("root.status");
  const result = [];
  for (const suite of suites) {
    const rules = await status(suite + "/" + suite + ".status");
    const dir = path.join(tree, "test", suite);
    const files = (await readdir(dir)).filter((n) => /^test-.*\.[cm]?js$/.test(n)).sort();
    if (!files.length) throw Error("Empty upstream suite " + dir);
    for (const name of files) {
      const base = path.parse(name).name;
      const tags = [...(global.get(suite + "/" + base) ?? []), ...(rules.get(base) ?? [])];
      const id = "test/" + suite + "/" + name;
      result.push({ id, tags, serial: suite === "sequential" });
    }
  }
  return result;
}

export function result(r) {
  const status = outcome(r);
  if (status !== "ok") return status;
  if (/^(?:not ok \d+\b(?!.*# (?:TODO|SKIP)\b)|[#ℹ] (?:fail|cancelled) [1-9]\d*\s*$)/im.test(r.stdout))
    return "failed";
  if (/^(?:1\.\.0\s*#\s*skip|#\s*skip\b|[#ℹ] tests 0\b)/im.test(r.stdout)) return "skip";
  const { tests, skipped = 0, todo = 0 } = counts(r.stdout);
  if (tests !== undefined && tests === skipped + todo) return "skip";
  return "pass";
}

export function counts(stdout) {
  const summary = {};
  for (const m of stdout.matchAll(/^[#ℹ] (tests|skipped|todo) (\d+)\r?$/gm)) summary[m[1]] = Number(m[2]);
  return summary;
}

function details(r, tree) {
  const status = result(r);
  const info = brief(r, status !== "pass");
  for (const stream of ["stdout", "stderr"])
    if (info[stream]) info[stream] = info[stream].replaceAll(tree, "<node>");
  return { ...info, ...counts(r.stdout), status };
}

// A missing Lexe flag must never turn into a pass. Capture an additional
// best-effort observation without unsupported options for later reduction.
function supports(flags) {
  for (let i = 0; i < flags.length; i += 2) if (flags[i] !== "--import" || !flags[i + 1]) return false;
  return true;
}

// Upstream tests sometimes assert a private representation before reaching
// their public check. Retain only the identifier at the failing test site.
// Never infer this from an unrelated reference elsewhere in the file.
export function privateDependency(id, source, actual) {
  const diagnostic = [actual.stderr, actual.stdout].filter(Boolean).join("\n");
  const at = diagnostic.split(id + ":")[1]?.match(/^(\d+)/);
  if (!at) return;
  const line = source.split("\n")[Number(at[1]) - 1] ?? "";
  return line.match(
    /\bprocess\.(?:binding|_getActiveHandles|_getActiveRequests|_fatalException|moduleLoadList)\b|\b\w+\._(?:events|handle|header|domain|sharedCreds|connectionKey|connecting|implicitHeader|processChunk|addHeaderLine|stdout|close)\b/
  )?.[0];
}

export async function runUpstream(test, opts) {
  const { id, tags } = test;
  const { tree, lexe } = opts;
  const file = path.join(tree, id);
  const source = await readFile(file, "utf8");
  const { flags, env } = headers(source);
  const row = { kind: "upstream", id, tags, flags, ...(Object.keys(env).length ? { env } : {}) };
  if (tags.includes("SKIP")) return { ...row, status: "platform-skip" };
  const timeout = opts.timeout * (tags.includes("SLOW") ? 3 : 1);
  const common = { tree, timeout, cwd: opts.checkoutCwd ? tree : undefined, fileStdio: opts.fileStdio };
  const node = details(await execute(process.execPath, [...flags, file], { ...common, env }), tree);
  if (node.status !== "pass") return { ...row, node, status: "baseline-" + node.status };
  const equivalent = supports(flags);
  const args = equivalent ? [...flags] : [];
  if (!opts.direct) args.push(harness);
  args.push(file);
  const collect = node.tests > 0 && !opts.direct && equivalent;
  const actual = details(
    await execute(lexe, args, {
      ...common,
      env: {
        ...env,
        NODE_SKIP_FLAG_CHECK: "1",
        NODE_TEST_KNOWN_GLOBALS: "0",
        ...(collect ? { LEXE_AUDIT_TEST_COUNT: "1" } : {}),
      },
    }),
    tree
  );
  let status = actual.status;
  if (!equivalent) status = "unsupported-flag";
  else if (
    status === "pass" &&
    (node.tests !== actual.tests ||
      (node.skipped ?? 0) !== (actual.skipped ?? 0) ||
      (node.todo ?? 0) !== (actual.todo ?? 0))
  )
    status = "test-count";
  const prerequisite = status === "failed" ? privateDependency(id, source, actual) : undefined;
  return {
    ...row,
    node,
    lexe: actual,
    status,
    ...(prerequisite ? { prerequisite } : {}),
    ...(collect ? { collect: true } : {}),
  };
}
