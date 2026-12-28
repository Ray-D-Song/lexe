# Node compatibility audit

This scanner compares Lexe with the pinned Node executable and checks [Temporal directly against Test262](#temporal-assertions). The curated [CI manifest](../node-upstream/manifest.json) stays read-only during discovery and audit. CI updates still require the separate explicit `--update-manifest` command.

The [stability gate](stability/README.md) and the [five safety boundaries](safety/README.md) define the fixed Node 24 scope. The [P1 inventory](p1/README.md) tracks 3,184 failures from the [safety audit](safety/RESULTS.md). The [P2 inventory](p2/README.md) groups the 327 remaining P2 observations from the [P1 results](p1/RESULTS.md). See the [earlier stability run](stability/RESULTS.md). The [0.1.18 baseline](BASELINE.md) retains the original reproductions.

## Run the regression suite

Use Node v24.3.0 on the same host as Lexe. The original CI gate requires 404 IDs including the [108 earlier checks](regressions/). It covers 285 behavior probes, 72 interop roles and 47 upstream files. CI also checks the Node manifest, two file matrices (225 and 265 cases), 180 safety probes and [18 additional upstream files](safety/upstream.txt). The two lists of upstream files are disjoint.

```bash
set -e
git submodule update --init --depth 1 refs/node
bin=target/debug/lexe
node compat/node-upstream/run.mjs "$bin" --passing-only
node compat/audit/stability/fs.mjs "$bin"
node compat/audit/safety/paths.cjs "$bin"
out=$(mktemp -d)
files=()
for lane in behavior interop upstream; do
  node compat/audit/stability/check.mjs --list "$lane" > "$out/$lane.txt"
  node compat/audit/run.mjs "$bin" --lane "$lane" --select "$out/$lane.txt" \
    --timeout-ms 30000 --jobs 3 --out "$out/$lane.jsonl"
  files+=("$out/$lane.jsonl")
done
node compat/audit/stability/check.mjs --mode ci "${files[@]}"
node compat/audit/run.mjs "$bin" --lane safety --timeout-ms 30000 --jobs 3 --out "$out/safety.jsonl"
node compat/audit/run.mjs "$bin" --lane upstream --select compat/audit/safety/upstream.txt \
  --timeout-ms 30000 --jobs 3 --out "$out/required.jsonl"
node compat/audit/safety/check.mjs "$out/safety.jsonl" "$out/required.jsonl" "${files[@]}"
node compat/process-lifecycle/check.mjs "$bin"
```

The checker rejects missing IDs, skips, failed Node controls and inconsistent attempts in the required set. It also reports P0 signals anywhere in its input. For the 411 native checks, add `wpt` to the loop, provide `--tree "$WPT_PROJECT"` for that lane and use `--mode native`. For a single lane, `run.mjs --require-pass` fails on any non-pass after writing the complete stream.

The file controls run Node and Lexe in separate fresh directories. A parent process checks the resulting bytes and paths alongside the reported errors, completion phase and cursor. Platform-specific behavior, such as append offsets, follows the host's Node executable. The process checks exercise exit handlers, signal delivery, HTTP/2 teardown and worker termination in disposable child processes.

### Check for missed failures

The [path matrix](safety/paths.cjs) adds 243 combinations of path types, operations and timestamps, plus 22 independent stream processes. Node creates the intended files and decoys, then compares target bytes, directory entries, permissions, link counts and timestamps after exit. Alternating descriptor getters and immediate closes expose writes to the wrong file and incomplete writes reported as successful. Each stream runs separately so a late exception cannot hide the other results.

Keep the [safety inventory](safety/scope.mjs) separate from the six discovery inventories. A Node parent inspects files after the caller exits. A separate peer checks body bytes, request metadata and termination. The VM cases check effects again after the caller regains control. Low descriptor limits apply only inside disposable child processes. The TLS probes require the `openssl` command for temporary loopback fixtures.

`full.sh` writes `safety.jsonl`, `file-effects.log`, `path-effects.log`, `process-lifecycle.log` and `review.jsonl` beside the discovery report. It reuses the 18 upstream observations from discovery. Supply both optional trees for full acceptance. The gate rejects incomplete controls, a mismatch on any required path and P0 evidence anywhere in the input. File comparisons also fail the command on an unexpected side effect.

To review **all** raw results from an earlier inventory, including unsupported flags and timeouts, run the following command.

```sh
node compat/audit/safety/review.mjs --full target/audit-all/raw/*.jsonl > target/missed.jsonl
```

The review stream flags cases for investigation. Check the raw output, the Node control and the receiver or filesystem separately. Preserve the first result and explain any nondeterminism. A native crash diagnostic in a child blocks the gate even if a parent masks it. A runtime job error with a successful exit also blocks the gate. The scanner records these diagnostics before output clipping. Timeouts and assertions still require individual review.

The [process tests](../process-lifecycle/check.mjs) use a separate Node parent. They hold a TCP connection open until the server has entered its listener, then reset it. For worker exit they compare both parent messages and a file after the process has exited. These checks can block acceptance even when every required ID and probe passes.

## Run pressure tests separately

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
node --test compat/audit/audit.test.mjs compat/audit/p{1,2}/check.test.mjs
compat/audit/full.sh /path/to/lexe-linux-arm64-gnu refs/node target/audit-018
```

`full.sh` creates the directory once. It writes each lane to `raw/`, running the four pressure files and the self-invoking test runner in separate containers. This prevents an older runtime that spawns test children recursively from exhausting the process limit for unrelated Node controls. The report verifies the union against the original upstream selection before grouping observations in `report/`. A partial stream retains its `.partial` suffix. A successful run requires the automated safety checks to pass. Discovery can still contain differences outside the required lists. Set `JOBS`, `TIMEOUT_MS` and `SEED` to override the defaults of 6, 15000 and 12345. Record the build revision and features alongside the binary digest.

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

Both optional lanes are required for full stability acceptance. With both trees, `full.sh` verifies all six inventories on Linux arm64 and the 415 original required results (411 native checks and four pressure files). It also checks the 18 additional upstream IDs and the supplemental probes. The [process lifecycle suite](../process-lifecycle/check.mjs) runs in a separate container. It checks the observed exit, the final bytes of large or paused pipes and nine file write paths in a child with a low file size limit. Run the unit suite separately.

## Temporal assertions

Temporal has its own source of truth. The scanner selects scripts in a `Temporal/` directory and scripts whose Test262 metadata declares the `Temporal` feature. This covers Date and Intl integration outside the directory. The ordinary Test262 lane applies this rule automatically. Use `--temporal` to run just these cases.

Node starts the runner and schedules processes. Only Lexe loads the Test262 harness, helpers and test body. Each record has `oracle: "test262"`, a Lexe outcome and no Node outcome. Script negatives must match the declared exception type and phase. A zero exit needs exactly one completion marker. A timeout, crash, missing marker or failed assertion fails the check. A missing host feature remains visible as `host-blocked`. Other Test262 tests still run the pinned Node control first.

Use a clean checkout of the Test262 revision in [scope.json](scope.json) and a Linux executable. The 9,149 invocations are part of the existing 95,448 Test262 IDs. The full audit checks their count and sorted ID digest separately so a return to Node-based filtering cannot hide them.

```sh
bin=/path/to/lexe-linux-arm64-gnu
tree=/path/to/test262
compat/audit/isolated.sh "$bin" "$tree" --lane test262 --temporal --require-pass > target/temporal.jsonl
node compat/audit/report.mjs --out target/temporal-report target/temporal.jsonl
```

To replay exactly the 9,087 rows originally marked `baseline.temporal`, extract the IDs from the original report. The new report and the archived report can coexist. A historical Node failure does not supply evidence about Lexe.

```sh
jq -r 'select(.group == "baseline.temporal") | .id' "$old_report/cases.jsonl" > target/temporal-original.ids
compat/audit/isolated.sh "$bin" "$tree" --lane test262 --temporal --select - --require-pass \
  < target/temporal-original.ids > target/temporal-original.jsonl
```

The original selection has SHA-256 `971a1fd752ad030b57be7e8e188ae20598006d7c33d65b0daa8a43222b50cd65` over sorted IDs separated by LF with no trailing LF. [Compatibility results](../../docs/compatibility.md#temporal) distinguish this cohort from the 62 other invocations.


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

For upstream cases the audit passes the complete `// Flags:` list to both Node and Lexe, in order. A failed Node control remains a baseline result. Lexe records `unsupported-flag` only for a startup rejection naming a supplied switch (exit 9, exact `bad option` diagnostic and no stdout). The audit keeps assertions, timeouts, native failures and test counts from the actual flagged invocation. It never retries a test with switches removed.

The default harness starts the test with `Module.runMain` and disables flag respawning. A test using `--loader` or `--experimental-loader` runs its original entry point directly so that the first loader hook sees the real application. The explicit `--direct` option bypasses the harness for the entire selection. Keep those diagnostic runs separate.

The harness enables the TypeScript feature marker when Lexe provides type stripping. For tests gated on crypto support, including tests that load the shared TLS connection fixture, the harness supplies an OpenSSL version marker if Lexe has TLS. This marker permits execution and does not identify the TLS provider. A self-launch or worker can inherit the marker. The harness avoids injecting a TLS preload into permission-restricted children. Other tests see Lexe's own dependency versions. When Node reports a test plan, the harness collects Lexe's in-process counters. A silent ordinary script can establish process success only.

When comparing with the 28 December P2 audit, separate the 579 files previously classified as `unsupported-flag` from the prior passes. For the former, distinguish tests that explicitly request `--expose-internals` from those restricted to public entry points. A blocked private import is evidence about the test prerequisite. It leaves subsequent API assertions unverified.

For Test262, `--direct` selects positive strict and sloppy scripts only. It installs helpers by indirect global eval and requires a disposable CommonJS file without `node:vm`. Compare the first failing assertion with the VM run. Top-level bindings, `this`, imports and helper visibility can differ, so keep this diagnostic separate from the frozen run. It cannot be combined with `--checkout-cwd`.

For a controlled environment check use `--checkout-cwd` with upstream or Test262. This runs from the read-only Node checkout or from the Test262 script's directory. Compare with the private-cwd run to find path dependencies. `--file-stdio` is for short upstream rechecks of active resources that otherwise observe the parent pipes. Read-only fixtures, external dependencies, missing build tools or inspector features can still block a control. Code using detached child groups, watch mode or very large buffers can hit container limits. Use bounded public probes for those paths.

## Interpret the evidence

The [stability gate](stability/README.md) is the release criterion for this scope. Discovery priorities help group the remaining work. P1 findings outside the required IDs stay in the backlog. Investigate every P0 signal, including signals outside the gate. The checker reads the raw data, so a report annotation cannot turn a failed check into a pass. Use the same settings and a pre-change binary for targeted comparisons before labeling a difference a regression.

- `summary.json` records runtime, binary SHA-256, platform, seed, attempt settings, selection hashes and per-lane totals. `--full` validates all four required lanes plus any supplied optional lanes. A filtered report omits `--full`. A new scope requires a deliberate review of the changed IDs.
- `cases.jsonl` has one record per ID. `issues.csv` contains all pending cases. `differences.csv` preserves each mismatched observation. `groups.json` and `REPORT.md` show repair queues. Raw file and line numbers retain the control, error and retry evidence. Units vary by lane. Never convert their sum into an API compatibility percentage.
- The parser rejects incomplete streams, duplicates, mixed platforms or binary identities and unexpected retries. Use repeated `--retry`, `--previous` or `--previous-retry` options for more input files. Raw references use the basename. Give each input a distinct filename, for example by symlinking the archived files with a `previous-` prefix. Rechecks preserve earlier statuses. A failure followed by a pass ordinarily remains under review. A P0 remains visible even if another attempt passes. A prior zero exit is only a regression candidate. Check assertion execution and the previous public behavior before calling it a regression.
- Rules in [classify.mjs](classify.mjs) give each case a primary explanation. P0 covers unexpected host crashes, proven wrong targets or writes, and confirmed delivery of a blocked connection. P1 covers functional errors and hangs. P2 covers smaller compatibility gaps, diagnostics and descriptors. `review` keeps skips, controls, execution constraints and unstable results separate. `candidate` is an initial hypothesis, `observed` describes a measured difference, and `confirmed` identifies a reduced or reviewed failure. Several groups can share a fix.
- A human review file passed via `--review FILE.json` is a JSON array of `{kind,id,signature,evidence}` records with optional `origin`, `group`, `priority`, `confidence` and `action`. The signature must still match the case. This adds an interpretation without overwriting raw results or CI expectations.
- The WPT adapter supplies `self` and a registration shim and checks individual wrappers in fresh processes. It cannot supply an entire browser. Test262 requires explicit completion, including `$DONE` for async tests. Its marker uses a captured write function independent of console wrappers and mutable array iterators. Special host hooks are enumerated separately. Script negatives check error type and phase. Module import failures check type only. Fixture lookup and `node:vm` can affect results. These supplemental lanes do not constitute conformance certification.

Run Lexe's own unit, process-lifecycle, protocol, native addon and package fixtures separately under their documented build configurations. They have different dependency and service requirements. See the [fixture guide](../README.md).
