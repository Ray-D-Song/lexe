# Node 24 stability gate

Frozen against Lexe `44117033` before the stability fixes. The reference is Node **24.3.0** on the same OS and architecture as Lexe. Use release builds on Linux arm64 GNU (full discovery) and macOS arm64 (native safety and regression controls). In particular, append semantics follow the host OS.

## Acceptance

1. Zero confirmed P0s. Reject unintended file changes, wrong targets or cursors, corrupt bytes, native crashes, panics and previously confirmed isolation or transport failures. Triage **all** P0 signals in the full scan, including those outside the required lists. A timeout, a failing reference or a process killed by a resource limit needs attribution.
2. Zero failing core P1s. All required cases below must run and pass. A skip, timeout, missing observation, failed control or inconsistent run does not pass. Investigate unstable results and retain the first run. Do not change the reference, expected outputs or case selection to clear a failure.
3. Keep the existing [regressions](../regressions), the separate four pressure checks, the required [upstream manifest](../../node-upstream/manifest.json), process lifecycle and unit suites green. Run the pressure producers with resource limits. Keep distinct case IDs when counting overlaps.
4. Run all six lanes at the revisions and selection digests in [scope.json](../scope.json), seed 12345. Account for all 100,265 IDs including platform skips, unavailable harness features, unsupported flags and failed controls. Publish separate gate and discovery totals. A newly observed failure is a regression only with a passing prior-version control under the same conditions.

## Core P1 selection

- All 72 interop roles and 285 of the 311 public behavior cases. Retain the 24 recursive `readdir` plus Buffer encoding cases as diagnostics. Node fails its own callback control on eight and rejects the other sixteen where Lexe returns byte names. The other two exceptions are `test/contracts` and `module/contracts` which both inspect the unsupported `node:test/reporters` entry. Track all 26 in discovery.
- The 20 required Node files, four isolated pressure files and the 27 additional [upstream files](upstream.txt). This covers the Node files from the previous 39-case follow-up, including the three passing BigInt position controls, plus 13 adjacent file contracts.
- The seven [WPT registrations](wpt.txt) for text encoders, decoders and URL conversion. The public probes also cover Fetch, WebSocket, VM, structured clone, ports, worker and process arguments, package conditions, DNS, BlockList, SocketAddress, iterator mutation and file stream state.
- Direct controls for the reported `Intl.getCanonicalLocales`, `supportedLocalesOf` and English liter unit formatting gaps, including invalid locales and options.

## File safety

The separate side-effect suite freezes the six reproductions from 0.1.19. Run each input independently, including positive controls. Compare completion phase, exception class and code, callback count, bytes read/written, cursor and final files or directory entries from outside the process. Use only disposable fixtures. Validate arguments before opening, writing, truncating, copying or removing a target.

| Family | Combinations | Inputs |
| --- | ---: | --- |
| Truncation | 48 | Six entry points, omitted length, integer, strings, null, boolean, fractional and NaN |
| Vector I/O | 60 | Sync, callback and handle reads and writes, invalid lists, integer and noninteger positions, multiple views |
| Removal | 39 | Sync, callback and promise rm and rmdir, file and directory targets, recursive, force and retry options |
| Copy | 21 | Three cp entry points, option types, conflicting flags and both overwrite policies |
| Open | 15 | Three open entry points, numeric bounds, octal spelling and valid mode |
| Write and append | 42 | Six entry points, mode, encoding, signal and valid inputs |

## Discovery scope

Keep remaining upstream assertions, API descriptors, broader WPT and Test262 variants visible. V8-specific internals, debugger transport, deprecated or explicitly unavailable modules, full ICU data, regex syntax and engine scheduling beyond the core controls are tracked separately. Discovery findings that meet P0 criteria still block acceptance. Never infer overall Node compatibility from the gate's pass rate.
