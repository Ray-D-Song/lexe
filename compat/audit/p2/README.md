# Node 24.3 P2 audit

The [frozen inventory](baseline.tsv) groups every P2 observation from the [27 December P1 audit](../p1/RESULTS.md) by repair area. The comparison uses the same 100,265 IDs on Linux arm64 GNU, Node v24.3.0 and seed 12345. These changes follow the 0.1.20 release tag.

## Results

**311 of 327 observations passed (95.11%).** All IDs passed in 39 of 48 groups. Group names describe the initial symptoms. A later failure at a different assertion stays attached to its original ID.

| Repair area | Closed groups | Passed | Changes |
| --- | ---: | ---: | --- |
| Engine and startup | 21/22 | 139/140 | QuickJS scope, calls, iteration, resizable views, RegExp and error behavior. Startup snapshot serialization, heap diagnostics and worker flags. |
| Runtime | 9/10 | 56/57 | REPL evaluation and formatting, test plans and reporters, user and resource timing, console output, SQLite and time zones. |
| Public APIs | 0/6 | 33/46 | CommonJS and ESM exports, descriptors, inheritance and receivers, including sockets, terminal streams and TLS credentials. |
| Diagnostics | 5/5 | 44/44 | Trace categories, async context, environment access, debug output, warning options and uncaught errors. |
| Directory reads | 1/1 | 16/16 | Buffer names, directory entries and path joins across four root spellings in recursive reads. |
| Argument handling | 0/1 | 13/14 | Validation, error codes, overloads, encoding changes and authenticated cipher errors. |
| Module loading | 3/3 | 10/10 | CommonJS and ESM bytecode cache, JSON imports and Punycode. |

The same observations by suite comprise 158/160 Node upstream files, 102/102 Test262 variants from 99 files, 16/16 filesystem behaviors and 35/49 API inventories. The inventories for `trace_events`, `punycode` and `perf_hooks` appear under their owning repair areas in the table.

## Remaining observations

Two upstream files still fail in the ordinary run.

