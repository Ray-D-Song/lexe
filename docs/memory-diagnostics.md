# Memory diagnostics

Lexe provides explicit QuickJS diagnostics in release builds. Collection runs in
this runtime, not in a second process. The JavaScript APIs also work inside
compiled executables. No remote Inspector server is started.

**Current coverage is incomplete.** The snapshot exposes the GC graph and named
properties, arrays, closures, Map/Set values, strings, and ArrayBuffer backing
stores. External references are grouped under `unattributed external roots`.
WeakMap ephemeron attribution and named Rust/N-API owner registration are not yet
complete. These files must not be used to claim complete ownership coverage or
prove the absence of leaks. `capabilities()` reports those limits, and each file
contains a `lexe.coverage` field. String display values and labels are bounded to their display buffers;
reported allocation sizes are not limited to the displayed prefix.

## Process memory

Use `process.memoryUsage.rss()` to sample resident memory without traversing the QuickJS heap. RSS covers the entire process, including native allocations and worker threads.

The full `process.memoryUsage()` call walks the current runtime. `arrayBuffers` reports the byte lengths of live ArrayBuffer and SharedArrayBuffer backing stores, including buffers used by typed arrays. A view adds no extra backing store. Detached buffers contribute zero. `external` and `v8.getHeapStatistics().external_memory` currently report this same buffer total. They do not account for every native allocation. Heap totals exclude buffer data charged to the QuickJS allocator. Avoid summing `external` and `arrayBuffers`, or adding these counters to RSS.

## JavaScript API

```js
import {
  capabilities, getMemoryStats, collectGarbage,
  writeHeapSnapshot, startHeapSampling, stopHeapSampling,
} from 'lexe:diagnostics';
import { writeFileSync } from 'node:fs';

console.log(capabilities(), getMemoryStats());
collectGarbage();
writeHeapSnapshot('before.heapsnapshot');
startHeapSampling({ samplingInterval: 512 * 1024, stackDepth: 64 });
// Perform the workload, then wait for its requests/connections to finish.
writeFileSync('allocations.heapprofile', JSON.stringify(stopHeapSampling()));
collectGarbage();
writeHeapSnapshot('after.heapsnapshot');
```

`node:v8.writeHeapSnapshot()` and `getHeapSnapshot()` use the same exporter.
`getHeapSnapshot()` returns a file-backed Readable. Its private descriptor
is unlinked on Unix before writing and marked for deletion on close on Windows.
Reading takes one 64 KiB chunk at a time without creating file I/O promises.
This allows snapshot capture inside a Promise hook. Consume or destroy the
stream to release the descriptor promptly. File permission checks still apply.
`Worker.getHeapSnapshot()` requests collection on the worker's own JS thread and
returns a promise for that stream. Each file describes one runtime. Worker files
are not simultaneous process-wide snapshots.

For collection timing, `--trace-gc` writes the process ID, QuickJS allocator
bytes before and after each cycle collection, and elapsed milliseconds to
stdout. `--no-trace-gc` turns it off. With `--expose-gc`, `gc()` collects
synchronously and `gc({ execution: "async" })` returns a promise that resolves
after collection in a later event-loop turn. Workers inherit these process flags.

An active `v8.GCProfiler` samples heap counters immediately before and after
each collection. This adds two heap walks per recorded collection, excluded
from the collection duration. `externalMemory` counts live buffer storage,
`peakMallocedMemory` is the largest sampled allocation total in the profile,
and `totalHeapSizeExecutable` counts QuickJS bytecode. Global handle counters
are zero. There is one `quickjs` space. Use `--trace-gc` for a lower-overhead
measurement when you only need allocator totals and elapsed time.

`getMemoryStats()` reports QuickJS heap statistics, JS object wrapper counts by
class, diagnostic identity/sample counts, and on Linux RSS plus file/socket
descriptor counts. Wrapper counts are not the number of open native resources.
RSS includes memory outside QuickJS; subtraction is not a native leak measurement.

Sampling covers allocations passing through the QuickJS allocator after sampling
starts. It records surviving samples and their estimated weights, with JS source
locations where available. It excludes external native allocations. It is not a
full allocation census. Only one sampling session may be active per runtime.
Repeated snapshots preserve object IDs while those objects remain alive;
IDs from different runtime IDs must not be compared.

Capture pauses the owning JS thread and needs memory proportional to the graph.
Serialization is chunked, but graph storage and the string table still consume
memory. A snapshot can contain application data. POSIX snapshot files are created
with mode 0600. Capture on an isolated instance before using it in production.

## Startup options and signals

```sh
lexe --heap-prof --heap-prof-dir=./profiles app.mjs
lexe --heapsnapshot-signal=SIGUSR2 --diagnostic-dir=./profiles app.mjs
```

