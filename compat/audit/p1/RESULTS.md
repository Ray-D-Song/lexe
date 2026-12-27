# Node 24 P1 results

**3,134 of the 3,184 original P1 cases passed (98.43%).** All cases passed in 589 of the 606 diagnostic groups. The [remaining 50](remaining.tsv) are Node upstream cases. The strict P1 check still exits with status 1.

The [baseline](README.md) comes from the safety run at `87570835`. On 27 December 2026 we compared Lexe with Node v24.3.0 on Linux arm64 GNU using seed 12345 and the same [100,265 IDs](../scope.json). Strict and sloppy executions have separate IDs. The inventory, severity rules and timeouts stayed fixed. A skip, a missing reference, a failed attempt or a change of severity cannot clear a case.

| Suite | Original P1 | Passed | Open |
| --- | ---: | ---: | ---: |
| Test262 | 1,760 | 1,760 | 0 |
| Node upstream | 1,385 | 1,335 | 50 |
| Web Platform Tests | 39 | 39 | 0 |

## Repairs by area

These 15 areas combine related labels from [baseline.tsv](baseline.tsv). Each ID occurs once. All 156 timeouts and 12 incorrect outputs in the original P1 inventory now pass. The groups below describe the original symptoms. For example, an HTTPS case can have a TLS label.

| Area | Frozen | Passed | Changes exercised |
| --- | ---: | ---: | --- |
| Test262 internationalization | 1,240 | 1,240 | Locale and option handling, rounding, dates, unit and duration patterns, range parts |
| Test262 regular expressions | 310 | 310 | Scoped modifiers, Unicode matching, sets and captures |
| Test262 atomics | 108 | 108 | Asynchronous waits, notification, timeouts and shared backing stores |
| Other Test262 | 102 | 102 | Binding initialization, numeric conversions, JSON and reflection |
| Web Platform Tests | 39 | 39 | Fetch body ownership, stream cancellation and reads, URL and Web IDL validation |
| Node HTTP, HTTPS and HTTP/2 | 335 | 333 | Parser events, connection reuse, stream flow control, push, resets and shutdown |
| Node process, CLI, child processes, IPC and cluster | 236 | 232 | Arguments, preloads, piped input, shared stdio, signals, exit status, handle transfer and worker lifecycle |
| Node modules, VM, REPL, test runner and V8 APIs | 155 | 155 | Module formats, hooks and caches, context isolation, input completion, concurrent test files and cancellation |
| Node TLS | 131 | 114 | Trust chains, certificate details, SNI and ALPN, session callbacks and socket ownership |
| Node files, buffers, streams and compression | 115 | 115 | Path encoding, descriptor lifetime, growing files, watcher snapshots, resizable buffers and stream errors |
| Node TCP, UDP and DNS | 114 | 114 | Lookup, connection attempts, socket state and datagram receive lifecycle |
| Node asynchronous context and events | 100 | 100 | Async IDs, context propagation, one-millisecond intervals, listener dispatch and cleanup |
| Node crypto and WebCrypto | 81 | 54 | Key metadata and usage, signature parameters, input validation, cloning and binary encodings |
| Node workers and messaging | 33 | 33 | Worker exit, transfers, port queues and shared memory |
| Other Node tests | 85 | 85 | URL, diagnostics, errors, utilities, SQLite and other API contracts |

## Remaining failures

The 50 files span 17 original diagnostic groups. Grouping by the first blocking requirement gives ten categories. There are 27 crypto cases, 20 TLS and HTTPS cases including one CLI option, and three runtime identity cases. The [file list](remaining.tsv) maps each path to its requirement and original group. The checker uses the full baseline and never reads this list.

| Requirement | Files | Current behavior |
| --- | ---: | --- |
| Restricted key sizes | 16 | Fifteen files request 512-bit RSA. The bit-length test requests 513-bit RSA and 2,049-bit DSA. The default RSA provider requires at least 1,024 bits. |
| Triple DES | 3 | The default provider lacks the requested CBC and key-wrap algorithms. |
| Encrypted private key output | 4 | Three files require traditional SEC1 or PKCS#1 PEM encryption. One requires AES-128-ECB for PKCS#8. Encrypted PKCS#8 with AES-CBC is supported. |
| Key conversion and import | 2 | One file exports a non-extractable WebCrypto key via `KeyObject.from`. Lexe preserves the restriction. The other needs a 1,025-bit DSA fixture outside the supported parameter sizes. |
| OpenSSL provider behavior | 2 | One file expects FIPS provider behavior. One checks a cipher inventory that includes `AES256-SHA` and `TLS_AES_128_CCM_8_SHA256`. |
| TLS protocols and cipher options | 12 | These files require protocol versions below TLS 1.2, other key exchange or cipher suites, external PSK callbacks or reduced OpenSSL security levels. |
| TLS key logging | 3 | HTTPS, TLS 1.3 and the CLI expect exported traffic secrets. |
| HTTPS verification | 3 | Lexe does not disable certificate verification process-wide via `NODE_TLS_REJECT_UNAUTHORIZED=0`. |
| TLS renegotiation | 2 | The backend disables renegotiation. |
| Node bootstrap and runtime identity | 3 | The tests compare Node's internal startup list, `process.release.name` and exact library versions. Lexe reports its own runtime and engine. |

