# Node 24 stability results

> Historical run. The later [safety audit](../safety/RESULTS.md) reproduced missed failures on this build, including a child process signal hidden by its parent timeout. The figures below retain the original classifications.

The [acceptance criteria](README.md) and [six inventories](../scope.json) were fixed against Lexe `44117033`. The December 25, 2026 audit used Node v24.3.0 on the same OS and architecture, seed 12345. The discovery run used a Linux arm64 GNU release build with five workers and a 15 s case limit. The [four pressure producers](../regressions/pressure.txt) each ran alone in a fresh, memory-limited container with a 30 s limit.

## Required behavior

The checks overlap. The 404 CI IDs are a subset of the 411 native IDs. The full gate also requires the four pressure files. The separate file safety matrix compares a fresh Node fixture with a fresh Lexe fixture for every input.

| Check | Linux arm64 GNU | macOS arm64 |
| --- | ---: | ---: |
| Public behavior | 285 / 285 | 285 / 285 |
| Network peer roles | 72 / 72 | 72 / 72 |
| Upstream files in regular CI | 47 / 47 | 47 / 47 |
| WPT registrations | 7 / 7 | 7 / 7 |
| Isolated pressure files | 4 / 4 | Linux only |
| **Required IDs** | **415 / 415** | **411 / 411** |
| Separate file safety inputs | 225 / 225 | 225 / 225 |

### File safety

On macOS arm64 the pre-fix build passed 83 of 225 comparisons. Of 142 differences, 77 mutated files or directory entries on operations that Node rejected, four wrote at the wrong offset and four omitted a change Node made. Eight more differed in cursor or view state with identical files. The rest concerned return values and error delivery. The fixed builds matched Node on every input.

The [unit regressions](../../../tests/unit/fs-fd-async.test.ts) also cover fractional and NaN read offsets, read lengths, invalid later vector entries, shared cursors and metadata changes after a rename. An invalid offset must fail before consuming bytes. Descriptor reads use Node's 32-bit length conversion. An invalid fractional `FileHandle.read` length is rejected safely, since the pinned Node build can abort at the native boundary on this input.

### Other fixes

- Worker arguments, entry preloads, module conditions, stdio and transfer lists follow the tested worker and channel contracts. Worker code cannot replace the host process. A VM context gets a local console.
- Error cloning preserves aliases and cyclic causes. BlockList transfers, address validation, local DNS binding, request metadata, WebSocket subprotocols and close state have direct controls.
- Lone surrogates, text decoding, live URL query iterators and MIME parameter serialization have regression coverage. Locale canonicalization, supported locale lookup and unit formatting still use a compact set of locale data.
- Default SQLite reads of the minimum signed 64-bit integer follow the pinned Node build on each tested platform. Use BigInt for portable integer results.
- Invalid HTTP/2 prefaces reach the server's session error handler. Normal close diagnostics and the public close event now expose their respective stream states. See the [transport tests](../../../tests/unit/http2-client.test.ts).
- Test runner children advertise `NODE_TEST_CONTEXT` and reject recursive launches. The upstream file that invokes itself runs in a separate container so a faulty runtime cannot starve other Node controls. Deprecation warnings respect the suppression and throw flags at the call site.

### Locale availability

The earlier implementation reported every syntactically valid tag as supported. Switching to the compact locale inventory initially dropped Serbian. Comparison with `44117033` confirmed two regressions in the strict and non-strict variants of the same Test262 `DurationFormat.supportedLocalesOf` case. The fix includes Serbian Cyrillic and Latin data, plural forms and duration formatting. All 432 checks of duration text, parts, plural selection and locale lists matched Node across six tag spellings. Six separate `Date.prototype.toLocaleDateString` checks still differed, as before the locale addition. They are outside the required set.

Compared with the development build before that fix, eight Test262 variants moved from failure to pass. These include the two confirmed regressions, two `Segmenter` locale checks and four English digital duration checks. No passing Test262 variant changed to a failure.

### HTTP/2 close ordering

The original Linux build missed the peer's `GOAWAY` on 19 of 100 simultaneous closes. The Linux build with the transport fix received it on all 512 mixed serial and concurrent connections. A first fix also exposed a shutdown `PING` to the application in 24 of 24 runs. Limiting late reads to `GOAWAY` left two failures. The idle server now sends a final `GOAWAY` directly. The peer saw exactly one application ping in each of 160 connections.

A response one byte larger than the initial 65,535-byte window exposed early session teardown. In 12 queued and 12 active responses on `44117033`, the session closed before JS received the last bytes. With the fix, 100 queued, 100 active and 100 idle closes delivered every byte in order. Each stream emitted `end` and `close` before its session emitted `close`. Explicit destruction still releases a paused reader. These stress measurements preceded the locale-only change. The final build also ran the upstream HTTP/2 tests and the [close order regressions](../../../tests/unit/http2-client.test.ts).

## Independent checks