- `test/parallel/test-snapshot-warning.js` expects the literal command `node --trace-warnings`. Both runtimes use the executable basename. In an isolated control the identical Lexe binary named `node` passed every assertion, including warning redirection. The original Node binary named `lexe` failed at the same line 64. The normal run keeps the name `lexe`.
- `test/parallel/test-crypto-authenticated.js` progressed past its original error reporting mismatch. It now stops when the test requests a short ChaCha20-Poly1305 authentication tag. The original and current implementations both require 16 bytes. The classifier now reports P1 for this same ID. A separate control that used full-length tags passed on both runtimes. The audit kept the original vectors. See the [provider limits](../../../docs/compatibility.md#nodecrypto).

The remaining 14 inventories contain 198 extra fields compared with Node v24.3.0. All 194 missing fields and 1,365 mismatched descriptors were resolved. Of 855 original extra fields, 657 were removed or aligned. Every remaining field was already extra in the original run. A class, its prototype methods and its ESM name count separately.

| Inventory | Extra fields | Examples |
| --- | ---: | --- |
| Globals | 23 | QuickJS iterator and buffer methods, function locations, `Request.agent` and encoding stream tags |
| `node:sqlite` | 46 | Authorizer constants, tag stores, defensive mode and statement metadata |
| `node:crypto` | 39 | Hash and checksum classes and additional named exports |
| `node:fs` | 31 | `FileHandle`, `BigIntStats` and `FSWatcher` constructors and prototypes |
| `node:vm` | 17 | Module constructors available without a flag and `Script.createCachedData` on the prototype |
| `node:process` | 14 | `id` and additional named event methods |
| `node:stream`, `node:stream/consumers`, `node:stream/web` | 14 | Stream predicates, `asIndexedPairs`, `bytes` and encoding stream tags |
| `node:sys`, `node:util` | 6 | `MIMEParams.forEach` and `convertProcessSignalToExitCode` |
| `node:perf_hooks` | 4 | Module-level `timerify` and `eventLoopUtilization` |
| `node:async_hooks`, `node:sea` | 4 | `currentId` and `getAssetKeys` |

Lexe retains these extensions for existing callers. Feature detection and own-key enumeration can observe them. The strict comparison counts each affected inventory as open.

## Verification

On 28 December 2026 the full Linux arm64 GNU run used build `e37c0894330f28ff` (SHA-256 prefix). The matching macOS arm64 build was `cd1952b8cea0759f`. Both include changes made after the release tag. The comparison kept the original scope, classification rules and 15 second timeout.

| Classification | 27 December | 28 December | Change |
| --- | ---: | ---: | ---: |
| Pass | 87,572 | 87,885 | +313 |
| P0 | 0 | 0 | 0 |
| P1 | 50 | 51 | +1 |
| P2 | 327 | 15 | −312 |
| Review | 12,316 | 12,314 | −2 |
| Total | 100,265 | 100,265 | 0 |

All 87,572 previous passes held. The two additional passes were `test-trace-events-async-hooks-dynamic.js` and `test-trace-events-async-hooks-worker.js`. Both previously skipped because trace events were unavailable. The [original 50 P1 cases](../p1/remaining.tsv) remain open. Both strict inventory checks exit with status 1. Review includes failed reference runs, skips and unsupported test infrastructure.

- All 415 stability IDs, 18 additional upstream safety IDs, 180 safety probes, 225 file effects, 265 path and stream checks, and 51 process checks passed on Linux.
- Running the 160 upstream P2 files directly without the harness gave 151 passes, eight skips and the warning failure. The eight skipped files consult OpenSSL availability. The harness lets those tests execute without changing Lexe's public `process.versions` in applications. Seven passed and the authenticated cipher case failed.
- The 102 Test262 variants also passed under AddressSanitizer and UndefinedBehaviorSanitizer in the standalone QuickJS build. A snapshot control restored aliases, cycles, views and closure state twice after removing the builder.
- Node and Lexe passed the SQLite, MySQL, PostgreSQL and HTTP/2 integration fixtures. All 25 PostgreSQL cases ran. A raw HTTP/2 peer also checked that queued settings reach the wire in order and that a withheld acknowledgement cannot stall shutdown.

## Directory path follow-up

Type checking exposed a gap in the original directory fixtures. They exercised Buffer **names** with string roots. Supplying a Buffer or Uint8Array **root** also affects identity, recursion and the timing of a failed join. The [directory tests](../../../tests/unit/fs.test.ts) now exercise both, including traversal order across siblings. The [Linux byte-path test](../../../tests/unit/fs-fd-async.test.ts) distinguishes a non-UTF-8 directory from a file named with the replacement character.

The follow-up builds `01e23739e658a4c8` (Linux) and `e9c7db89719b3f39` (macOS) matched Node on 126 combinations of directory contents, path type, options and API, plus 12 recursive handle checks per platform. The same 292 affected upstream files, 311 behavior cases and 59 surface inventories retained all 662 classifications, including the same 198 extra fields. The eight recursive callback controls in which Node threw outside the callback remain in review. All 180 safety probes, 225 file checks and 265 path checks passed again on Linux.

The final macOS suite had 4,227 passes, nine skips and zero failures. All 674 Rust tests passed. The Windows GNU target passed a cross-compile check. The [type examples](../../../types/smoke/compat-p2.ts) also compiled against the packed declarations in an isolated consumer.

## Reproduce

Follow the [full audit instructions](../README.md#run-the-frozen-scope) with both supplemental suites enabled. The group selector prints exact IDs for focused runs. Only the full scope can verify closure.

```sh
node compat/audit/p2/check.mjs --list upstream engine.snapshot
node compat/audit/p2/check.mjs --list behavior fs.recursive-buffer
node compat/audit/p2/check.mjs "$RUN/report/cases.jsonl"
```

The checker exits with status 1 while any ID remains open. A skip, missing ID, inconsistent retry or priority change cannot satisfy an observation. It lists new failures outside the frozen inventories separately. The `newP0P1` total includes promoted cases. The `escalated` count identifies the subset that started at P2. The original [P1 comparison](../p1/check.mjs) counts the authenticated cipher case as an additional P1. Inspect `report/differences.csv` for the exact descriptor keys and `raw/` for both executions.
