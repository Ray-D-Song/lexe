# Node compatibility audit

This scanner compares Lexe with the pinned Node executable. The curated [CI manifest](../node-upstream/manifest.json) stays read-only during discovery and audit. CI updates still require the separate explicit `--update-manifest` command.

See the [0.1.18 baseline](BASELINE.md) for audited totals, platform differences and the P0 reproductions.

## Run the regression suite

The Linux compatibility job runs three [reviewed ID lists](regressions/) alongside the existing Node manifest. The 108 distinct IDs retain the original 84 checks and add 23 cases from the 0.1.19 review plus `fs/boundary/write-range`. Each run compares with the host's Node v24.3.0, including platform-specific append behavior.

```sh
git submodule update --init --depth 1 refs/node
for lane in behavior interop upstream; do
  node compat/audit/run.mjs target/debug/lexe --lane "$lane" --require-pass \
    --select "compat/audit/regressions/$lane.txt" --timeout-ms 30000 --jobs 3 \
    > "target/audit-$lane.jsonl" || exit 1
done
node compat/process-lifecycle/check.mjs target/debug/lexe
```

`--require-pass` returns a nonzero exit status for any result other than `pass`, including a skip or failed Node control. The runner still writes the whole selected lane and its end record. Without this flag, completed scans can contain differences. The lists contain [66 behavior cases](regressions/behavior.txt), [22 peer roles](regressions/interop.txt) and [20 upstream files](regressions/upstream.txt). The process checks exercise exit handlers, signal delivery, HTTP/2 teardown and worker termination in disposable child processes.

`fs/boundary/write-range` checks the file bytes and shared cursor after invalid writes through all three APIs. It also records whether an error was thrown, delivered to the callback or returned as a rejected promise. A changed file or cursor is a P0 even when an error was reported.

### Run pressure tests separately

First run the bounded behavior cases above. The [four large upstream cases](regressions/pressure.txt) include producers that write until they encounter backpressure and a Brotli stream with 16 GiB of decoded output. Use the Linux release binary and a fresh memory-limited container per case. This keeps an unbounded producer out of the regular CI process.

```sh
bin=/path/to/lexe-linux-arm64-gnu
while IFS= read -r id; do
  printf '%s\n' "$id" | bash compat/audit/isolated.sh "$bin" refs/node \
    --lane upstream --select - --jobs 1 --timeout-ms 30000 --require-pass \
    > "target/pressure-$(basename "$id").jsonl" || exit 1
done < compat/audit/regressions/pressure.txt
```

## Run the frozen scope

Use Node v24.3.0, Docker and a Linux Lexe executable for Docker's native architecture. Start in the Lexe checkout. Keep the new destination outside the checkout or under `target/`.

```sh
git submodule update --init --depth 1 refs/node
node --test compat/audit/audit.test.mjs
compat/audit/full.sh /path/to/lexe-linux-arm64-gnu refs/node target/audit-018
```

`full.sh` creates the directory once. It writes one JSONL stream per lane in `raw/`, then validates and groups them in `report/`. A partial stream retains its `.partial` suffix. A successful run means that the scan completed, even when the report contains failures. Set `JOBS`, `TIMEOUT_MS` and `SEED` to override the defaults of 6, 15000 and 12345. Record the build revision and features alongside the binary digest.

| Lane | Unit in [scope.json](scope.json) | Coverage |
| --- | ---: | --- |
| upstream | 4,160 files | All top-level `test-*.[cm]js` and `test-*.js` files in parallel, sequential, es-module, async-hooks and module-hooks. The sequential suite runs alone. |
| behavior | 311 cases | Includes 96 readdir combinations, write ranges and side effects, offsets, package scopes, mutable array iterators, Worker/process boundaries and 64 seeded operation sequences with reduction on differences. |
| surface | 59 inventories | 58 public Node builtins and the global environment. Checks CJS, ESM, builtin lookup, own descriptors, prototypes, selected constants and well-known symbols. Extra or inherited members require review. |
| interop | 72 roles | 24 loopback scenarios, including inbound and outbound BlockList enforcement over TCP and UDP. Compare a Node-only control with Lexe as client, server and both peers. The ID describes Lexe's role. |
| wpt | 215 records, optional | Registered cases in Lexe's bundled WPT wrappers, plus an explicit record for each blocked or empty registration. |
| test262 | 95,448 variants, optional | Script, strict, raw or module variants at the revision in Node's `deps/v8/DEPS`. This tests the JS engine through Lexe's VM and loader adapters. |