## Verification

The Linux run retained all 84,226 prior passes and found no new P0 or P1 cases. Counting raw results separately from the classifier gave the same 87,572 passes over 100,265 IDs. The remaining results were 0 P0, 50 P1, 327 P2 and 12,316 requiring review. Review includes tests the reference Node build could not run. These do not contribute to pass totals. For the P1 files with test plans, both runtimes reported the same counts per file, including 11 skipped and two todo subtests in total.

- All 433 required Linux cases passed. The release builds on Linux and macOS passed 180 additional probes, 225 file checks, 265 path and stream checks, and 51 process lifecycle tests each.
- On macOS, 4,150 unit tests passed and 9 were skipped. The API comparison covered 53 modules and 58 globals with no failures or stale exceptions. Both browser-platform tests passed. The Rust workspace passed 671 library and binary tests. The scanner passed 38 tests.
- Node and Lexe agreed on the SQLite fixture. The MySQL and HTTP/2 fixtures passed, together with all 25 PostgreSQL cases, including TLS, cancellation and recovery.
- A separate CLI run used one ordinary script from each of 357 original diagnostic groups without the harness. It passed 354 and failed none. Three tests skipped because the shared `tls-connect` fixture checks for OpenSSL. They remain skipped in this comparison. An independent test used all four Node and Lexe client/server pairings. All 16 handshakes gave the expected results for an untrusted issuer, adding a CA to the context, and supplying an intermediate certificate either separately or in a chain.
- Separate controls exercised 12 key generation scenarios at supported key sizes and HTTPS requests with a trusted test CA. Both runtimes accepted the same outputs and requests. These controls do not replace the frozen tests.

The independent safety review flagged 21 records. Eighteen require unsupported flags. The other three involve the display of custom Buffer properties, a missing private `_tls_common` module and certificate rejection in `test-https-strict.js`. The first two remain P2. The certificate case remains P1.

## Timing and CLI regressions

An earlier build timed out in `test-fs-read-stream-pos.js`. The timer loop had added a four-millisecond minimum after JavaScript normalized the requested delay. Repeating timers also accumulated a rounding delay on every wake. After both fixes the growing-file case passed 32 trials with four processes at a time. It finished in 742 ms in the final audit under the original 15-second limit. Regression tests cover the requested deadline, slow callbacks and continuation after a short read.

- In an earlier run the Node reference for `test-without-async-context-frame.mjs` exceeded 15 seconds. That observation remained unverified in that run. The final audit used four concurrent jobs, down from five. Both runtimes completed the same 27 subtests under the original limit. Node took 7.13 seconds and Lexe took 7.65 seconds.
- `test-node-output-eval.mjs` exposed a hang when two child streams shared a standard output. The first EOF could close the destination and strand the other reader. The CLI also required an expression after `-p` even when input was piped in. The two regressions are covered by the [child process](../../../tests/unit/child_process.test.ts) and [CLI](../../../tests/unit/process_async_errors.test.ts) tests. The upstream test completed in 347 ms. Its four diagnostic snapshots still differ from V8 and remain one P2 case.

## Reproducing the comparison

The local builds still report version 0.1.19. Their SHA-256 prefixes are `1ef2702553c44b35` on Linux arm64 GNU and `b760c32c6f74b842` on macOS arm64. These results apply to those builds.

The [test harness](../../node-upstream/harness.cjs) uses `Module.runMain` to preserve entry-point semantics. Its TLS and TypeScript capability markers allow Node's own tests to run. The TLS marker also follows tests that relaunch themselves. These markers are confined to the harness. The [CI manifest](../../node-upstream/manifest.json) now requires 90 passes, including 20 former P1 cases and a backpressure control.

Use `JOBS=4` with both optional suites in the [full audit](../README.md#run-the-frozen-scope). Set `RUN` to the audit output directory. The strict check prints each unresolved ID with its original group.

```sh
node compat/audit/p1/check.mjs "$RUN/report/cases.jsonl"
```