The output directory must already exist. `--heap-prof-interval` controls the mean
byte interval (default 524288); `--heap-prof-name` selects a filename. A profile is
written on a normal JavaScript `process` exit event; crashes, forced termination,
and exits bypassing the JS lifecycle do not guarantee a file.

Compiled applications keep their arguments intact. Use `LEXE_OPTIONS` to supply
runtime diagnostic options; quotes are supported and non-diagnostic options are
rejected:

```sh
LEXE_OPTIONS='--heap-prof --heap-prof-dir=./profiles' ./my-application
LEXE_OPTIONS='--heapsnapshot-signal=SIGUSR2 --diagnostic-dir=./profiles' ./my-application
kill -USR2 APPLICATION_PID
```

Only explicit `--heapsnapshot-signal=SIGUSR2` installs the Unix signal handler.
Requests are queued to the JS thread and coalesced while pending. Collection waits
for a safe event-loop turn; it cannot interrupt a synchronous JavaScript loop.
Windows uses the JavaScript API instead of Unix signals.

In-process `node:inspector.Session` supports HeapProfiler enable/disable,
collectGarbage, takeHeapSnapshot and sampling start/get/stop. Snapshot data is
emitted as `HeapProfiler.addHeapSnapshotChunk`. The [loopback endpoint](compatibility.md#nodeinspector)
supports heap counters and garbage collection. Heap snapshots and allocation
sampling require an in-process session. Cross-thread sessions are unavailable.

## Analyze files

Load `.heapsnapshot` files into Chrome DevTools Memory and compare snapshots from
one warmed-up runtime, before and after repeatable load and idle/GC periods. Load
`.heapprofile` as a sampling profile to inspect allocation call stacks.
The exporter targets Chrome's snapshot schema; a successful schema test does not
replace checking actual DevTools import and ownership semantics.

For a terminal summary:

```sh
python3 scripts/memory/compare.py before.heapsnapshot after.heapsnapshot
lexe compat/memory/leak-fixture.mjs /tmp/lexe-memory-fixture
```

The comparison prints shallow bytes, counts and represented strong root paths.
It does not calculate dominator retained sizes or automatically label objects as
leaks. The fixture deliberately retains objects in B and releases them in C.

## Linux native memory

```sh
scripts/memory/build-native.sh heaptrack
heaptrack target-memory-heaptrack/x86_64-unknown-linux-gnu/diagnostics/lexe app.mjs

scripts/memory/build-native.sh asan
ASAN_OPTIONS=detect_leaks=1:abort_on_error=1 \
  target-memory-asan/x86_64-unknown-linux-gnu/diagnostics/lexe app.mjs
```

Both builds retain symbols and use the system allocator. ASan requires Rust
nightly and Clang. QuickJS uses Cargo's sanitizer configuration; bundled SQLite
uses `LEXE_SQLITE_SANITIZE=address`. Native addons and external libraries need
separate instrumentation. The build writes a checksum and build-information file
beside the runtime. Use `compile --executable --runtime-dir` to explicitly select
that diagnostic runtime for a compiled reproduction.

LeakSanitizer detects unreachable native allocations on supported exits; memory
still reachable from roots, uninstrumented allocations and allocator caches need
separate analysis. Heaptrack supplies allocation/free stack traces. Neither tool
can be retroactively enabled on a statically linked musl release executable.

## Sonar isolation workload

With Node 24+ as the driver, run:

```sh
node compat/memory/sonar-workload.mjs /path/to/diagnostic/lexe \
  /path/to/sonar/dist/bundle.mjs /tmp/sonar-memory-run
```

The driver starts its own Sonar on an ephemeral loopback port, disables Redis
registration, and creates a separate database. It exercises HTTP/WebSocket
ingestion, large frames, listing, forced legacy backfill and recording download,
then captures A/B/C snapshots and memory statistics around repeated rounds.
An unsupported WebSocket handshake fails the workload explicitly; `--http-only`
runs the HTTP paths independently. The local Lexe/Sonar run now validates WebSocket ingestion and a clean close
handshake, including the exact indexed frame count. See `compat/http-upgrade/check.mjs`
for independent wire-level upgrade, rejection, CONNECT and pipelining checks.

The output directory retains the disposable data and diagnostic files for
analysis. Never point this driver at production data or reuse production output
paths. Its wrapper bridges Lexe's existing generic `signal` event to the Sonar
handlers; this does not modify the deployed application.

## Remaining acceptance requirements

This is experimental infrastructure, not completed Node/Bun diagnostic parity.
Precise named host-owner roots, complete WeakMap ephemeron semantics, native
resource ownership/byte accounting and source-map remapping remain incomplete.
Native ASan/heaptrack builds, DevTools import, five-run overhead thresholds, and
macOS/Windows/musl runtime checks have not been validated locally. CI integration
checks are added for the existing Linux/macOS/Windows jobs and the release matrix, including musl. Production replacement
is outside these changes.
