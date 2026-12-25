# Lexe 0.1.18 audit baseline

This is a historical repair queue for [09185b99](https://github.com/Ray-D-Song/lexe/tree/09185b997e7e2f6c568944a35b7c59f947b841d4). The [scanner](README.md) used Node v24.3.0, seed 12345, the [frozen inventories](scope.json) and the Linux arm64 GNU release. Each row uses its own unit. A difference can appear in multiple rows or test variants.

| Inventory | Total | Passed | P0 | P1 | P2 | Review |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Upstream files | 4,160 | 1,306 | 8 | 1,627 | 287 | 932 |
| Public behavior | 310 | 200 | 46 | 32 | 24 | 8 |
| Interop roles | 72 | 43 | 10 | 17 | 2 | 0 |
| API inventories | 59 | 9 | 0 | 0 | 50 | 0 |
| Bundled WPT registrations and empty wrappers | 215 | 94 | 0 | 49 | 0 | 72 |
| Test262 variants | 95,448 | 80,995 | 0 | 1,996 | 136 | 12,321 |
| Total observations | 100,264 | 82,647 | 64 | 3,721 | 499 | 13,333 |

Separate macOS arm64 checks covered 448 cases on a local release build and a selected 222 on the published release. The latter included every observed P0 group. The checks cover overlapping inputs. The Linux results include all 69 required upstream cases passing. Another 122 of 275 expected failures passed in this environment. Their CI expectations remain unchanged.

## P0 reproduction list

Each of these failures also appeared on 0.1.17. Nine groups appeared on Linux. macOS also exposed the append-position issue. Use the [behavior probes](probes/boundaries.cjs), [API contracts](probes/contracts.cjs) and [local peers](probes/peer.cjs) in separate processes. Recheck the listed controls on each target platform.

| Group | Representative ID | Acceptance condition |
| --- | --- | --- |
| `fs.target` | `fs/boundary/lookup` | Resolving the result of recursive `readdir(".")` reads the intended file. Cover dot and dot-slash with names and Dirents. |
| `vm.referrer` | `vm/boundary/script` | The default dynamic loader selects the file next to the supplied filename in all five VM entry points. Keep the absolute URL control. |
| `fs.append-position` | `fs/position/a+/sync/string` | Match the host Node bytes for string, Buffer and vector writes. macOS produced `abcdX` in place of `aXcd`. Linux has different append semantics. |
| `crypto.view` | `crypto-randomfill/contracts` | A byte view at a nonzero offset returns from randomFillSync with the same identity and untouched guard regions. |
| `webcrypto.jwk` | `webcrypto/boundary/public-jwk` | Import the public JWK with the standard RSA-OAEP label. Return JS errors for rejected input. |
| `http.unix-transfer` | `http-custom-unix/client` | Preserve the Unix transport kind and buffered data on custom connection handoff. |
| `http.reentrant-close` | `http-close/contracts` | A getConnections callback can close a listening server once without a Rust borrow panic. |
| `worker.stack` | `worker/boundary/stack-limit` | Recursion produces a JS RangeError in the worker and leaves its parent alive. |
| `worker.teardown` | `test/sequential/test-worker-fshandles-open-close-on-termination.js` | Termination during open/close must release outstanding owners before freeing the runtime. This failure is timing dependent. Also exercise `worker/boundary/io-terminate`. |
| `net.blocklist` | `tcp-client-blocklist/client` and `udp-server-blocklist/server` | Apply matching rules on both sides of TCP and UDP. A denied address must cause no application delivery. Verify both peer roles and keep the allowed UDP echo control. |

Two controls narrowed the Worker failures. With `RUST_MIN_STACK=16777216` the same published binaries on both platforms survived recursion but reported Error instead of RangeError. Treat the extra stack as a diagnostic. Preserve native headroom and the original exception type.

In an instrumented macOS build, in-flight file operations reached `scheduler.yield()` while the VM drained after the initial timer cleanup. The two newly registered immediate callbacks matched the two outstanding functions in the QuickJS dump. Discarding timers once more after the drain let all 36 upstream workers terminate. Prevent late registrations during teardown and check for remaining owners. Linux also exhibited timing-dependent failures that may have other causes.

## P1 and P2

- P1 has 136 triage groups. 108 include at least one reviewed or directly observed difference. Triage the other 28 before assigning implementation changes. The ESM `zlib/drain-esm` probe regressed from 0.1.17. `buffer/boundary/shared-view` changed from a wrong length to an exception. Keep the CommonJS and raw SharedArrayBuffer controls.
- Prioritize HTTP/2 late reads, async iterators, cancellation and multiplexing, HTTP/1 trailers, child and response write pressure, Worker transfers, exit-time scheduling, text conversion and module resolution. Separate QuickJS and Intl candidates from the VM loader. Changing the script cwd cleared 579 Test262 variants with relative imports.
- P2 has 30 groups, 28 with direct observations. Compare descriptors with inheritance and the [documented exclusions](../../docs/compatibility.md). Inspect error codes separately from messages. The five unavailable entry points were already documented.
- The 28 review groups cover baseline failures, unsupported flags, platform skips, private features, registration problems, execution constraints and unstable observations. No review item counts as a pass. A repeated timeout or a forced kill alone cannot establish the cause.

### Evidence behind the queue

- The release comparison covered 5,094 Linux IDs plus the macOS release sample. Both platforms showed the ESM drain regression and the changed Buffer failure. In 0.1.18 ESM microtasks preceded nextTick as in Node. The zlib flush callback ran in a microtask while the pending drain still needed a tick.
- The initial 100,245 IDs were extended with four iterator controls and 15 network roles. The selected IDs and their digests in the final scope include those cases. All 19 were checked on both releases and platforms.
- The upstream no-shim checks selected 469 failures. 457 still failed and 12 skipped. Of the matching diagnostics, 299 included an assertion or callback-count failure. A matching diagnostic establishes a reproducible symptom. The affected public API and fix can still need review.
- Changing only the output channel cleared 123 Test262 variants. They remain in review. The scanner now writes markers independently of the host console. Deleting the array iterator separately broke console forwarding and unhandled rejection delivery. See [the isolated controls](probes/intrinsics.cjs).
- One positive script per selected Test262 file was checked outside `node:vm`. Of 1,104 scripts, 1,089 had matching first diagnostics, one had a different or truncated diagnostic, four passed and ten lacked a working Node control. Count strict and sloppy variants separately for coverage. For triage, group by the first differing behavior.
- Group names describe repair work, including unconfirmed candidates. Counts from different suites or platforms do not define a compatibility percentage. Keep unverified kills, timeouts and skips out of confirmed crash totals.

Generate a new `REPORT.md` with [report.mjs](report.mjs) to see every group, ID and proposed check for a new run. The counts above include focused retries, old-version controls and manual classifications. A single fresh run can differ even with the same selection. Keep the raw streams and review files for every release.