For the optional lanes, use separate clean source trees at the revisions in `scope.json`. `WPT_PROJECT` is a Lexe checkout with dependencies installed, a `wpt/` checkout and freshly built wrappers. At minimum check out the FileAPI, WebCryptoAPI, console, encoding, fetch/api, hr-time, streams, url and webidl directories of [WPT](https://github.com/web-platform-tests/wpt). `TEST262_TREE` is a checkout of [Test262](https://github.com/tc39/test262) with `test/` and `harness/`. To include both when running the scan, choose a new destination.

```sh
export WPT_PROJECT=/path/to/lexe-with-wpt TEST262_TREE=/path/to/test262
(cd "$WPT_PROJECT" && TEST_SUB_DIR=wpt JS_MINIFY=0 node build.mjs)
compat/audit/full.sh /path/to/lexe-linux-arm64-gnu refs/node target/audit-all
```

## Isolate or replay

Use `isolated.sh` for upstream, WPT and Test262. It mounts the binary, scanner and relevant sources read-only, uses an unprivileged user with no external network, caps memory and process count, and discards temporary storage. The host runner `run.mjs` controls cwd, environment, output size, timeout and the process group. It does **not** sandbox system access. Never point untrusted suites at a developer machine.

```sh
bin=/path/to/lexe-linux-arm64-gnu
compat/audit/isolated.sh "$bin" refs/node --lane upstream --list > target/inventory.txt
compat/audit/isolated.sh "$bin" refs/node --lane upstream --filter 'test-fs-readdir' > target/readdir.jsonl
node compat/audit/run.mjs target/release/lexe --lane behavior --filter '^fs/position/' --out target/native.jsonl
```

`--select` reads exact newline-delimited IDs from a file or from stdin (`-`). Selectors intersect across fields and combine repeated values of one field. Use `--confidence confirmed --confidence observed` for directly supported cases or `--ci xfail --status pass` to review candidates for promotion. Use a fresh output file for each attempt. The following targets just one repair group from an existing report.

```sh
node compat/audit/select.mjs target/audit-all/report/cases.jsonl --kind upstream --group worker.stack > target/worker.ids
compat/audit/isolated.sh "$bin" refs/node --lane upstream --select - --jobs 1 --timeout-ms 30000 < target/worker.ids > target/retry.jsonl
compat/audit/isolated.sh /path/to/previous-lexe refs/node --lane upstream --select - < target/worker.ids > target/previous.jsonl
node compat/audit/report.mjs --full --out target/audit-reviewed target/audit-all/raw/*.jsonl \
  --retry target/retry.jsonl --previous target/previous.jsonl
```

For upstream cases `--direct` bypasses the compatibility harness. Keep direct runs separate. The default harness sets Node test feature markers, including the OpenSSL gate, and suppresses the known-globals and flag respawn checks. If Node reports a test plan, the harness collects Lexe's in-process counters. A silent ordinary script can establish process success only. An unsupported switch is recorded separately even when the best-effort invocation without that switch exits cleanly.

For Test262, `--direct` selects positive strict and sloppy scripts only. It installs helpers by indirect global eval and requires a disposable CommonJS file without `node:vm`. Compare the first failing assertion with the VM run. Top-level bindings, `this`, imports and helper visibility can differ, so keep this diagnostic separate from the frozen run. It cannot be combined with `--checkout-cwd`.

For a controlled environment check use `--checkout-cwd` with upstream or Test262. This runs from the read-only Node checkout or from the Test262 script's directory. Compare with the private-cwd run to find path dependencies. `--file-stdio` is for short upstream rechecks of active resources that otherwise observe the parent pipes. Read-only fixtures, external dependencies, missing build tools or inspector features can still block a control. Code using detached child groups, watch mode or very large buffers can hit container limits. Use bounded public probes for those paths.

## Interpret the evidence

- `summary.json` records runtime, binary SHA-256, platform, seed, attempt settings, selection hashes and per-lane totals. `--full` validates all four required lanes plus any supplied optional lanes. A filtered report omits `--full`. A new scope requires a deliberate review of the changed IDs.
- `cases.jsonl` has one record per ID. `issues.csv` contains all pending cases. `differences.csv` preserves each mismatched observation. `groups.json` and `REPORT.md` show repair queues. Raw file and line numbers retain the control, error and retry evidence. Units vary by lane. Never convert their sum into an API compatibility percentage.
- The parser rejects incomplete streams, duplicates, mixed platforms or binary identities and unexpected retries. Use repeated `--retry`, `--previous` or `--previous-retry` options for more input files. Rechecks preserve earlier statuses. A failure followed by a pass ordinarily remains under review. A P0 remains visible even if another attempt passes. A prior zero exit is only a regression candidate. Check assertion execution and the previous public behavior before calling it a regression.
- Rules in [classify.mjs](classify.mjs) give each case a primary explanation. P0 covers unexpected host crashes, proven wrong targets or writes, and confirmed delivery of a blocked connection. P1 covers functional errors and hangs. P2 covers smaller compatibility gaps, diagnostics and descriptors. `review` keeps skips, controls, execution constraints and unstable results separate. `candidate` is an initial hypothesis, `observed` describes a measured difference, and `confirmed` identifies a reduced or reviewed failure. Several groups can share a fix.
- A human review file passed via `--review FILE.json` is a JSON array of `{kind,id,signature,evidence}` records with optional `origin`, `group`, `priority`, `confidence` and `action`. The signature must still match the case. This adds an interpretation without overwriting raw results or CI expectations.
- The WPT adapter supplies `self` and a registration shim and checks individual wrappers in fresh processes. It cannot supply an entire browser. Test262 requires explicit completion, including `$DONE` for async tests. Its marker uses a captured write function independent of console wrappers and mutable array iterators. Special host hooks are enumerated separately. Script negatives check error type and phase. Module import failures check type only. Fixture lookup and `node:vm` can affect results. These supplemental lanes do not constitute conformance certification.

Run Lexe's own unit, process-lifecycle, protocol, native addon and package fixtures separately under their documented build configurations. They have different dependency and service requirements. See the [fixture guide](../README.md).
