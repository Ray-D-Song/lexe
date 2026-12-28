import { copyFile, cp, mkdir, readFile, readdir } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { brief, execute, outcome } from "./process.mjs";

const harness = fileURLToPath(new URL("../node-upstream/harness.cjs", import.meta.url));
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

// Only a CLI rejection of a supplied switch blocks comparison. An assertion
// failure, timeout or crash after startup is still a runtime result.
export function rejectedFlag(flags, actual) {
  if (actual.code !== 9 || actual.status !== "failed" || actual.stdout) return false;
  const option = actual.stderr?.match(/^[^\n]+: bad option: (-[^\n]+)$/)?.[1];
  return option !== undefined && flags.includes(option);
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

// The stock test/common suite uses OpenSSL as a TLS feature probe. Do
// not invent dependency versions for unrelated tests or their children.
export function usesCryptoGate(source) {
  // The shared TLS connection fixture checks common.hasCrypto on load.
  return /\b(?:hasCrypto|hasOpenSSL3?|hasQuic)\b|\bcommon\/(?:crypto|wpt)\b|!\s*process\.versions\.openssl\b/.test(source) ||
    /\bfixtures\.path\(\s*["']tls-connect(?:\.js)?["']\s*\)/.test(source);
}

export function relaunchesWithCrypto(source) {
  // Tests may relaunch themselves or a sibling test that checks
  // common.hasCrypto. Carry the same test-only capability marker through
  // NODE_OPTIONS there, without preloading the full test harness.
  return usesCryptoGate(source) &&
    (/\b(?:__filename\b|import\.meta\.filename\b|process\.argv\s*\[\s*1\s*\]|cluster\.fork\s*\()/.test(source) ||
      /\b(?:__dirname|import\.meta\.dirname)\s*,\s*["']test-[^/"']+\.m?js["']/.test(source)) &&
    /\b(?:child_process|worker_threads|cluster)\b/.test(source);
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
  // These tests open history fixtures for writing and create a device
  // symlink beside them. Both engines need a private, writable copy, even
  // when the pinned checkout itself is read-only in the container.
  const history = /^test\/parallel\/test-repl-programmatic-history(?:-setup-history)?\.js$/.test(id);
  const run = (exe, args, env) => {
    const setup = history ? async (dir) => {
      const root = path.join(dir, "checkout");
      const tests = path.join(root, "test");
      await mkdir(path.join(tests, "parallel"), { recursive: true });
      await mkdir(path.join(tests, "fixtures"));
      await cp(path.join(tree, "test/common"), path.join(tests, "common"), { recursive: true });
      for (const name of [".node_repl_history", ".empty-hidden-repl-history-file"]) {
        await copyFile(path.join(tree, "test/fixtures", name), path.join(tests, "fixtures", name));
      }
      const copy = path.join(root, id);
      await copyFile(file, copy);
      args[args.length - 1] = copy;
    } : undefined;
    return execute(exe, args, { ...common, env, setup });
  };
  const node = details(await run(process.execPath, [...flags, file], env), tree);
  if (node.status !== "pass") return { ...row, node, status: "baseline-" + node.status };
  // A custom loader sees (and can replace) the main module. Running our
  // harness as main would change which module the very first hook receives.
  const direct = opts.direct || flags.some(flag => /^--(?:experimental-)?loader(?:=|$)/.test(flag));
  const args = direct ? [...flags, file] : [...flags, harness, file];
  const collect = node.tests > 0 && !direct;
  // Do not inject a preload into permission-restricted child processes.
  const childTLS = !direct && !flags.includes("--permission") && !env.NODE_OPTIONS && relaunchesWithCrypto(source);
  const marker = path.join(path.dirname(harness), "assume-tls.cjs");
  const actual = details(
    await run(lexe, args, {
      ...env,
      ...(childTLS ? { NODE_OPTIONS: "--require " + JSON.stringify(marker) } : {}),
      NODE_SKIP_FLAG_CHECK: "1",
      ...(collect ? { LEXE_AUDIT_TEST_COUNT: "1" } : {}),
      ...(!direct && !usesCryptoGate(source) ? { LEXE_AUDIT_RUNTIME_VERSIONS: "1" } : {}),
    }),
    tree
  );
  let status = actual.status;
  if (rejectedFlag(flags, actual)) status = "unsupported-flag";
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
