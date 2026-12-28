import test from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, mkdir, rm, writeFile, readFile, stat } from "node:fs/promises";
import { execFile } from "node:child_process";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { compareApiSurface } from "../api-surface/check.mjs";
import { cases, reduceSequence } from "./behavior.mjs";
import { cases as peers } from "./interop.mjs";
import { classify } from "./classify.mjs";
import { decode, compare, pair } from "./compare.mjs";
import { execute, pool } from "./process.mjs";
import { digest, loadResults, parseRun, selection, origin, mergeAttempt, tally } from "./results.mjs";
import { metadata, cases as languageCases, run as runLanguage } from "./test262.mjs";
import { headers, statuses, result, counts, inventory, privateDependency, rejectedFlag, usesCryptoGate, relaunchesWithCrypto, runUpstream } from "./upstream.mjs";

const ok = { code: 0, signal: null, stdout: "", stderr: "" };
const cli = promisify(execFile);
const script = (name) => fileURLToPath(new URL(name, import.meta.url));
async function scratch(t) {
  const dir = await mkdtemp(path.join(os.tmpdir(), "lexe-audit-test-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

test("a non-enumerable CJS key cannot hide a missing public ESM export", () => {
  const probe = (keys, esmKeys) => ({
    modules: {
      sample: { cjsLoaded: true, esmLoaded: true, cjs: { kind: "object", keys }, esmKeys, esmCjsMissingInEsm: [] },
    },
  });
  const keys = { open: "function", hidden: "function" };
  const node = probe(keys, ["default", "open"]);
  assert.deepEqual(compareApiSurface(node, node, {}).failures, []);
  const missing = compareApiSurface(node, probe(keys, ["default"]), {});
  assert.deepEqual(missing.failures, ['[sample] missing Node ESM export "open"']);
  const cjs = compareApiSurface(node, probe({ open: "function" }, ["default", "open"]), {});
  assert.match(cjs.failures[0], /missing export "hidden"/);
});

test("conditions, skip tags, arguments and environment are preserved", () => {
  const set = statuses(
    "prefix test\n[ $system==linux && $arch==arm64 || $system==macos ]\ntest-a: SLOW, SKIP # why\n[ $system==win32 ]\ntest-a: PASS",
    { system: "linux", arch: "arm64" }
  );
  assert.deepEqual(set.get("test-a"), ["SLOW", "SKIP"]);
  assert.throws(() => statuses("[ $new == any ]", {}), /Unknown/);
  assert.deepEqual(headers("// Flags: --import ./test/a.js\n// Env: K=a=b X=42\n"), {
    flags: ["--import", "./test/a.js"],
    env: { K: "a=b", X: "42" },
  });
  assert.throws(() => headers("// Env: MALFORMED"));
});

test("inventory includes all five suites, handles status and excludes fixtures", async (t) => {
  const tree = await scratch(t);
  const suites = ["parallel", "async-hooks", "es-module", "module-hooks", "sequential"];
  await mkdir(path.join(tree, "test"));
  await writeFile(path.join(tree, "test/root.status"), "parallel/test-odd: SLOW");
  for (const suite of suites) {
    const dir = path.join(tree, "test", suite);
    await mkdir(dir);
    await writeFile(path.join(dir, suite + ".status"), "test-odd: SKIP");
    await writeFile(path.join(dir, "test-odd.cjs"), "throw Error('unexpected')");
    await writeFile(path.join(dir, "fixture.js"), "");
  }
  const list = await inventory(tree);
  assert.equal(list.length, 5);
  assert.deepEqual(list[0].tags, ["SLOW", "SKIP"]);
  assert.ok(list.at(-1).serial);
  assert.equal((await runUpstream(list[0], { tree })).status, "platform-skip");
});

test("Node control failures and missing flags cannot be counted as Lexe passes", async (t) => {
  const tree = await scratch(t);
  const id = "test/sample.cjs";
  const item = { id, tags: [] };
  await mkdir(path.join(tree, "test"));
  const opts = { tree, lexe: process.execPath, timeout: 3500, direct: true };
  for (const [src, expected] of [
    ['console.log("1..0 # Skipped: unavailable")', "baseline-skip"],
    ["process.exitCode=2", "baseline-failed"],
    ['// Flags: --no-warnings --expose-gc -C one -C two\nif (typeof gc !== "function" || process.execArgv.join(" ") !== "--no-warnings --expose-gc -C one -C two") throw Error()', "pass"],
    ["// Env: TEST_KEY=xyz\nif(process.env.TEST_KEY!=='xyz')throw Error()", "pass"],
  ]) {
    await writeFile(path.join(tree, id), src);
    const r = await runUpstream(item, opts);
    assert.equal(r.status, expected);
    if (expected.startsWith("baseline-")) assert.equal(r.lexe, undefined);
  }
});

test("the audit does not replace a loader's entry point or preload into a permission-restricted child", async (t) => {
  const tree = await scratch(t);
  const id = "test/sample.cjs";
  await mkdir(path.join(tree, "test"));
  const loader = path.join(tree, "test", "entry.mjs");
  await writeFile(loader, `
    export function resolve(spec, context, next) {
      if (!context.parentURL && !spec.endsWith("sample.cjs")) throw Error("unexpected entry " + spec);
      return next(spec);
    }
  `);
  for (const source of [
    `// Flags: --no-warnings --experimental-loader ${loader}\nconsole.log("ok")`,
    `// Flags: --permission --allow-fs-read=*
     // common.hasCrypto, child_process, __filename
     if (process.env.NODE_OPTIONS?.includes("assume-tls.cjs")) throw Error("unexpected preload");`,
  ]) {
    await writeFile(path.join(tree, id), source);
    const r = await runUpstream({ id, tags: [] }, { tree, lexe: process.execPath, timeout: 3500 });
    assert.equal(r.status, "pass", JSON.stringify(r));
  }
});

test("an unsupported flag requires a CLI rejection of the exact switch", () => {
  const cli = { status: "failed", code: 9, stderr: "/bin/lexe: bad option: --unknown=1" };
  assert(rejectedFlag(["--unknown=1"], cli));
  assert(!rejectedFlag(["--unknown"], cli));
  assert(!rejectedFlag(["--unknown=1"], { ...cli, code: 1 }));
  assert(!rejectedFlag(["--unknown=1"], { ...cli, stdout: "started" }));
  assert(!rejectedFlag(["--unknown=1"], { ...cli, status: "timeout" }));
});

test("the TLS capability override is restricted to tests with crypto gates", () => {
  assert(usesCryptoGate("if (!common.hasCrypto) common.skip('no TLS')"));
  assert(usesCryptoGate("const { hasOpenSSL3 } = require('../common/crypto')"));
  assert(usesCryptoGate("if (!process.versions.openssl) process.exit(0)"));
  assert(usesCryptoGate("require('../common/wpt')"));
  assert(usesCryptoGate("require(fixtures.path('tls-connect'))"));
  assert(!usesCryptoGate("require(fixtures.path('tls-connect-other'))"));
  assert(!usesCryptoGate("assert.equal(info.versions.openssl, process.versions.openssl)"));
  assert(!usesCryptoGate("console.log(process.versions)"));
});

test("self-fork and worker entry points propagate the test-only TLS marker", () => {
  for (const entry of ["__filename", "import.meta.filename", "process.argv[1]"]) {
    assert(relaunchesWithCrypto(`if (common.hasCrypto) require("child_process").fork(${entry})`));
  }
  assert(relaunchesWithCrypto('if (common.hasCrypto) cluster.fork()'));
  assert(relaunchesWithCrypto('if (common.hasCrypto) child_process.fork(path.join(__dirname, "test-other.js"))'));
  assert(!relaunchesWithCrypto('require("child_process").fork(__filename)'));
  assert(!relaunchesWithCrypto('if (common.hasCrypto) require("child_process").fork(process.argv[2])'));
});

test("TAP, spec, skipped, incomplete and fatal diagnostics take precedence over exit zero", () => {
  const classifyOutput = (stdout) => result({ ...ok, stdout });
  assert.equal(classifyOutput("# tests 0"), "skip");
  assert.equal(classifyOutput("ℹ tests 2\nℹ skipped 1\nℹ todo 1"), "skip");
  assert.equal(classifyOutput("not ok 10 # TODO pending"), "pass");
  assert.equal(classifyOutput("not ok 10 - failure\n# tests 0"), "failed");
  assert.equal(classifyOutput("ℹ cancelled 1"), "failed");
  assert.equal(classifyOutput("ok 1 - done\n# tests 1\n# fail 0\n# skipped 0"), "pass");
  assert.deepEqual(counts("ℹ tests 10\nℹ skipped 2"), {
    tests: 10,
    skipped: 2,
  });
  assert.equal(result({ ...ok, stderr: "fatal runtime error" }), "failed");
  assert.equal(result({ ...ok, stderr: "free(): invalid pointer\n" }), "failed");
  assert.equal(result({ ...ok, timeout: true, signal: "SIGKILL" }), "timeout");
  assert.equal(result({ ...ok, signal: "SIGABRT" }), "signal");
});

test("selectors combine confidence and CI filters without selecting another lane", async (t) => {
  const file = path.join(await scratch(t), "cases.jsonl");
  const base = { group: "events.count", kind: "upstream", ci: "xfail", confidence: "observed" };
  await writeFile(
    file,
    [{}, { confidence: "confirmed" }, { confidence: "candidate" }, { kind: "behavior" }, { ci: "pass" }]
      .map((overrides, index) => JSON.stringify({ ...base, ...overrides, id: "id-" + index }))
      .join("\n")
  );
  const args = [script("select.mjs"), file, "--kind", "upstream", "--ci", "xfail"];
  const selected = await cli(process.execPath, [
    ...args,
    "--confidence",
    "observed",
    "--confidence",
    "confirmed",
  ]);
  assert.equal(selected.stdout, "id-0\nid-1\n");
  await assert.rejects(cli(process.execPath, [...args, "--group", "unknown"]), /No cases match/);
});

test("strict probe protocol distinguishes absence, bad output and value equality", () => {
  for (const s of ["", "@@audit {}", "@@audit []", "@@audit {", '@@audit {"x":1}\n@@audit {"x":2}'])
    assert.equal(decode({ ...ok, stdout: s }).status, "bad-output");
  assert.deepEqual(decode({ ...ok, stdout: 'noise\n@@audit {"n":0}' }).value, {
    n: 0,
  });
  assert.deepEqual(
    compare({ x: null, z: [1, 2] }, { y: null, z: [2, 1] }).map((d) => d.type),
    ["missing", "extra", "different"]
  );
});

test("execution isolates writes, clips output, cleans up after a timeout and reports spawn errors", async () => {
  const r = await execute(
    process.execPath,
    [
      "-e",
      "console.log(process.cwd(),process.env.HOME,process.env.NODE_OPTIONS);console.error('h'+'a'.repeat(1000)+'z')",
    ],
    { limit: 256 }
  );
  assert.equal(r.code, 0);
  assert.equal(r.stdout.trim(), "<tmp> <tmp> undefined");
  assert.match(r.stderr, /^ha+.*\n\.\.\.\[truncated\]\.\.\.\na+z\n$/);
  const timed = await execute(process.execPath, ["-e", "setInterval(()=>{},1000)"], { timeout: 150 });
  assert.ok(timed.timeout);
  const absent = await execute(path.join(os.tmpdir(), "missing-lexe-" + process.pid), []);
  assert.equal(result(absent), "launch-error");
});

test("a denied process group cleanup blocks the observation without crashing the audit", {
  skip: process.platform === "win32",
}, async (t) => {
  const kill = t.mock.method(process, "kill", () => {
    throw Object.assign(new Error("kill EPERM"), { code: "EPERM" });
  });
  const r = await execute(process.execPath, ["-e", "process.exit(0)"]);
  assert.equal(kill.mock.callCount(), 1);
  assert.equal(r.code, 0);
  assert.match(r.fault, /process group cleanup: kill EPERM/);
  assert.equal(result(r), "launch-error");
});

test("the pool schedules each item once and respects its bound", async () => {
  let live = 0,
    max = 0;
  const seen = [];
  await pool([1, 2, 3, 4, 5], 2, async (n) => {
    seen.push(n);
    max = Math.max(max, ++live);
    await new Promise((resolve) => setImmediate(resolve));
    live--;
  });
  assert.deepEqual(seen, [1, 2, 3, 4, 5]);
  assert.equal(max, 2);
});

test("frozen probes, deterministic seeds, state shrinking and three peer roles", async () => {
  const one = cases({ seed: 12345 });
  const scope = JSON.parse(await readFile(script("scope.json")));
  assert.equal(selection(one.map((t) => t.id)), scope.lanes.behavior.selection);
  assert.equal(selection(peers().map((t) => t.id)), scope.lanes.interop.selection);
  assert.equal(one.filter((t) => t.id.startsWith("fs/readdir/")).length, 96);
  assert.equal(one.filter((t) => t.input.ops).length, 64);
  assert.deepEqual(one, cases({ seed: 12345 }));
  assert.notDeepEqual(one, cases({ seed: 12346 }));
  assert.deepEqual(
    await reduceSequence([0, 1, 2, 3, 4], async (steps) => steps.includes(1) && steps.includes(4)),
    [1, 4]
  );
  for (const sample of ["fs/boundary/lookup", "module/boundary/conditions", "fs/sequence/0"]) {
    const result = await pair(
      "behavior",
      one.find((t) => t.id === sample),
      { lexe: process.execPath, timeout: 5000 }
    );
    assert.equal(result.status, "pass");
  }
});

test("Test262 flags, includes and negative tests retain their load mode", () => {
  const data = metadata(
    "/*---\nflags:\n  - onlyStrict\nincludes: [propertyHelper.js, sm/non262.js]\nnegative:\n  phase: parse\n  type: SyntaxError\n---*/"
  );
  assert.deepEqual(data.modes, ["strict"]);
  assert.deepEqual(data.includes, ["propertyHelper.js", "sm/non262.js"]);
  assert.equal(data.negative.type, "SyntaxError");
  assert.equal(metadata("/*---\nflags: [module]\n---*/$262.agent").unsupported, "agent");
  assert.throws(() => metadata("/*---\nincludes: [../escape.js]\n---*/"));
});

test("changing the array iterator cannot suppress Test262 completion or assertion failures", async (t) => {
  const dir = await scratch(t);
  const file = path.join(dir, "observer.js");
  const preload = path.join(dir, "console.cjs");
  await writeFile(preload, "console.log = (...args) => process.stdout.write([...args].join(' '));");
  const args = ["-r", preload, script("probes/test262.cjs"), dir, JSON.stringify({ mode: "raw", file })];
  const poison = "delete Array.prototype[Symbol.iterator];";
  await writeFile(file, poison);
  const pass = await execute(process.execPath, args, { timeout: 5000 });
  assert.equal(pass.code, 0);
  assert.equal(pass.stdout.trim(), "Test262:Complete");
  await writeFile(file, poison + 'throw new Error("test failure");');
  const fail = await execute(process.execPath, args, { timeout: 5000 });
  assert.equal(fail.code, 1);
  assert.match(fail.stderr, /test failure/);
  assert.doesNotMatch(fail.stdout, /Test262:Complete/);
});

test("Temporal uses Test262 assertions even when the Node control would fail", async (t) => {
  const tree = await scratch(t);
  const dir = path.join(tree, "test");
  await mkdir(path.join(dir, "built-ins/Temporal"), { recursive: true });
  await mkdir(path.join(tree, "harness"));
  for (const file of ["assert.js", "sta.js", "temporalHelpers.js"])
    await writeFile(path.join(tree, "harness", file), "var helper = 42;");
  async function fixture(name, meta, body) {
    await writeFile(path.join(dir, name + ".js"), "/*---\n" + meta + "\n---*/\n" + body);
  }
  await fixture("built-ins/Temporal/invalid", "flags: [noStrict]", 'throw new RangeError("candidate");');
  await fixture("interop", "features: [Temporal]\nincludes: [temporalHelpers.js]", "if (helper !== 42) throw Error();");
  await fixture("negative", "features:\n  - Temporal\nflags: [onlyStrict]\nnegative:\n  phase: runtime\n  type: RangeError", "throw new RangeError();");
  await fixture("early", "features: [Temporal]\nflags: [noStrict]", "process.exit(0);");
  await fixture("ordinary", "description: Temporal is mentioned only in prose\nflags: [noStrict]", "throw new Error();");
  const opts = { tree, lexe: process.execPath, timeout: 5000 };
  const tests = await languageCases(opts);
  assert.deepEqual(tests.filter((v) => v.temporal).map((v) => v.id), [
    "test262/built-ins/Temporal/invalid.js#sloppy",
    "test262/early.js#sloppy",
    "test262/interop.js#sloppy",
    "test262/interop.js#strict",
    "test262/negative.js#strict",
  ]);
  const rows = await Promise.all(tests.map((v) => runLanguage(v, opts)));
  assert.deepEqual(rows.map((v) => v.status), ["failed", "bad-output", "pass", "pass", "pass", "baseline-failed"]);
  for (const row of rows.slice(0, -1)) {
    assert.equal(row.oracle, "test262");
    assert.equal(row.lexe.status, row.status);
    assert.ok(!("node" in row));
  }
  assert.equal(rows.at(-1).oracle, "node");
  assert.equal(classify(rows[0]).group, "temporal.conversion");
  const run = (row) => parseRun(serialize([row], { lane: "test262" }), "example");
  assert.throws(() => run({ ...rows[0], status: "pass" }));
  assert.throws(() => run({ ...rows[0], node: rows.at(-1).node }));
  assert.equal(run(rows[0]).rows[0].oracle, "test262");
});

test("the independent language control selects positive scripts and actually uses CommonJS", async (t) => {
  const tree = await scratch(t);
  const dir = path.join(tree, "test");
  await mkdir(dir);
  await mkdir(path.join(tree, "harness"));
  for (const name of ["sta.js", "assert.js"])
    await writeFile(path.join(tree, "harness", name), "var helper = 42;");
  const files = {
    "negative.js": "negative:\n  type: SyntaxError\n  phase: parse",
    "module.js": "flags: [module]",
    "raw.js": "flags: [raw]",
    "positive.js": "flags: [onlyStrict]",
  };
  for (const [name, data] of Object.entries(files))
    await writeFile(
      path.join(dir, name),
      "/*---\n" +
        data +
        "\n---*/\nif (typeof require !== 'function' || helper !== 42) throw Error('control');"
    );
  const opts = { tree, direct: true, lexe: process.execPath, timeout: 5000 };
  const tests = await languageCases(opts);
  assert.deepEqual(
    tests.map((t) => t.id),
    ["test262/positive.js#strict"]
  );
  assert.equal((await runLanguage(tests[0], opts)).status, "pass");
});

const item = {
  kind: "behavior",
  id: "worker/failure",
  status: "diff",
  diff: [{ key: "message", type: "different", expected: "a", actual: "b" }],
};
function serialize(rows, params = {}) {
  return [
    {
      kind: "start",
      schema: 1,
      lane: "behavior",
      platform: "linux",
      arch: "arm64",
      lexe: "demo",
      node: process.version,
      lexeSha256: digest("lexe"),
      seed: 42,
      direct: false,
      count: rows.length,
      selection: selection(rows.map((r) => r.id)),
      ...params,
    },
    ...rows,
    { kind: "end", count: rows.length, counts: tally(rows, (r) => r.status) },
  ]
    .map((x) => JSON.stringify(x))
    .join("\n");
}
test("incomplete, duplicated, altered and mixed streams are rejected", async (t) => {
  const data = serialize([item]);
  assert.equal(parseRun(data, "a").rows[0].raw, "a:2");
  for (const bad of [
    serialize([]),
    serialize([item, item]),
    data.split("\n").slice(0, 2).join("\n"),
    data.replace("worker/failure", "x"),
    data.replace('"diff":1', '"diff":2'),
  ])
    assert.throws(() => parseRun(bad, "bad"));
  const dir = await scratch(t),
    a = path.join(dir, "a"),
    b = path.join(dir, "b");
  await writeFile(a, data);
  await writeFile(b, serialize([item], { platform: "darwin" }));
  await assert.rejects(loadResults({ files: [a, b] }), /Incompatible/);
  await assert.rejects(loadResults({ files: [a], full: true }), /Incomplete frozen/);
  await assert.rejects(loadResults({ files: [a], previous: [a] }), /Ambiguous/);
});

test("a timeout, a previous different failure and a flaky control have distinct histories", () => {
  const pass = { ...item, status: "pass", diff: [] };
  const previous = mergeAttempt(pass, item);
  assert.equal(origin(item, previous), "previous-variable");
  assert.equal(origin(item, pass), "regression-candidate");
  assert.equal(origin(item, item), "same-signature");
  assert.equal(origin(item, { ...item, status: "timeout", diff: undefined }), "different-failure");
  assert.equal(origin(item, { ...item, status: "baseline-skip" }), "previous-blocked");
  const a = mergeAttempt(item, { ...item, status: "baseline-timeout" });
  assert.equal(a.status, "diff");
  assert.equal(a.attempts[0].status, "baseline-timeout");
  assert.equal(mergeAttempt({ status: "baseline-failed" }, pass).variable, false);
});

test("triage distinguishes peer crash, intentional abort, control errors and path side effects", () => {
  const signal = {
    kind: "upstream",
    id: "test/parallel/test-process-exit-handler.js",
    status: "signal",
    lexe: { signal: "SIGABRT" },
  };
  assert.equal(classify(signal).priority, "P1");
  assert.equal(classify({ ...signal, status: "baseline-signal" }).priority, "review");
  assert.equal(
    classify({
      ...item,
      kind: "interop",
      id: "http-custom-unix/client",
      observed: { "client.exit": "SIGTRAP" },
    }).priority,
    "P0"
  );
  assert.equal(
    classify({
      ...item,
      id: "fs/boundary/lookup",
      diff: [
        {
          expected: { contents: "expected" },
          actual: { contents: "neighbor" },
        },
      ],
    }).priority,
    "P0"
  );
  const expected = { contents: "abcd", cursor: "b", callbacks: 0 };
  const write = (actual) =>
    classify({ ...item, id: "fs/boundary/write-range", diff: [{ expected, actual }] }).priority;
  assert.equal(write({ ...expected, contents: "Xbcd" }), "P0");
  assert.equal(write({ ...expected, cursor: "c" }), "P0");
  assert.equal(write({ ...expected, callbacks: 1 }), "P1");
  assert.equal(write({ error: "TypeError" }), "P1");
  assert.equal(classify({ ...item, status: "pass" }).priority, "pass");
});

test("CLI smoke test runs a control pair, verifies output, and refuses to overwrite it", async (t) => {
  const dir = await scratch(t),
    out = path.join(dir, "rows.jsonl"),
    report = path.join(dir, "report");
  const run = [
    script("run.mjs"),
    process.execPath,
    "--lane",
    "behavior",
    "--filter",
    "^fs/sequence/0$",
    "--require-pass",
    "--out",
    out,
  ];
  await cli(process.execPath, run);
  await assert.rejects(cli(process.execPath, run), /EEXIST/);
  await cli(process.execPath, [script("report.mjs"), "--out", report, out]);
  const summary = JSON.parse(await readFile(path.join(report, "summary.json")));
  assert.deepEqual(summary.priority, { pass: 1 });
  assert.ok((await stat(path.join(report, "cases.jsonl"))).size > 0);
});

test(
  "--require-pass fails on a broken runtime and still writes the complete run",
  {
    skip: process.platform === "win32",
  },
  async (t) => {
    const dir = await scratch(t);
    const target = path.join(dir, "broken");
    await writeFile(target, '#!/bin/sh\nif [ "$1" = --version ]; then echo broken; else exit 13; fi\n', {
      mode: 0o755,
    });
    const args = [script("run.mjs"), target, "--lane", "behavior", "--filter", "^fs/sequence/[01]$"];
    const { stdout } = await cli(process.execPath, args);
    assert.equal(JSON.parse(stdout.trim().split("\n").at(-1)).count, 2);
    await assert.rejects(cli(process.execPath, [...args, "--require-pass"]), (error) => {
      assert.equal(error.code, 1);
      assert.match(error.stderr, /fs\/sequence\/0/);
      assert.match(error.stderr, /fs\/sequence\/1/);
      assert.equal(JSON.parse(error.stdout.trim().split("\n").at(-1)).count, 2);
      return true;
    });
  }
);

test("discovery and skipped controls cannot rewrite or promote a reviewed CI entry", async (t) => {
  const dir = await scratch(t);
  const parallel = path.join(dir, "refs/node/test/parallel");
  const compat = path.join(dir, "compat/node-upstream");
  await mkdir(parallel, { recursive: true });
  await mkdir(compat, { recursive: true });
  const file = path.join(compat, "manifest.json");
  const original = '{"sentinel":true}\n';
  await writeFile(file, original);
  await writeFile(
    path.join(parallel, "test-assert-discovery.js"),
    'console.log("1..0 # Skipped: not available")'
  );
  const args = [script("../node-upstream/run.mjs"), process.execPath, "--discover", "--with-node-baseline"];
  const r = await cli(process.execPath, args, { cwd: dir });
  assert.match(r.stdout, /skip=1/);
  await assert.rejects(cli(process.execPath, [...args, "--update-manifest"], { cwd: dir }), /read-only/);
  assert.equal(await readFile(file, "utf8"), original);
});

test("file-backed stdout avoids a PipeWrap and checkout cwd remains explicit", async (t) => {
  const dir = await scratch(t);
  const r = await execute(
    process.execPath,
    [
      "-e",
      'console.log(JSON.stringify([process.getActiveResourcesInfo().includes("PipeWrap"),process.cwd()]))',
    ],
    { fileStdio: true, cwd: dir }
  );
  assert.equal(r.code, 0);
  const [hasPipe, cwd] = JSON.parse(r.stdout);
  assert.equal(hasPipe, false);
  assert.equal(cwd.replace(/^\/private\//, "/"), dir.replace(/^\/private\//, "/"));
});

test("BlockList classification requires a rule match, an affected role and a peer observation", () => {
  for (const scenario of ["tcp-client-", "tcp-server-", "udp-client-", "udp-server-"].map(
    (prefix) => prefix + "blocklist/"
  )) {
    const side = scenario.split("-")[1];
    const control = { [side + ".match"]: true, "server.requests": 0 };
    const observed = { ...control, "server.requests": 1 };
    const row = { ...item, kind: "interop", id: scenario + side, control, observed };
    assert.equal(classify(row).priority, "P0");
    assert.equal(classify({ ...row, id: scenario + "both" }).priority, "P0");
    assert.notEqual(classify({ ...row, observed: control }).priority, "P0");
    assert.notEqual(classify({ ...row, control: observed }).priority, "P0");
    assert.notEqual(classify({ ...row, observed: { "server.requests": 1 } }).priority, "P0");
    const other = side === "server" ? "client" : "server";
    assert.notEqual(classify({ ...row, id: scenario + other }).priority, "P0");
  }
});

test("known high impact cases require evidence of the wrong target or actual signal", () => {
  const sample = { ...item, id: "vm/boundary/script" };
  assert.notEqual(classify(sample).priority, "P0");
  assert.equal(
    classify({
      ...sample,
      diff: [{ expected: "intended", actual: "neighbor" }],
    }).priority,
    "P0"
  );
  const r = {
    ...item,
    kind: "upstream",
    id: "test/parallel/test-worker-stack-overflow.js",
    lexe: { signal: "SIGKILL" },
    flags: [],
    status: "timeout",
  };
  assert.equal(classify(r).priority, "P1");
  assert.equal(classify({ ...r, status: "signal", lexe: { signal: "SIGSEGV" } }).priority, "P0");
});

test("review files are coupled to a specific observed failure", async (t) => {
  const dir = await scratch(t);
  const file = path.join(dir, "results.jsonl"),
    review = path.join(dir, "review.json");
  await writeFile(file, serialize([item]));
  const args = [script("report.mjs"), "--review", review, "--out", path.join(dir, "report"), file];
  await writeFile(
    review,
    JSON.stringify([
      {
        kind: item.kind,
        id: item.id,
        evidence: "wrong signature",
        signature: "123",
      },
    ])
  );
  await assert.rejects(cli(process.execPath, args), /stale review/);
  const { signature } = await import("./results.mjs");
  await writeFile(
    review,
    JSON.stringify([
      {
        kind: item.kind,
        id: item.id,
        evidence: "checked",
        signature: signature(item),
      },
    ])
  );
  await cli(process.execPath, args);
  const c = JSON.parse(await readFile(path.join(dir, "report/cases.jsonl")));
  assert.equal(c.review, "checked");
});

test("triage separates loader flags, native conversions and file-name collisions", () => {
  const group = (name, stderr = "AssertionError") =>
    classify({
      kind: "upstream",
      id: "test/parallel/test-" + name + ".js",
      status: "failed",
      lexe: { stderr },
    }).group;
  assert.equal(group("esm-import-meta"), "module.graph");
  assert.equal(group("worker-messageport-hasref"), "clone.transfer");
  assert.equal(group("event-emitter-listener-count"), "events.order");
  assert.equal(group("http-transfer-encoding-repeated-chunked"), "http.fields");
  assert.equal(group("net-connect-options-port"), "socket.setup");
  assert.equal(group("crypto-cipheriv-decipheriv"), "crypto.assertion");
  assert.equal(group("fs-write-file-flush"), "fs.operations");
  assert.equal(group("file", "Unknown command: --input-type=module"), "cli.loader");
  assert.equal(group("file", "Unknown command: --snapshot-blob"), "cli.engine");
  assert.equal(
    group("file", "TypeError: Error converting from js 'object' into type 'i32'"),
    "arguments.coercion"
  );
  assert.equal(group("file", "AssertionError: Missing expected rejection"), "arguments.missing-error");
  assert.equal(group("file", "TypeError: class constructors must be invoked with 'new'"), "api.constructor");
  assert.equal(group("file", "Error: Package import specifier '#x' is not defined"), "module.resolve");
  assert.equal(
    group("file", "AssertionError\n+ code: 'ERR_ASSERTION'\n- code: 'MODULE_NOT_FOUND'"),
    "errors.code"
  );
});

test("CSV never contains raw control characters or executable field formulas", async (t) => {
  const dir = await scratch(t),
    input = path.join(dir, "evidence"),
    out = path.join(dir, "result");
  const key = '=member\0name\r\n\u2028"';
  await writeFile(input, serialize([{ ...item, diff: [{ ...item.diff[0], key }] }]));
  await cli(process.execPath, [script("report.mjs"), "--out", out, input]);
  const data = await readFile(path.join(out, "differences.csv"), "utf8");
  assert.ok(data.includes("'=member\\u0000name\\u000d\\u000a\\u2028" + '""'));
  assert.equal(data.split("\r\n").length, 3);
  assert.ok(!data.includes("\0"));
  assert.equal(parseRun(await readFile(input, "utf8"), "x").rows[0].diff[0].key, key);
});

test("only the actual private access site blocks a public claim", () => {
  const id = "test/parallel/test-demo.js";
  const source = "assert(process.moduleLoadList.includes('x'));\nemitter.listeners('x');";
  const prerequisite = privateDependency(id, source, { stderr: "at /tree/" + id + ":1:3" });
  assert.equal(prerequisite, "process.moduleLoadList");
  assert.equal(privateDependency(id, source, { stdout: "at /tree/" + id + ":2:1" }), undefined);
  assert.equal(privateDependency(id, source, { stderr: "at /tree/other.js:1:5" }), undefined);
  const row = {
    kind: "upstream",
    id,
    status: "failed",
    lexe: { stderr: "TypeError: not a function" },
    prerequisite,
  };
  assert.equal(classify(row).group, "internal.binding");
  assert.equal(classify({ ...row, status: "signal", lexe: { signal: "SIGTRAP" } }).priority, "P0");
  const diff = {
    key: "prefix",
    expected: [false, true, true, true, false],
    actual: [false, true, false, true, false],
  };
  assert.equal(classify({ ...item, id: "module/contracts", diff: [diff] }).group, "module.test-reporters");
  assert.equal(classify({ ...item, id: "module/contracts", diff: [diff, diff] }).group, "module.prefix");
});

test("a normal client exit cannot hide a server crash or implicate the wrong runtime", () => {
  const row = {
    ...item,
    kind: "interop",
    id: "h2-read/server",
    observed: { "client.exit": 0, "server.exit": "SIGSEGV" },
  };
  assert.equal(classify(row).priority, "P0");
  assert.equal(classify({ ...row, id: "h2-read/client" }).group, "peer.reference");
  assert.equal(classify({ ...row, id: "h2-read/both" }).priority, "P0");
});

test("an intermittent crash stays visible in both retry orders and in the exported report", async (t) => {
  const fatal = {
    kind: "behavior",
    id: "worker/boundary/stack-limit",
    status: "signal",
    lexe: { signal: "SIGSEGV" },
  };
  const pass = { kind: fatal.kind, id: fatal.id, status: "pass", diff: [] };
  const dir = await scratch(t);
  for (const [a, b] of [
    [fatal, pass],
    [pass, fatal],
  ]) {
    const run = path.join(dir, a.status + ".jsonl");
    const retry = path.join(dir, b.status + "-retry.jsonl");
    const out = path.join(dir, "report-" + a.status);
    await writeFile(run, serialize([a]));
    await writeFile(retry, serialize([b]));
    await cli(process.execPath, [script("report.mjs"), "--retry", retry, "--out", out, run]);
    const report = JSON.parse(await readFile(path.join(out, "cases.jsonl")));
    assert.equal(report.priority, "P0");
    assert.equal(report.group, "worker.stack");
    assert.equal(report.status, "signal");
    assert.equal(report.variable, true);
    assert.equal(report.attempts[0].status, "pass");
    assert.match(report.raw, /signal/);
  }
});

test("the stability gate requires every observation and never clears an earlier failure", async () => {
  const { check } = await import("./stability/check.mjs");
  const empty = check(new Map(), "full");
  assert.equal(empty.missing.length, 415);
  assert.equal(check(new Map(), "native").missing.length, 411);
  assert.equal(check(new Map(), "ci").missing.length, 404);
  const runs = new Map();
  for (const key of empty.missing) {
    const slash = key.indexOf("/");
    const kind = key.slice(0, slash);
    const id = key.slice(slash + 1);
    runs.set(kind + "\0" + id, { kind, id, status: "pass" });
  }
  assert.deepEqual(check(runs, "full"), { passed: 415, missing: [], failures: [], blockers: [] });
  const [a, b, c] = [...runs.values()];
  a.attempts = [{ status: "baseline-failed" }];
  b.variable = true;
  c.status = "timeout";
  runs.set("upstream\0outside", {
    kind: "upstream", id: "outside", status: "signal", lexe: { ...ok, signal: "SIGSEGV" },
  });
  const result = check(runs, "full");
  assert.equal(result.passed, 412);
  assert.equal(result.failures.length, 3);
  assert.equal(result.blockers.length, 1);
});

test("native diagnostics survive parent timeouts, zero exit and clipped logs", async () => {
  const row = { kind: "upstream", id: "test/parallel/test-worker-init-failure.js", status: "timeout" };
  assert.equal(classify({ ...row, lexe: { stdout: "child stderr: Trace/breakpoint trap" } }).priority, "P0");
  assert.equal(classify({ ...row, lexe: { stderr: "thread 'worker' panicked at file.rs:7" } }).priority, "P0");
  for (const stderr of [
    "Assertion failed: (list_empty(&rt->gc_obj_list)), function JS_FreeRuntime, file quickjs.c, line 2547.",
    "lexe: quickjs.c:2547: JS_FreeRuntime: Assertion 'list_empty(&rt->gc_obj_list)' failed.",
    "Error: N-API Env 1 retained JS owners after dispose",
    "File size limit exceeded",
    "child signal: SIGXFSZ",
  ]) {
    assert.equal(classify({ ...row, status: "pass", lexe: { code: 0, stderr } }).priority, "P0");
  }
  assert.equal(classify({ ...row, status: "signal", lexe: { signal: "SIGXFSZ" } }).priority, "P0");
  assert.notEqual(classify({ ...row, lexe: { stderr: "Error: EFBIG: file too large, write" } }).priority, "P0");
  assert.notEqual(classify({ ...row, lexe: { stderr: "Assertion failed: wrong exception" } }).priority, "P0");
  assert.notEqual(classify({ ...row, lexe: { code: 133, stdout: "checking SIGTRAP handler" } }).priority, "P0");
  const lexe = await execute(process.execPath, [
    "-e", "console.log('a'.repeat(4000) + '\\nchild stderr: Segmentation fault\\n' + 'b'.repeat(4000))",
  ], { limit: 256 });
  assert.equal(lexe.code, 0);
  assert.equal(result(lexe), "failed");
  assert.equal(classify({ ...row, status: "failed", lexe }).priority, "P0");
});

test("a swallowed job error cannot pass with a zero exit and clipped stdout", async () => {
  const { signals } = await import("./safety/review.mjs");
  const lexe = await execute(process.execPath, [
    "-e", "console.log('x'.repeat(65529) + '\\nerror executing job: Error: lost\\n' + 'y'.repeat(4000))",
  ], { limit: 256, fileStdio: true });
  assert.equal(lexe.code, 0);
  assert.doesNotMatch(lexe.stdout, /error executing job/);
  assert.equal(result(lexe), "failed");
  const row = { kind: "upstream", id: "test/parallel/test-fs-stat.js", status: "pass", lexe };
  assert.deepEqual(signals(row), ["job-error"]);
  assert.equal(classify(row).priority, "P0");
  const printed = { code: 0, stdout: "error executing job: Error: lost" };
  assert.equal(classify({ ...row, lexe: printed }).group, "process.job-error");
  assert.equal(classify({ ...row, node: printed, lexe: { code: 0 } }).priority, "pass");
  assert.equal(classify({ ...row, lexe: { code: 0, stdout: "checking error executing job: " } }).priority, "pass");
});

test("safety checks require independent evidence, pinned paths and the Node reference", async () => {
  const safety = await import("./safety.mjs");
  const { checkSafety } = await import("./safety/check.mjs");
  const ids = safety.cases().map((t) => t.id);
  assert.equal(new Set(ids).size, 180);
  assert.equal(checkSafety(new Map()).failures.length, 198);
  const valid = (id, control) => safety.validControl(safety.cases().find(t => t.id === id), control);
  assert.equal(valid("crypto.update/hash/hex", { value: "0".repeat(64) }), false);
  assert.equal(valid("crypto.snapshot/sign/subview", { value: "a".repeat(64) }), false);
  assert.equal(valid("vm.budget/context/success", {
    error: null, atReturn: ["done"], later: ["late"],
  }), false);
  const t = safety.cases().find((t) => t.id === "net.bytes/end/hex");
  const row = { ...t, kind: "safety", status: "pass" };
  const runs = new Map([["safety\0" + t.id, row]]);
  assert.equal(checkSafety(runs).failures.length, 198);
  row.observed = row.control = { "server.exit": 0, "client.exit": 0, "client.done": true, "server.body": { length: 5, exact: true } };
  assert.equal(checkSafety(runs).failures.length, 197);
  row.observed = { ...row.control, "server.body": { exact: false } };
  assert.equal(checkSafety(runs).failures.length, 198);
  for (const testCase of safety.cases()) {
    const diff = { ...testCase, kind: "safety", status: "diff", diff: [{ key: "value" }] };
    assert.equal(classify(diff).priority, "P0");
    assert.equal(classify({ ...diff, status: "baseline-bad-output" }).priority, "review");
  }
});

test("safety review retains hidden timeouts and native diagnostics even if a parent succeeds", async () => {
  const { review } = await import("./safety/review.mjs");
  const { checkSafety } = await import("./safety/check.mjs");
  const lexe = await execute(process.execPath, [
    "-e", "console.error('a'.repeat(65526) + '\\nchild signal: SIGFPE\\n' + 'b'.repeat(8000))",
  ], { limit: 256, fileStdio: true });
  assert.equal(lexe.code, 0);
  assert.doesNotMatch(lexe.stderr, /SIGFPE/);
  const pass = { kind: "upstream", id: "test/parallel/test-child-process.js", status: "pass", lexe };
  const skip = { kind: "upstream", id: "test/parallel/test-fs-write.js", status: "unsupported-flag",
    flags: ["--expose-internals"], lexe: { timeout: true, signal: "SIGKILL" } };
  const runs = new Map([["a", pass], ["b", skip]]);
  assert.deepEqual(review(runs).map(r => r.flags), [["native-diagnostic"], ["deadline", "file-operation"]]);
  assert.deepEqual(checkSafety(runs).blockers, [[pass.id, "native.diagnostic"]]);
  assert.equal(classify({ ...pass, status: "baseline-failed", node: lexe, lexe: undefined }).priority, "review");
});

test("a clean peer exit cannot substitute for HTTP/2 finish, byte equality or the reverse HTTP/1 role", async () => {
  const { cases } = await import("./safety.mjs");
  const { checkSafety } = await import("./safety/check.mjs");
  const row = (id, control) => ({ ...cases().find(t => t.id === id), kind: "safety", status: "pass", control,
    observed: structuredClone(control) });
  const ok = { "client.exit": 0, "server.exit": 0, "client.done": true, "client.status": 200 };
  const upload = row("h2.upload/early/65535", { ...ok, "client.finish": false, "server.body": { exact: true, length: 65535 } });
  const pipe = row("http.pipe/legacy", { ...ok, "server.request": ["POST", "/demo?q=1", "sample", "ok"],
    "client.body": { length: 3, exact: true }, "server.body": { length: 3, exact: true } });
  const runs = new Map([upload, pipe].map(r => ["safety\0" + r.id, r]));
  const failed = () => checkSafety(runs).failures.filter(([id]) => runs.has("safety\0" + id)).length;
  assert.equal(failed(), 2);
  upload.observed["client.finish"] = true;
  pipe.reverse = structuredClone(pipe.control);
  assert.equal(failed(), 0);
  upload.observed["server.body"].length--;
  pipe.reverse["client.body"].exact = false;
  assert.equal(failed(), 2);
});