The macOS release build passed all 69 required files in the Node manifest, 33 process lifecycle checks, the HTTP upgrade check and both browser-resolution controls. The smaller API probe covered 53 modules and 58 globals with no new failures or stale allowlist entries. The full JavaScript unit run passed 3,923 tests with nine skips. The skips cover five Temporal cases, two pre-existing stream tests and two Linux filesystem checks. The two filesystem checks ran and passed in the separate Linux timestamp suite (11 of 11). A previous run under concurrent compilation hit the existing five-second timeout in one `crypto-classic` test. It passed with the same timeout on the final build.

The selected Rust suites passed 364 tests, including CLI, loader and resolver coverage. The audit harness passed 28 tests. Clippy passed for the compatibility workflow's crate list. A separate Linux x64 GNU build under emulation passed all 17 SQLite probes against the x64 reference.

## Discovery

| Inventory | Total | Pass | P0 | P1 | P2 | Review |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Node upstream files | 4,160 | 1,406 | 0 | 1,539 | 278 | 937 |
| Public behavior | 311 | 285 | 0 | 0 | 18 | 8 |
| Peer roles | 72 | 72 | 0 | 0 | 0 | 0 |
| API inventories | 59 | 9 | 0 | 0 | 50 | 0 |
| WPT registrations and empty wrappers | 215 | 104 | 0 | 39 | 0 | 72 |
| Test262 variants | 95,448 | 82,203 | 0 | 1,760 | 137 | 11,348 |
| All observations | 100,265 | 84,079 | 0 | 3,338 | 483 | 12,365 |

The gate had no missing, skipped or inconsistent required cases. The full scan recorded no P0 signals. All 3,338 P1 observations fall outside the required set. The scanner marked 3,304 as `candidate` and 34 as `observed` across 103 groups. Multiple cases for the same API or variants of the same script can describe a single defect.

| Largest P1 groups by inventory | Observations |
| --- | ---: |
| Node · `timeout.io` | 156 |
| Node · `arguments.missing-error` | 133 |
| Node · `events.count` | 126 |
| Node · `arguments.validation` | 101 |
| Node · `arguments.coercion` | 87 |
| WPT · `webstreams.pipe` | 8 |
| WPT · `fetch.body` | 5 |
| Test262 · `test262.intl.NumberFormat` | 364 |
| Test262 · `test262.intl.DateTimeFormat` | 218 |
| Test262 · `test262.regexp-modifiers` | 140 |
| Test262 · `test262.regexp-properties` | 138 |
| Test262 · `test262.intl.Locale` | 128 |

### Controls and timeouts

- Of the 4,160 Node files, 1,406 passed, 1,683 failed, 202 timed out and 2 reported different test counts. Another 579 used unsupported flags, 168 were skipped by the platform or Lexe and 120 had a failed, skipped or timed-out Node control.
- WPT recorded 104 passes and 39 failures. 71 Node controls failed and one wrapper could not register a case.
- In Test262, 10,631 variants had unsuccessful Node controls and 716 required unavailable host features. Lexe had 1,885 failures and 13 output mismatches.

### Build identification

All raw Linux inventories use the same SHA-256 digest. The macOS run has its own native digest.

| Release build | SHA-256 |
| --- | --- |
| Linux arm64 GNU | `144500f7906cc49246a7dde823024151cdec4a09a1eea107d92a9a0fc439fde8` |
| macOS arm64 | `fb1845fea8defe6b74d3666566e2c09be6e9886a4b195070df511789bb3f6612` |

### Reading the remaining differences

- The 26 public behavior cases left in discovery were identified before the implementation work. Eight recursive `readdir` callback controls fail on Node. In 16 others Lexe returns byte names where Node rejects the combination of recursion and Buffer encoding. The other two cover the unavailable `node:test/reporters` entry, once through module lookup and once through the reporter exports.
- The 59 inventories compare descriptors, extra members and inherited properties as well as missing APIs. A difference in this lane can coexist with a passing API allowlist check.
- The [raw Node tests](https://github.com/nodejs/node/tree/741975041995a272ff7e378bcbb6d6fa4b93f38f/test/parallel) include behaviors outside the gate. The nested TLS tunnel previously terminated with a protocol error on `44117033`. After peer errors became session-local, the fixture timed out with its listener still open. Reusing the same TCP socket for a second connection failed on both builds.
- `test-child-process-fork-close.js` observed `close` before the expected IPC message when a child exited immediately after sending it. In separate isolated controls both the previous and current builds passed eight times. `test-crypto-dh-odd-key.js` hit the 15 s limit here and passed on the previous development build. The 0.1.18 archive contains the same failure and timeout. Both remain in the discovery totals.
- A check for native failure signals also matched the words “out of memory” in two upstream diagnostics. One compares SQLite error codes for an invalid binding and the other expects a worker heap-limit error. Both were ordinary assertion failures with exit code 1, with no process signal. The runtime still differs on these errors.
- Development scans were kept separate. One run exhausted the process quota through recursive test workers. A later one exposed the extra shutdown ping. All acceptance counts here use the final executable in each environment. Previous builds and focused controls supplied diagnostic evidence only.
