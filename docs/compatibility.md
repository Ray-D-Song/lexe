# Compatibility matrix

> [!NOTE]
> This matrix tracks the [API probe](../compat/api-surface/probe.mjs) against Node.js 24.3.0. A check mark means the entry point is available. [Unit tests](../tests/unit), [process tests](../compat/process-lifecycle/check.mjs) and [required Node tests](../compat/node-upstream/manifest.json) cover selected behaviors. A passing export check alone does not establish behavioral equivalence.
>
> The API probe checks 58 built-in modules and 58 globals. The 28 December audit with original startup flags repeated the [same 100,265 IDs](../compat/audit/README.md#run-the-frozen-scope) on Linux arm64. All 87,885 passes from the [P2 audit](../compat/audit/p2/README.md) held. The new run recorded 88,152 passes, 0 P0, 170 P1, 27 P2 and 11,916 awaiting review.
>
> The [Temporal follow-up](#temporal) resolved 9,148 of those review entries, including 61 under Date and Intl. One additional case had passed previously. All 9,149 invocations passed the Test262 assertions on Lexe. This leaves 2,768 entries from that historical review list outside the Temporal check. The full audit totals above remain the original snapshot.
>
> A [targeted review](#runtime-and-diagnostic-differences) covered 52 runtime and 29 detail differences from those 2,768 IDs. The table separates individual observations from complete upstream file results.
>
> The [updated scanner](../compat/audit/README.md#isolate-or-replay) ran 579 files previously excluded by their startup flags. With the same flags on both builds, passes rose from 136 to 265. The 170 P1 observations include 51 previously known cases and 119 from this group. Of those 119, 115 request `--expose-internals`. A missing private binding prevents the test from checking subsequent public calls.
>
> Follow-up checks on later patches are separate from the totals above. Three more P1 files passed in the 135-case UDP and CLI rerun. The HTTP/2 rerun preserved all 300 upstream outcomes (267 passes) and passed all 33 interoperability cases. The file and path rerun preserved all 337 outcomes (306 passes). Separate public API tests cover [directory option changes](../tests/unit/fs.test.ts) even when a Node test requires private filesystem bindings.
>
> The [stability checks](../compat/audit/stability/README.md) passed all 415 required IDs. The [safety checks](../compat/audit/safety/README.md) passed 18 more IDs and 180 independent probes. [File arguments](../compat/audit/stability/fs.mjs), [paths and streams](../compat/audit/safety/paths.cjs) and [process lifecycle](../compat/process-lifecycle/check.mjs) passed 225, 265 and 51 checks respectively.
>
> Earlier results cover the [P2 observations](../compat/audit/p2/README.md#remaining-observations), [P1 fixes](../compat/audit/p1/RESULTS.md), [five safety boundaries](../compat/audit/safety/RESULTS.md), [first stability run](../compat/audit/stability/RESULTS.md) and [0.1.18 baseline](../compat/audit/BASELINE.md).

| [Node.js API](https://nodejs.org/api/index.html) | Node.js | lexe | Key differences from Node.js |
| --- | --- | --- | --- |
| node:assert | ✔︎ | ✔︎ | — |
| node:assert/strict | ✔︎ | ✔︎ | Strict comparison methods |
| node:async_hooks | ✔︎ | ✔︎ | `AsyncLocalStorage`, `AsyncResource`, and on-demand `createHook()` lifecycle tracking ([notes](#nodeasync_hooks)) |
| node:buffer | ✔︎ | ✔︎ | 31-bit `MAX_LENGTH` (`2147483647`) due to QuickJS-ng `ArrayBuffer` limit ([notes](#nodebuffer)) |
| node:child_process | ✔︎ | ✔︎⚠️ | [Child lifecycle and output](#nodechild_process). Missing internal `_forkChild` |
| node:cluster | ✔︎ | ✔︎\*⚠️ | Unix worker coordination, shared UDP sockets and TCP handle passing ([notes](#nodecluster)). Windows fork workers are unavailable. |
| node:console | ✔︎ | ✔︎ | — |
| node:constants | ✔︎ | ✔︎ | — |
| node:crypto | ✔︎ | ✔︎⚠️ | Classic crypto, WebCrypto, SPKAC `Certificate` and key objects. Available algorithms and key formats depend on the backend ([details](#nodecrypto)). |
| node:dgram | ✔︎ | ✔︎⚠️ | `sendBlockList` rejects blocked UDP destinations on send or connect. `receiveBlockList` drops matching datagrams before the `message` event. Unbound buffer operations report `ERR_SOCKET_BUFFER_SIZE` with `EBADF` on Unix or `ENOTSOCK` on Windows. A zero buffer size preserves the OS setting. The internal `_createSocketHandle` is missing. |
| node:diagnostics_channel | ✔︎ | ✔︎ | — |
| node:dns | ✔︎ | ✔︎ | [Resolver cancellation and local addresses](#nodedns) |
| node:dns/promises | ✔︎ | ✔︎ | [Resolver cancellation and local addresses](#nodedns) |
| node:domain | ✔︎ | ✔︎ | Legacy domains propagate through native callbacks and promise reactions. |
| node:events | ✔︎ | ✔︎ | [Listener identity, errors and cancellation](#nodeevents) |
| node:fs | ✔︎ | ✔︎⚠️ | [Copy and write behavior](#nodefspromises). `lchmod` and `lchmodSync` are undefined on Linux, matching Node |
| node:fs/promises | ✔︎ | ✔︎⚠️ | [File copying, handles and cancellation](#nodefspromises) |
| node:http | ✔︎ | ✔︎\* | [Streaming, connection pooling and limits](#nodehttp) |
| node:http2 | ✔︎ | ✔︎⚠️ | Native HTTP/2 (`createServer`, `createSecureServer`, `connect`, `performServerHandshake`, streaming request/response bodies & trailers, multiplexed streams, server push) ([notes](#nodehttp2)) |
| node:https | ✔︎ | — | Requires TLS feature build; follows `node:tls` security policy ([notes](#nodehttps)) |
| node:inspector | ✔︎ | ✔︎⚠️ | In-process sessions and a loopback HTTP/WebSocket endpoint ([details](#nodeinspector)). |
| node:inspector/promises | ✔︎ | ✔︎⚠️ | Promise-based sessions with the same [inspector limits](#nodeinspector). |
| node:module | ✔︎ | ✔︎ | TypeScript stripping, worker `register`, on-disk bytecode compile cache, `Module._load`, and CJS/ESM loader ([notes](#nodemodule)) |
| node:net | ✔︎ | ✔︎⚠️ | `blockList` checks each resolved TCP address before connecting and drops blocked peers before the server callback. Blocked attempts report `ERR_IP_BLOCKED`. Aborting the connection signal also closes a connected socket with `ABORT_ERR`. `resetAndDestroy()` sends a TCP reset. A reading peer receives `ECONNRESET`. Missing `_createServerHandle` and some `SocketAddress` and `BlockList` static helpers |
| node:os | ✔︎ | ✔︎ | — |
| node:path | ✔︎ | ✔︎ | — |
| node:path/posix | ✔︎ | ✔︎ | POSIX path semantics |
| node:path/win32 | ✔︎ | ✔︎ | Windows path semantics |
| node:perf_hooks | ✔︎ | ✔︎ | — |
| node:process | ✔︎ | ✔︎⚠️ | Lexe identity, Unix `execve`, domain propagation and a subset of internal bindings ([notes](#nodeprocess)). |
| node:punycode | ✔︎ | ✔︎ | Legacy Punycode module with UCS-2 helpers and domain conversion. |
| node:querystring | ✔︎ | ✔︎ | — |
| node:readline | ✔︎ | ✔︎ | — |
| node:readline/promises | ✔︎ | ✔︎ | — |
| node:repl | ✔︎ | ✔︎\* | JS implementation (`REPLServer`, `start()`, `writer`, `Recoverable`, `REPL_MODE_*`, dot commands, completion, and history) |
| node:sea | ✔︎ | ✔︎ | Asset APIs supported; Lexe uses its own compiled SEA container format ([notes](#nodesea)) |
| node:sqlite | ✔︎ | ✔︎⚠️ | [64-bit integer handling and limits](#nodesqlite) |
| node:stream | ✔︎ | ✔︎\* | `compose()` handles backpressure across stages. A synchronous write failure in `pipeline()` stops upstream reads before deferred error delivery |
| node:stream/consumers | ✔︎ | ✔︎\* | Collect a readable as bytes, text, JSON or a Blob |
| node:stream/promises | ✔︎ | ✔︎\* | JavaScript stream implementation |
| node:stream/web | ✔︎ | ✔︎ | — |
| node:string_decoder | ✔︎ | ✔︎ | — |
| node:sys | ✔︎ | ✔︎ | Legacy alias of `node:util`. |
| node:test | ✔︎ | ✔︎\*⚠️ | [JavaScript test runner](#nodetest) |
| node:test/reporters | ✔︎ | ✔︎\* | Built-in reporters and CLI destinations ([notes](#nodetest)). |
| node:timers | ✔︎ | ✔︎ | Timers preserve one-millisecond deadlines. Intervals skip missed ticks. A callback can cancel a later callback in the same batch. Numeric IDs and decimal strings work with `clearTimeout`. An unreferenced immediate alone allows exit |
| node:timers/promises | ✔︎ | ✔︎ | Invalid delay types reject. Aborting an interval leaves already queued ticks available before the iterator reports `AbortError`. |
| node:tls | ✔︎ | ✔︎⚠️ | TLS 1.2 and 1.3, certificate validation, ALPN, SNI and session resumption. Backend-specific options and restrictions are listed [below](#nodetls). |
| node:trace_events | ✔︎ | ✔︎⚠️ | Reference-counted categories and Chrome Trace Event files for selected Lexe operations ([notes](#nodetrace_events)). |
| node:tty | ✔︎ | ✔︎ | [Terminal streams](#nodetty), window sizes and color detection |
| node:url | ✔︎ | ✔︎ | `URL` and `URLSearchParams` replace lone surrogates with U+FFFD. Iterators observe subsequent query edits |
| node:util | ✔︎ | ✔︎ | `promisify` honors custom functions and named results such as DNS addresses and families. Promisifying a function that returns a promise emits `DEP0174` on use. |
| node:util/types | ✔︎ | ✔︎ | — |
| node:v8 | ✔︎ | ✔︎⚠️ | QuickJS heap statistics, profiling, function coverage and Lexe startup snapshots ([details](#nodev8)). |
| node:vm | ✔︎ | ✔︎⚠️ | Module-level `runIn*Context` functions accept a filename string. `Script` instance methods expect an options object. A new context has a local console with no output sink unless the caller supplies one. With `USE_MAIN_CONTEXT_DEFAULT_LOADER`, `Script`, `runIn*Context` and `compileFunction` resolve relative imports from that filename and use the main module cache. Available APIs include `Script`, `createContext`/`isContext`, `runIn*Context`, `compileFunction`, `SourceTextModule`, `SyntheticModule`, `measureMemory`, `cachedData`, `timeout`, `codeGeneration`, `microtaskMode`, `importModuleDynamically` |
| node:wasi | ✔︎ | ✔︎⚠️ | WASI Preview 1 (`WASI({ version: 'preview1', args, env, preopens, returnOnExit, stdin, stdout, stderr })`, `wasiImport`, `getImportObject()`, `start()`, `initialize()`, JS overrides); backed by `wasmz` (no WASI Preview 2) ([details](#nodewasi)) |
| node:worker_threads | ✔︎ | ✔︎ | OS-thread worker isolates, `SHARE_ENV`, piped stdio, `resourceLimits`, and `SharedArrayBuffer`; QuickJS-backed `Worker.prototype.getHeapSnapshot()` ([notes](#nodeworker_threads)) |
| node:zlib | ✔︎ | ✔︎ | [Output limits, gzip members and info](#nodezlib) |

| [lexe API](https://github.com/Ray-D-Song/lexe/blob/main/API.md) | Node.js | lexe |
| --- | --- | --- |
| lexe:hex | ✘ | ✔︎ |
| lexe:qjs | ✘ | ✔︎ |
| lexe:util | ✘ | ✔︎ |
| lexe:xml | ✘ | ✔︎ |

| [Web Platform API](https://min-common-api.proposal.wintertc.org/) | lexe | Key differences from standard / Node.js |
| --- | --- | --- |
| COMPRESSION | ✔︎ | — |
| CONSOLE | ✔︎ | — |
| DOM | ✔︎ | — |
| ECMASCRIPT | ✔︎ | QuickJS-ng engine with a 31-bit `ArrayBuffer` limit, experimental `ShadowRealm` and a subset of V8 stack frames ([notes](#ecmascript)) |
| ENCODING | ✔︎ | `TextEncoder` replaces lone surrogates with U+FFFD. `encodeInto` consumes only complete code points that fit in the destination |
| FETCH | ✔︎ | Supports HTTP/1.1 and HTTP/2 streaming, `file:`, `blob:` and `data:` URLs, SRI `integrity` and in-memory `caches`. Browser-origin policies are limited ([notes](#fetch)) |
| FILEAPI | ✔︎ | — |
| HR-TIME | ✔︎ | — |
| HTML | ✔︎ | — |
| STREAMS | ✔︎ | — |
| URL | ✔︎ | — |
| URLPATTERN | ✔︎ | — |
| WASM-JS-API-2 | ✔︎⚠️ | `wasmz` engine (GC, exception handling, typed function references, shared memory, Memory64, multi-value, bulk memory, reference types, SIMD); supports `Tag` and `Exception` objects, lacks `WebAssembly.Function`, JSPI (`Suspending`/`promising`), and `v128` JS boundary; synchronously mirrored `Memory.buffer`; retained `externref`s ([details](#wasm-js-api-2)) |
| WASM-WEB-API-2 | ✔︎⚠️ | `compileStreaming`/`instantiateStreaming` buffer the full `Response` before compiling (no incremental streaming compilation) ([details](#wasm-web-api-2)) |
| WEBCRYPTO | ✔︎ | Supports standard & modern WebCrypto (`Ed448`, `X448`, `Argon2`, `ChaCha20-Poly1305`); omits `AES-OCB` and backend parity on `graviola` ([notes](#webcrypto)) |
| WEBIDL | ✔︎ | Provides `DOMException` and core coercions; skips full WebIDL `idlharness` prototype/branding/overload conformance ([notes](#webidl)) |
| XHR | ✔︎ | Implements `FormData` and `ProgressEvent`; omits `XMLHttpRequest` matching Node.js ([notes](#xhr)) |

| Other features | lexe | Key differences from standard / Node.js |
| --- | --- | --- |
| async/await | ✔︎ | — |
| esm | ✔︎ | — |
| cjs | ✔︎ | — |
| Intl | ✔︎⚠️ | Implements `DateTimeFormat`, `Collator`, `NumberFormat`, `ListFormat`, `Segmenter`, `Locale`, `PluralRules`, `RelativeTimeFormat`, `DisplayNames`, `DurationFormat`, and `supportedValuesOf`; compact built-in CLDR subset without full ICU tables ([details](#intl)) |
| Temporal | ✔︎⚠️ | All 9,149 pinned Test262 invocations pass, including non-ISO calendars and Intl integration. Locale and historical calendar data have [documented limits](#temporal). |

### Database driver compatibility

| Package | Tested versions | Local acceptance | CI policy |
| --- | --- | --- | --- |
| `mysql2` | mysql2 3.23.2 / MySQL 8.4 | Node and Lexe pass the Promise, callback, transaction, error, and pool fixture | Blocking |
| `pg` (node-postgres) | pg 8.22.0 / PostgreSQL 16.14 | Node and Lexe pass all 25 SCRAM, query, pool, transaction, TLS, cancellation, recovery, notification, shutdown, and `.pgpass` cases | Node baseline and infrastructure are blocking; Lexe failures currently emit warnings |

See [`compat/README.md`](../compat/README.md) for exact fixture scope, commands, exclusions, and diagnostics.

**Legend**

- ⚠️ = partially supported in Lexe (internal-only exports, accepted engine/security constraints, or targeted feature subsets; see details/notes below)
- ⏱ = planned partial support
- \* = implemented in JavaScript. This marker is independent of partial support.

## Runtime and diagnostic differences

The [selected IDs](../compat/audit/regressions/runtime-details.tsv) come from the 2,768 non-Temporal review entries at `af7c975a`. Each line gives the observation, audit lane and original ID. The scope counts execution modes and WPT registrations separately. Several IDs can share a fix. The rerun checked the original difference in each ID without changing the historical audit counts.

| Pinned source | Runtime | Detail | Linux arm64 release result |
| --- | ---: | ---: | --- |
| Test262 `ce7e72d2` | 28 | 14 | All 42 invocations passed their own Test262 assertions, including cross-realm cases. |
| WPT `078ddfbd` | 18 | 1 | All 19 registrations completed. The number of named assertions passing only on Node fell from 84 to 0. |
| Node v24.3.0 `74197504` | 6 | 14 | All 20 original observations matched on focused checks. The original file-level outcomes are detailed below. |
| **Total** | **52** | **29** | **81 distinct IDs** |

The WPT comparison used matched fixtures and a loopback WPT server. Both runtimes reported 445 assertions. Lexe passed 427, including all 387 that passed on Node. Both interrupted-response subtests completed. The 18 shared failures cover decoder cases (8), referrer expectations (4), empty multipart serialization (2), URL construction (2), a string iterable (1) and an opaque response (1). The [Fetch](../tests/unit/fetch.test.ts), [stream](../tests/unit/stream-web-parity.test.ts) and [digest](../tests/unit/crypto.subtle.test.ts) tests cover the public behaviors separately.

Of the 20 Node files, 15 passed end to end, including seven [inspector](../tests/unit/inspector.test.ts) files run with the parent harness's inspector gate enabled. The other five had these outcomes.

- Three files reached the same skip on both runtimes after the relevant assertions. The checkout lacks `config.gypi`, the passive-listener test has an upstream skip, and `util.styleText` needs a terminal. The complete style test passed separately on a pseudo-terminal.
- The console file ran five snapshots on Lexe and six on Node. Its color case requires a Node-specific ICU build path. Running `force_colors.js` directly with `FORCE_COLOR=1` matched the original snapshot byte for byte. Across console, errors, source maps and VM output, all 58 snapshots matched including this separate run.
- In `test-crypto-sign-verify.js`, the original PEM error and setter assertions passed. The file later stops at line 751 because the provider rejects 512-bit RSA generation before Node's expected digest-size error. The [signature tests](../tests/unit/crypto-classic.test.ts) and separate checks of the subsequent assertions passed. Node and Lexe also verified each other's 2,048-bit RSA-PSS signatures using different message and MGF1 digests.

An adjacent sample passed 2,301/2,301 Test262 invocations and 188/189 Node files. The remaining `test-vm-global-property-enumerator.js` result also occurs on `af7c975a`. Its Node global list omits `Temporal`, which Lexe exposes in new VM contexts.

## Partial support details

### Node.js APIs

#### `node:crypto`

- `Sign` and `Verify` accept writable stream input. The one-shot and streaming APIs validate padding, salt length, signature encoding and key type. Malformed PEM diagnostics expose the decoder error fields and propagate exceptions from inherited setters. RSA-PSS keys can specify a separate MGF1 digest. Signing and verification enforce the key’s digest and minimum salt length.
- `timingSafeEqual` accepts an `ArrayBuffer` or a view and compares only the supplied byte ranges. It rejects non-buffer arguments and unequal lengths.
- WebCrypto `deriveKey` uses the hash block size for an HMAC key when no length is given. The derived key reports its actual length. HKDF and PBKDF2 base keys must remain non-extractable. Parameters such as salt and iteration count belong to the derivation operation.
- `randomFill` and `randomFillSync` interpret offsets relative to the supplied view. Typed arrays use element counts. Buffer, DataView and ArrayBuffer use bytes. An invalid range throws before the callback is scheduled.
- WebCrypto accepts the `RSA-OAEP` JWK label for SHA-1 and the matching suffixed labels for SHA-2. A mismatched label rejects the import with `DataError`. The default backend also round-trips RSA private keys through PKCS#8.

- Supports WebCrypto and classic Node crypto APIs: streaming `Hash`/`Hmac`, one-shot `crypto.hash()`, `createSign`/`createVerify`, `Sign`/`Verify`, `pbkdf2`/`pbkdf2Sync`, `scrypt`/`scryptSync`, `generateKey`/`generateKeySync`, `generateKeyPair`/`generateKeyPairSync`, `DiffieHellman`/`DiffieHellmanGroup`/`createDiffieHellman*`/`getDiffieHellman`, `checkPrime*`/`generatePrime*`, `privateEncrypt`/`publicDecrypt`/`publicEncrypt`/`privateDecrypt`, `chacha20-poly1305`, `getCipherInfo`, `Ed448`/`X448`, encrypted PKCS#8 PEM import/export, and `prng`/`pseudoRandomBytes`/`rng`/`fips`/`getFips`/`DH_*`/`OPENSSL_VERSION_NUMBER`.
- Classic keys support structured cloning and conversions between `KeyObject` and `CryptoKey`. Non-extractable private or secret WebCrypto keys cannot be exported through this bridge. The default build supports encrypted PKCS#8 output. Importing certain traditional encrypted PEMs does not imply support for creating them.
- `Certificate` handles SPKAC input. `secureHeapUsed()` reports the absence of an OpenSSL secure heap on the default backend. `getFips()` returns zero in this build and attempts to enable FIPS fail. `setEngine()` validates its arguments and rejects custom engines with `ERR_CRYPTO_CUSTOM_ENGINE_NOT_SUPPORTED`.
- The default implementation supports authenticated AES-OCB with 8, 12 or 16 byte tags. ChaCha20-Poly1305 requires a full 16 byte tag. Software that requests shorter tags can fail at cipher initialization.
- The default provider rejects RSA generation below 1,024 bits, `RSA_PKCS1_PADDING` for `privateDecrypt` and MD5 in RSA-OAEP. Algorithm availability depends on the compiled provider. The [P1 results](../compat/audit/p1/RESULTS.md) identify the outstanding key and cipher cases.

#### `node:inspector`

- In-process `Session` supports selected Runtime, Network, Debugger and HeapProfiler commands. `Runtime.enable` reports the main or worker context and named VM contexts, including their creation and destruction. When the Debugger domain is enabled, a `debugger` statement reports its location synchronously and execution resumes after notification. Cross-thread routing remains limited. `process.features.inspector` stays false.
- Invalid ports and legacy `--debug` flags report Node-compatible diagnostics. `--debug-brk` exits with status 9 and `DEP0062`. Opening the inspector inside a domain reports `DEP0097`.
- `--inspect` and `open()` start a loopback-only endpoint. `url()` returns the active WebSocket URL or `undefined`. `close()` releases the listener. `waitForDebugger()` waits for `Runtime.runIfWaitingForDebugger`.
- The WebSocket endpoint provides discovery, context metadata, heap statistics, garbage collection and selected notifications. Remote evaluation, object inspection, breakpoints and stepping are unavailable.

#### `node:trace_events`

- `createTracing()` and `getEnabledCategories()` share category state. A category stays enabled until the last owner releases it. The CLI accepts `--trace-event-categories` and `--trace-event-file-pattern`.
- Trace files include Lexe events such as console timers and module loads. Applications that depend on V8 internals or the complete set of Node trace points may see fewer events. The background writer has a bounded queue.

#### `node:v8`

- `getHeapSnapshot()` streams a file-backed QuickJS snapshot. `GCProfiler` samples the QuickJS heap while active. See [memory diagnostics](memory-diagnostics.md) for the counters, collection flags and engine-specific limits.
- `getHeapSpaceStatistics()` estimates new, retained and code space sizes from one QuickJS heap. Spaces specific to V8 report zero. An unlimited heap reports `Number.MAX_SAFE_INTEGER` for `heap_size_limit`. `GCProfiler` and `queryObjects` use QuickJS. For heap graphs and sampling limits, see [memory diagnostics](memory-diagnostics.md).
- `setFlagsFromString()` handles the `--allow-natives-syntax` compatibility switch and its negative forms. Other V8 tuning flags have no effect. The serializer uses Lexe's structured clone codec with V8-compatible framing for selected values.
- Set `NODE_V8_COVERAGE` to an output directory before startup to record script and function counts. `takeCoverage()` writes the current counts and `stopCoverage()` ends collection. Branch-level coverage is unavailable.
- `startupSnapshot`, `--build-snapshot` and `--snapshot-blob` support trusted builders and a restricted object graph. Loading restores captured state and runs deserialization callbacks without replaying builder side effects. Use only trusted blobs. They contain executable code, use Lexe's own format and cannot capture arbitrary native resources such as listening sockets.

#### `node:wasi`

- Implements WASI Preview 1 (`version: "preview1"`) backed by `wasmz`: `new WASI({ version, args, env, preopens, returnOnExit, stdin, stdout, stderr })`, `wasi.wasiImport` (46 Preview 1 functions, overridable with custom JS functions), `wasi.getImportObject()`, `wasi.start(instance)` (returns exit code when `returnOnExit: true`), and `wasi.initialize(instance)`.
- WASI Preview 2 (`preview2` / Component Model) is not supported.

### Web Platform APIs

#### `WASM-JS-API-2`

- Backed by `wasmz` (`wasmz` bytecode VM) rather than V8.
- Supports GC types (`struct`/`array`/`i31`), exception handling, typed function references, shared memory (`new WebAssembly.Memory({ initial, maximum, shared: true })`), threads/atomics, `Memory64`, multi-value, bulk memory, reference types (`externref`/`funcref`), and internal `v128` SIMD.
- `WebAssembly.Tag`, `JSTag` and `Exception` support signature checks, payload conversion and identity-preserving tag re-exports. A native exception crossing from Wasm into JS still becomes a runtime error. The backend does not expose its exception payload to the host.
- Missing JS-level constructors/helpers (`WebAssembly.Function`, JSPI `Suspending`/`promising`) and crossing `v128` SIMD values at the JS/Wasm boundary (`TypeError`).
- `Memory.buffer` uses a synchronously copied mirror `ArrayBuffer` instead of zero-copy shared memory, and `externref` entries are retained until realm teardown.

#### `WASM-WEB-API-2`

- `compileStreaming()` and `instantiateStreaming()` validate `Response.ok` and `Content-Type: application/wasm`, then buffer the entire response via `response.arrayBuffer()` before compiling (no incremental streaming compilation).

### Other features

#### Text encoding and inspection

- `TextDecoder` and `TextDecoderStream` use web encoding labels. Buffer aliases such as `ucs2` and `utf16le` remain available to `Buffer`. Text encoding methods and getters reject incompatible receivers with `ERR_INVALID_THIS`.
- A final UTF-16 lead surrogate followed by one byte yields one replacement character in either byte order. The decoder retains the incomplete sequence between chunks.
- `util.styleText` checks the format, string and stream before applying the shared `util.inspect.colors` palette. `FORCE_COLOR` also applies when output goes to a pipe.
- `util.inspect` displays decoder flags with `showHidden`. The handle field gives the active native converter's encoding, when available. Lexe uses `encoding_rs` and its own incremental Unicode decoder.
- `util.format("%s", proxy)` checks the target for custom string conversion without probing the proxy's `get` trap. A custom inspector receives the proxy as its receiver. A revoked proxy displays as `<Revoked Proxy>`.

#### `Intl`

- Implements `Intl.DateTimeFormat`, `Intl.Collator`, `Intl.NumberFormat`, `Intl.ListFormat`, `Intl.Segmenter`, `Intl.Locale`, `Intl.PluralRules`, `Intl.RelativeTimeFormat`, `Intl.DisplayNames`, `Intl.DurationFormat`, and `Intl.supportedValuesOf()` (`timeZone`, `calendar`, `collation`, `currency`, `numberingSystem`, `unit`), plus `Date.prototype.toLocaleString` with `timeZone`.
- `Intl.getCanonicalLocales` normalizes and deduplicates language tags. The nine formatter constructors expose `supportedLocalesOf` using a compact locale inventory. Coverage is smaller than full ICU. Unsupported labels may fall back to English or to the supplied code.
- When `newTarget.prototype` is a primitive, Intl constructors use the matching intrinsic in the target realm. Currency names are loaded per locale from [35 generated tables](../modules/lexe_intl/src/ecma402/data/currencyNames.json). English has a name for each of the 162 codes returned by `supportedValuesOf("currency")`. English flexible day periods use “at night” from 21:00 and narrow “n” for noon.
- Calendar conversion uses ICU4X and time zone rules use Jiff. `toLocaleString`, `toLocaleDateString` and `toLocaleTimeString` apply the selected date or time options. Date range formatting and parts preserve the source of each field.
- `NumberFormat` accepts 45 sanctioned simple units and their `-per-` combinations. Number, duration, plural and unit patterns use bundled CLDR data. For example, long liter units in `de-DE` produce `7 Liter`. Locale and style coverage still varies by service.

#### `Temporal`

Lexe implements `Duration`, `Instant`, `PlainDate`, `PlainDateTime`, `PlainMonthDay`, `PlainTime`, `PlainYearMonth`, `ZonedDateTime`, `Now` and `Date.prototype.toTemporalInstant()`. JavaScript performs the observable property reads and coercions. Rust holds the internal slots and uses [temporal_rs and ICU4X](../vendor/temporal_rs/README.md#lexe-calendar-integration) for arithmetic, calendar conversion and time zones. The Date, Intl and Temporal APIs share the runtime's default time zone. An instant preserves nanoseconds across the entire ±100,000,000-day range.

The [Temporal audit](../compat/audit/README.md#temporal-assertions) uses the assertions in Test262 revision `ce7e72d2107f99d165f4259571f10aa75753d997`. Node schedules tests without supplying expected results. Each execution mode counts once. The original 9,087 previously blocked IDs cover 4,551 files in sloppy mode and 4,536 strict-mode invocations. The pre-fix build from `2c1be685` and the updated Linux arm64 release build ran in isolation with the same seed, timeout and pinned test tree.

| Original cohort | Invocations | Passed before | Passed after |
| --- | ---: | ---: | ---: |
| Built-ins | 8,338 | 3,240 | 8,338 |
| Intl402 | 620 | 86 | 620 |
| Staging | 129 | 20 | 129 |
| **Total** | **9,087** | **3,346** | **9,087** |

The [classifier](../compat/audit/classify.mjs) assigns one primary cause per failed invocation according to the contract exercised. Multiple tests and modes can exercise the same defect. All 5,741 previously failing invocations passed after the changes.

| Primary cause | Failures before | Implementation change |
| --- | ---: | --- |
| Arithmetic and rounding | 1,340 | Balance differences and durations using the requested units, increments and relative date. Account for days with 23 or 25 hours. |
| Calendar fields | 935 | Resolve eras, leap months, partial reference dates, ISO and Gregorian week years. |
| Construction and conversion | 713 | Convert property bags and internal slots separately. Apply overflow rules before narrowing numeric fields. |
| Time zones | 618 | Resolve named zones, numeric offsets, gaps, overlaps and transitions. |
| Precision and serialization | 602 | Preserve integer nanoseconds and handle negative epochs, fractional digits and range limits. |
| Intrinsics and receivers | 574 | Check native slots across realms and supply the required descriptors, prototypes and method arities. |
| String parsing | 534 | Parse ISO strings, durations and IXDTF annotations and reject invalid combinations. |
| Observable conversions | 296 | Read fields and validate options in specification order, preserving exceptions from user code. |
| Intl integration | 129 | Choose fields by Temporal type, enforce calendar matching, and format single values, ranges, parts and durations. |

A further 62 invocations cover one previously passing Temporal script and 61 cases tagged `Temporal` outside its directories. These include Date conversion and Intl integration. The combined **9,149/9,149** result includes all 62 with no skips, timeouts or host blocks. These IDs are a subset of the frozen 95,448 Test262 invocations.

The result applies to this Test262 revision. Staging expectations can change. Locale data remains limited to the bundled CLDR tables, and historical calendars use the [documented arithmetic and astronomical rules](../vendor/temporal_rs/src/calendar_rules.rs). See the [focused regressions](../tests/unit/temporal.compat.test.ts) for observable edge cases.

## Pending Decisions

The runtime uses QuickJS, a native SEA container, a restricted inspector and compact WebIDL bindings. `XMLHttpRequest` and V8 engine integration remain outside this scope. The [API allowlist](../compat/api-surface/allowlist.json) records the checked surface differences.

## Other notes

### `node:buffer`

- `constants.MAX_LENGTH` and `kMaxLength` are capped at `2147483647` by QuickJS.
- `Buffer.from(arrayBuffer, offset)` tracks the remaining bytes when a resizable ArrayBuffer grows or shrinks. An explicit numeric length creates a fixed view.
- `Buffer.from({ buffer })` produces an empty Buffer when the object wraps an ArrayBuffer or SharedArrayBuffer without an array-like length. `Buffer.from(buffer)` uses the backing store directly.
- `Buffer.from()` accepts serialized `{ type: "Buffer", data: [...] }` objects and array-like values. Passing a typed array copies its elements. Passing its `ArrayBuffer` shares the specified byte range and checks the offset and length.

### `node:child_process`

- `spawn`, `spawnSync` and `fork` take the current JavaScript environment when called. Updating or deleting a `process.env` key changes the next child's default environment. Explicit environments omit undefined entries.
- A synchronous shell command can still wait for inherited output pipes after the shell receives its timeout signal. A direct executable with the same timeout returned promptly in the Linux comparison.
- `spawnSync`, `execSync` and `execFileSync` apply the requested encoding to string input. A typed array or DataView contributes only the bytes in the view. `exec` and `execFile` default to UTF-8 when the encoding option is omitted. An explicit `undefined`, `null`, `"buffer"` or unknown encoding requests binary output. A `maxBuffer` error preserves the prefix returned by Node's per-stream limit.
- The child can exit before its pipes finish. `close` waits for pending stdout and stderr reads. Piping several streams to `process.stdout` or `process.stderr` keeps the shared destination open when one source ends. Large `read(n)` requests increase the buffering limit without reserving all the requested memory up front. The [lifecycle tests](../compat/process-lifecycle/check.mjs) verify the actual bytes at both `end` and `close` with a slow reader and a 128 KiB read.
- `child.stdin.write()` counts queued and in-flight bytes. After it returns `false`, wait for `drain` before resuming. The exact threshold depends on the platform and how quickly the child reads. Calling `end()` with pending data flushes those writes before `finish`.
- An exception thrown by an `exec` or `execFile` callback reaches the parent process. Handling it through `uncaughtException` permits normal exit. Without a handler the process exits with code 1.
- A successful `spawn` event precedes pipe data and exit events, even for short-lived commands. A failed spawn emits `error` followed by `close` without an `exit` event. `spawnSync` preserves the chunk that triggers `ENOBUFS`.
- `util.promisify(execFile)` and `util.promisify(exec)` expose `.child` on the promise. Both output streams are available on the result or the rejection error.

### `node:cluster`

- On Unix, the primary can accept TCP connections and transfer handles to workers in round-robin order. Workers acknowledge receipt before the primary releases the handle. Shared listeners and UDP sockets use descriptor passing. The primary does not consume worker datagrams.
- `child_process.fork()` supports JSON and advanced serialization. IPC handles and serialization have to be supported on both ends. This is a Lexe-to-Lexe protocol.

### `node:dns`

- Both Resolver constructors check `timeout` and `tries` as signed 32-bit integers. The minimum timeout is `-1` and the minimum number of tries is `1`.
- `Resolver.cancel()` includes requests made in the same turn. Outstanding lookups and reverse lookups reject with `ECANCELLED` in submission order. New queries can use the resolver immediately. Normal replies are delivered as they arrive.
- `Resolver.setLocalAddress` accepts IPv4 and IPv6 in either order and rejects two addresses of the same family.

### `node:sqlite`

- Row iterators retain their prepared statement through cache eviction. Exhaustion and early return release the busy statement. `run()` consumes `RETURNING` rows before it reads the number of changes and the last insert ID.
- Enable `statement.setReadBigInts(true)` to keep signed 64-bit integers exact in rows, iterators and `run()` metadata (`changes` and `lastInsertRowid`). Bind a BigInt to look up a key above `Number.MAX_SAFE_INTEGER`. Values outside the signed 64-bit range fail with `ERR_INVALID_ARG_VALUE`.
- With the default numeric reader, Node 24.3.0 returns the exact number for `-2^63` on Linux GNU (arm64 and x64). On macOS arm64 it throws `ERR_OUT_OF_RANGE`. Lexe follows the host-specific result on those targets. Prefer BigInt for portable signed 64-bit reads.
- Register a SQL function with `{ useBigIntArguments: true }` to receive integer arguments as BigInts. Worker isolates inherit the CLI's SQLite availability. Some constructor and function argument errors still differ from Node.

### `node:zlib`

- `flush()` runs in the writable queue, including while corked. After a write returns `false`, the `drain` event precedes the flush callback and `writableNeedDrain` is clear.
- `createBrotliDecompress()` decodes in 16 KiB steps. When the readable queue fills, both the C and Rust decoders retain their state and wait for demand. Destroying a paused decoder releases its pending input.
- The buffer helpers enforce `maxOutputLength` during decompression, including Brotli and Zstandard. The exact limit is allowed. Excess output fails with `ERR_BUFFER_TOO_LARGE`. The limit applies across concatenated gzip members. Trailing zero padding is accepted.
- With `info: true` the result contains `buffer` and `engine`. The engine exposes `bytesWritten`.

### `node:sea`

- Asset APIs (`isSea`, `getAsset`, `getAssetAsBlob`, `getRawAsset`) are supported; Lexe compiles into its own self-contained SEA executable container format rather than Node's postject ELF/Mach-O/PE resource layout.

### `node:fs/promises`

- On Unix, `rs`, `rs+`, `as`, `as+` and their reversed aliases request synchronous I/O from the kernel. Setting `O_APPEND` on a read-only descriptor preserves its read-only access.
- Errors from `copyFile`, `rename`, `link` and `symlink` identify the source and destination. `realpath.native` reports native resolution failures. `realpath` can instead report the component where `lstat` or `stat` failed.
- Close each `FileHandle` explicitly. If garbage collection closes a forgotten handle, Lexe issues a warning and reports `DEP0137`.
- `stat`, `lstat` and `fstat` expose writable numeric fields on each result. A first read caches each `Date` using the rounded millisecond value. Assigning a date field before or after that read changes only that instance. The number and BigInt forms have separate prototypes. Explicitly calling the deprecated `fs.Stats` constructor emits `DEP0180`.
- Promise-based `readFile`, `writeFile` and `appendFile` accept a path or a `FileHandle`. Numeric descriptors work in the sync and callback variants. `fs.read`, `fs.readSync`, `rm` and `rmdir` reject array options, including nested proxies. `FileHandle.read(buffer, options)` follows Node's separate destructuring rules.
- `WriteStream` retries short writes from the first unacknowledged byte. Six consecutive zero-byte or `EAGAIN` attempts fail the stream. With `start` and a partial `writev`, Lexe advances by the acknowledged bytes. Node 24.3.0 can leave a gap on that retry. The [regression](../tests/unit/fs-streams.test.ts) checks contiguous output.
- On Unix, a process file size limit can cause a short write followed by `EFBIG`. The CLI catches `SIGXFSZ` so the caller can handle the error. The written prefix remains on disk. File streams report the accepted byte count and emit an error without a successful `finish`.
- An invalid stream encoding fails before the file is opened. In particular, `createWriteStream(path, { encoding: "buffer" })` preserves the existing file on `ERR_UNKNOWN_ENCODING`. Node 24.3.0 can truncate it before returning that error.
- `createReadStream` and `createWriteStream` read enumerable options once. A descriptor takes precedence over the path. Supplying both a `FileHandle` and a custom `fs` provider throws `ERR_METHOD_NOT_IMPLEMENTED`. `WriteStream.close()` drains queued writes. Closing a shared handle waits for its streams to release it.
- Callback reads and writes on file descriptors run off the JS thread. The operation retains the file it was given even if the caller closes that descriptor. After a short read, a stream copies the returned bytes into a smaller buffer and advances the file position by the actual byte count.
- Recursive `mkdir` applies the requested mode and umask when creating a directory, preserves existing modes and respects symlinks before `..`. `mkdtemp` requires an existing parent. Recursive `opendir` traverses descendants and iteration closes the directory on early return.
- `rename` decodes file URLs once and accepts raw Buffer paths on Unix. On platforms without `O_SYMLINK`, `fs.promises.lchmod()` rejects with `ERR_METHOD_NOT_IMPLEMENTED`.
- `utimes`, `lutimes`, `futimes` and `FileHandle.utimes` accept numeric timestamps, numeric strings and dates. Invalid timestamp arguments leave both times unchanged.
- `fs.writeSync`, `fs.write` and `FileHandle.write` validate byte offsets and lengths against the supplied view before writing. An invalid range leaves file contents and the shared cursor unchanged. The sync and callback APIs throw at the call site without invoking the callback. `FileHandle.write` rejects its promise. An empty view passed to `FileHandle.write` returns zero before reading options.
- Truncation lengths, open modes, copy and removal options, write encodings and abort signals are checked before filesystem mutations. Vector I/O validates all views before transferring data. A failed validation leaves the destination and cursor unchanged.
- Single-buffer reads accept BigInt file positions, including `-1n` for the current cursor. Positions outside the supported signed 64-bit range fail without wrapping.
- `readdir` and `readdirSync` return names relative to the requested directory for both `.` and `./`. For direct entries, `Dirent.parentPath` and `Dir.path` preserve the original Buffer or Uint8Array object. File URLs become paths. The native read takes a copy of the path bytes, including non-UTF-8 names on Unix. Dirents use the type from the directory record when available, so a concurrent rename does not require reopening the old path.
- `fs.promises.readdir()` reads the listing options before returning. Later changes to `encoding`, `recursive` and `withFileTypes` do not change the pending result. A throwing getter rejects the promise. Sync and callback forms require a boolean for a non-null `recursive` option. The promise form uses its truth value.
- Recursive listings emit siblings together. Sync and callback reads visit pending directories in discovery order. Promise reads visit the most recently queued directory first. Joining a byte path or Buffer name raises `ERR_INVALID_ARG_TYPE`. An empty directory needs no join. With `withFileTypes: true` the promise API only joins directories, and a `Dir` reports the error when a read reaches the directory. Lexe delivers the error to the callback for `fs.readdir`. Node v24.3.0 can throw outside that callback, which blocks eight reference probes.
- Positional writes preserve the shared cursor on Unix, including vector writes and FileHandle calls. On append descriptors, macOS honors the explicit offset and Linux appends. Both behaviors follow the host Node runtime.

- `copyFile` preserves the source when both paths identify the same file, including hard links. On macOS, if `COPYFILE_FICLONE_FORCE` fails on an existing target, Lexe preserves that entry. Node 24.3 can remove it on failure.
- `cp` rejects self-copies and file/directory conflicts before replacing a destination. With `dereference: true`, the checks follow symbolic links. When replacing an existing regular file, `cp` writes the new contents separately so other hard links keep their original bytes. These checks also apply to the synchronous APIs.
- Invalid `flush` options fail before the file is opened. Writes with `flush: true` synchronize the descriptor before closing. Write streams report synchronization errors and still close owned descriptors. ASCII and Latin-1 writes use the same byte conversion as `Buffer.from`.
- `FileHandle.writeFile` and `appendFile` respect the open descriptor's position and flags. Open with `"a"` for append-only writes. Opening a path with `"w"` truncates it.
- File option validation checks for the presence of `signal.aborted` without calling its getter. Reads and writes check `AbortSignal` before starting and between chunks. Cancellation can leave bytes that have already been written in the file.
- A transferred file handle keeps its open descriptor and position. The sender loses access once the transfer succeeds.
- `FileHandle.readLines()` returns a readline interface. `readableWebStream()` returns a byte stream and can be called once per handle. Pass `{ autoClose: true }` to close the handle at the end of the stream or on cancellation.
- `fs.watch` reports the caller's path on registration failure. Aborting the signal closes the watcher once. `fs.promises.watch` rejects one read with `AbortError` and the signal reason as its cause, then finishes. A failed registration also finishes the iterator after the first rejection.
- When `fs.watchFile()` starts on a missing file, it reports two separate zeroed stat objects. If a file disappears and returns, both events carry the last known file metadata as the previous state. Listener changes to a stat object do not affect later notifications.
- Recursive watch events can differ across platforms. A file update on macOS produced `rename` where Node reported `change`. A watched symlink on Linux produced the opposite difference.

### `node:worker_threads`

- The structured clone and worker message paths preserve sparse array holes, named properties, boxed primitives and repeated references. Iterative traversal handles deep graphs. An unsupported value such as a weak reference or a generator rejects the clone before buffer detachment.
- `trackUnmanagedFds` defaults to true. A worker releases raw descriptors from sync and callback opens before emitting `exit`. With `false`, the caller retains responsibility for closing them. Retaining a finished `Worker` object does not keep its I/O driver open. A failure during VM or I/O driver initialization reports `ERR_WORKER_INIT_FAILED` to the parent.
- Worker entries accept absolute paths, paths starting with `./` or `../`, and `file:` or `data:` URL objects. With `eval: true` the source must be a string. Entry, environment and name validation runs before detaching the caller's buffers. The Worker constructor reads indexed entries of `transferList`.
- An explicit worker `env` object replaces the inherited environment. Use `SHARE_ENV` to share updates. A first `require()` of a built-in module still works if the current directory becomes unavailable.
- Transfer validation checks `markAsUntransferable`, `markAsUncloneable`, port identity and file-handle state before detaching the sender. A failed clone leaves unrelated transferable buffers usable. Port delivery yields between batches so a self-posting channel can coexist with timers.
- A worker receives its own `argv` and `execArgv`. Worker options include `--import`, `--no-warnings`, `--trace-warnings`, `--enable-source-maps`, `--no-addons`, `--no-experimental-sqlite`, `--experimental-vm-modules`, `--expose-internals` and `--no-experimental-detect-module`. The worker resolves opt-in internal modules according to its own flags. An explicit `--expose-gc` in worker arguments raises `ERR_WORKER_INVALID_EXEC_ARGV`. File and data URL workers await imports before the entry point. CommonJS eval workers expose the flags without running those imports. Worker code cannot replace the process with `process.execve`.
- `await worker.terminate()` waits for the worker runtime and its listeners to shut down. The parent receives one `exit` event and sees `threadId === -1`. Nested workers release their own message handlers. A transferred port retains pending messages and stops keeping the sender alive.
- `postMessageToThread()` waits for the destination to dispatch the message and reports a missing listener, a handler error or a timeout.
- Worker threads reserve space for native calls in addition to the QuickJS stack budget. Exceeding `stackSizeMb` raises a `RangeError` on the worker and exits it with code 1. The parent can continue starting workers. Termination cancels outstanding jobs and releases timer callbacks before the isolate is freed.
- A worker's `process.exit()`, `process.exitCode` and uncaught failures affect that worker. The parent receives the worker's `exit` event. Workers cannot change the process working directory. Worker-owned listeners are released before the parent receives the exit code.
- An explicit worker `process.exit()` runs synchronous `exit` listeners once. Pending promise reactions, I/O callbacks, timers and queued port messages cannot run afterward. The worker stops its own children before reporting exit. This does not roll back work already issued to the operating system.
- A worker with an unsettled top-level `await` and no referenced work exits with code 13. An unreferenced worker can resume when the parent calls `ref()` during `beforeExit`.
- Uses **OS-thread worker isolates** (QuickJS per thread) with structured-clone `postMessage`, in-process `MessageChannel`, environment data sync, `SHARE_ENV`, `postMessageToThread()`, `moveMessagePortToContext()`, piped worker stdio (`stdin`, `stdout`, `stderr`), QuickJS-backed `resourceLimits` (`stackSizeMb` via QuickJS max stack size, `maxOldGenerationSizeMb` via `JS_SetMemoryLimit`), and **SharedArrayBuffer** hooks for shared memory within the process.
- With `--harmony-struct`, workers can share a fixed-length `SharedArray` by identity. Slots hold strings, numbers, booleans, `null`, `undefined` or other shared arrays. `Atomics.load`, `store`, `exchange` and `compareExchange` operate on individual slots. Without the flag the constructor is absent.
- `Worker.prototype.getHeapStatistics()` returns QuickJS heap counters. `getHeapSnapshot()` requests a QuickJS snapshot on the worker thread and returns a file-backed Readable; see [Memory diagnostics](memory-diagnostics.md).

### `node:vm`

- `Script` reports syntax errors with the filename, source and caret. Runtime diagnostics honor `displayErrors`, `lineOffset` and `columnOffset`. The VM tracks live contexts without retaining otherwise unreachable sandboxes for inspector notifications.
- `SourceTextModule` checks cached data against the source. Linked dependencies remain reachable through the importing module. Unreachable synthetic modules and their callbacks can be collected together.
- In an `afterEvaluate` context, a deadline interrupt discards that context's pending jobs before returning to the caller. Subsequent turns and context reuse cannot run the timed-out jobs. The caller's own queue remains intact.
- This also applies to `SourceTextModule.evaluate()`. In the Node 24.3.0 comparison, explicitly re-entering a context after a module timeout could run an earlier queued job. Lexe keeps only work submitted after the interruption.
- A conflicting global lexical declaration can produce a `SyntaxError` at `new vm.Script()` in Lexe. The Node 24.3.0 control reports it at evaluation.
- A later dynamic import can reuse a module that finished evaluating after a dependency used top-level `await`. The completed module keeps its original bindings.
- VM imports use the loader selected for that compilation. Scripts, linked modules, cached code and functions cannot inherit another script's loader by sharing its filename. Direct `eval` inherits the enclosing VM loader. In VM code, indirect `eval` and `Function` have no loader. Calling `import()` with no loader rejects with `ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING`.

### `ECMASCRIPT`

- `JSON.parse` associates a duplicate key with its last source token. `Reflect.set` handles an explicit nullish receiver and computed `super` keys run before looking up the base. Typed array construction, overlapping `slice` results and freezing detached views have [regression tests](../tests/unit/ecmascript-regressions.test.ts).
- QuickJS-ng limits `ArrayBuffer` lengths to `2147483647`. The [P1 comparison](../compat/audit/p1/RESULTS.md) includes `Atomics.waitAsync`, binding initialization, number conversion and JSON behavior.
- Full ES2024 RegExp `/v` (`unicodeSets`) is supported, including `--`/`&&`/nested character classes, `\q{...}`, and Unicode 17.0.0 emoji properties of strings (`Basic_Emoji`, `Emoji_Keycap_Sequence`, `RGI_Emoji_*`, `RGI_Emoji`).
- `--experimental-shadow-realm` enables `ShadowRealm`. Realms have separate globals, module state and loader hooks. The default build leaves the global undefined until the flag is present.
- `Error.captureStackTrace` and `Error.prepareStackTrace` report source coordinates, constructor calls, native and host frames, and unambiguous async parents including `Promise.all` indices. `getThis()`, `getMethodName()` and `isEval()` still return placeholders. The location of an uncaught throw is tracked separately from the creation stack, including when a source map changes the displayed file.
- Nested calls through Rust share the outer JavaScript stack limit. When indexed prototype properties force the recursive `JSON.stringify` path, it also limits nesting to 6,144 levels.

### `WEBIDL`

- `DOMException` instances expose their own stack. Lexe implements core JS/Rust conversions. Full WebIDL prototype, branding, dictionary and overload checks remain outside the supported subset (`idlharness`).

### `XHR`

- Implements `FormData` and `ProgressEvent`; omits `XMLHttpRequest` intentionally (matching Node.js; server/CLI runtimes use `fetch()` or `node:http`/`node:https`).

### `node:events`

- `EventTarget.addEventListener` reads the `passive` option even for a null listener. Removal only considers capture. Emitting an unhandled `error` retains the original exception, including frozen errors.
- `EventTarget` accepts objects with `handleEvent`. Capture mode participates in listener identity. Removing or aborting a registration during dispatch skips its callback. A stopped event retains its propagation state on redispatch. A listener exception is reported on a later tick and other listeners still run.
- `events.getEventListeners()` returns original callbacks, including those on `MessagePort`. `events.on()` works with both emitters and event targets. Queued events are delivered in order. One pending or subsequent `next()` receives the terminal error and the remaining requests finish.
- `AbortSignal.any()` follows the original sources even through nested combinations. Timeout and composite signals remain reachable while they have a strong abort listener. Internal cancellation handlers still run when another listener stops propagation.

### `node:async_hooks`

- Implements `AsyncLocalStorage`, `AsyncResource`, `createHook()`, `executionAsyncId()`, `executionAsyncResource()`, `triggerAsyncId()`, and `asyncWrapProviders`.
- Tracking starts on demand. By default, new resources share the current `AsyncLocalStorage` frame until a store changes. `--no-async-context-frame` selects hook-based propagation. Destroy hooks for completed resources run after pending ticks and microtasks.

### `node:http`

- `IncomingMessage.setEncoding()` uses a single decoder per request or response. Split characters and Base64 groups survive chunk boundaries. All data listeners see the same decoded strings. Sized reads count JavaScript string units, including the last partial group at EOF.
- A write to a destroyed HTTP/1 message returns `false` and reports `ERR_STREAM_DESTROYED` to its callback on the next tick. A write after `end()` reports `ERR_STREAM_WRITE_AFTER_END` to the callback before emitting `error` on a live message.
- Outgoing requests and responses expose `writable` for legacy pipe sources. A legacy `url.parse()` result preserves request options, including the method, headers and explicit authorization.
- Piping a response into an already disconnected client no longer waits indefinitely for `drain`. If a destination closes while the source is paused, any other blocked destinations must still drain before reading resumes.
- `Expect: 100-continue` sends the headers before the body and dispatches `continue` on the interim response. A successful `CONNECT` passes the socket and unread bytes to the application and removes the socket from the HTTP agent pool.
- A `101` upgrade preserves binary bytes following the headers. Client requests accept flat header arrays and arrays of name/value pairs.
- If a response and TCP FIN arrive together, the client delivers the complete response before the socket ends. A keep-alive agent removes the closed socket from its free list.
- An HTTP/1 client disconnect releases a pending request even if the handler never responds. If a streaming body is dropped before the transport accepts all its data, the response emits `close` without reporting a successful `finish`. A local `finish` does not establish peer receipt.
- TCP and HTTP/1 servers publish accepted addresses before invoking `connection` listeners. A reset during that callback reaches socket listeners as `read ECONNRESET` followed by `close(true)`. HTTP reports `clientError` even if the reset arrived before the first request header. Lexe retains the address returned by `accept` when a peer has already disconnected. Node can report an unset remote address in that case.
- `server.getConnections(callback)` returns the server and reports `(null, count)` on a later tick. The callback can close the server. HTTP/1.1 chunked responses support `addTrailers()` after data has been sent.

- `IncomingMessage.headersDistinct` and `trailersDistinct` expose arrays of values. An idle keep-alive connection returned to the pool can be unreferenced so the process can exit.
- `ClientRequest` and `ServerResponse` expose `writableLength`, `writableHighWaterMark` and `writableNeedDrain`. After `write()` returns `false`, wait for `drain` before writing more. A streaming response waits for the body queue and socket writer to drain. The byte count tracks body data and can differ from Node's count including HTTP framing.
- Calling `end()` under pressure runs queued write callbacks before `finish` and suppresses further `drain` events. With rejection capture enabled, a rejected listener destroys the outgoing message with the original error.
- HTTP/1 agents enforce per-origin and total socket limits. A keep-alive agent can reuse a socket after the response has been consumed. Request-specific TLS verification options prevent reuse. Custom connection factories can supply TCP, Unix domain or TLS sockets. Buffered bytes are passed to the HTTP parser before further reads. A peer that closes without a response causes a request error with `ECONNRESET`. Arbitrary JS transports and Node's private agent internals have limited support.
- Request callbacks preserve `AsyncLocalStorage` context, including when a request waits for an agent slot. The global `WebSocket` constructor loads on first access. It reports the negotiated subprotocol and buffered bytes, and waits for a closing handshake with a bounded timeout.

### `node:https`

- `https.Server` wraps `tls.Server` and delegates HTTP lifecycle handling to `node:http`, following the `node:tls` security policy.
- Requires building with a TLS feature (`tls-ring`, `tls-aws-lc`, `tls-graviola`, or `tls-openssl`); non-TLS builds stub out `createServer`/`get`/`request` and leave `Agent`/`Server`/`globalAgent` as `undefined`.

### `node:tty`

- Terminal `ReadStream` and `WriteStream` instances inherit from `net.Socket`. Reads support `setEncoding()` and flow control. Output supports corking, encoded strings and byte counters. Window size notifications use `SIGWINCH` on Unix.
- Accessing a named standard stream during module loading defers terminal setup until first use. Redirected input uses a separate `Readable` and redirected output keeps synchronous descriptor writes. Lexe also accepts non-terminal file descriptors in the TTY constructors and reports `isTTY` as `false`.

### `node:tls`

- Server `sessionTimeout` accepts a nonnegative signed 32-bit number of seconds. Zero or an omitted value selects 300 seconds. The Rustls backend checks age on resumption and caps ticket lifetime hints at the provider limit. A legacy ClientHello offering only protocol versions below TLS 1.2 receives a protocol-version alert.
- `SecureContext()` and `new SecureContext()` accept the protocol, options mask and TLS version bounds. `createSecureContext(options)` accepts certificate and key options. The wrapper owns a `context` handle with `setOptions()` and `addCACert()`. SNI callbacks, HTTP/2 and TLS connections use the same credential representation.

- `TLSSocket.setSession()` accepts session data before the handshake. `enableTrace()` and `--trace-tls` report record headers. They omit application payloads and OpenSSL's detailed handshake transcript. `getPeerX509Certificate()` and `getX509Certificate()` expose certificates when available.

- Server sockets report `authorized === false` if the server never requested a client certificate. With `requestCert: true`, a verified client reports `true`. With `rejectUnauthorized: false`, an absent or untrusted client certificate leaves the socket unauthorized and sets `authorizationError`. The OpenSSL backend includes the client leaf in `getPeerCertificate()`.
- With certificate verification enabled, a configured intermediate can complete a chain to a trusted root. Treating that intermediate as the trust anchor requires `allowPartialTrustChain: true`. An explicit empty CA list supplies no anchors. HTTPS and HTTP/2 clients check the peer identity after chain verification.
- An empty client `servername` disables the SNI extension. The HTTPS client still checks the certificate against the destination host when verification is enabled.
- The default Rustls build accepts X.509 v1 leaf certificates only under limited conditions. A legacy DNS common name must match exactly and the issuer must be explicitly trusted. Intermediates still require v3. A custom `checkServerIdentity` callback runs after chain verification. A rejected chain still fails the handshake.
- Closing a TLS connection over a Unix socket releases the underlying descriptor even when application code retains the socket object.
- A TLS socket flushes application data before sending `close_notify`. If the peer has already closed, a failed reciprocal shutdown after EOF can still complete cleanly. Application write and flush errors reach the caller.
- Supports `pfx`/passphrase, encrypted PKCS#8 PEMs, async `SNICallback`, `ALPNCallback`, soft mTLS (`requestCert: true, rejectUnauthorized: false`), TLS session resumption (`session` / `ticket` / `"session"` event / `isSessionReused()`), `tls.rootCertificates`, `tls.getCACertificates()`, and write backpressure / `"drain"` signaling.
- The default backend supports CRLs, OCSP stapling, signature scheme selection and a subset of OpenSSL cipher selectors. `newSession` and `resumeSession` use opaque session data. The supported options vary by TLS backend.
- The minimum protocol is TLS 1.2. Renegotiation, session key logging, anonymous and static RSA suites, external PSK callbacks and process-wide verification bypass through `NODE_TLS_REJECT_UNAUTHORIZED=0` are unavailable.

### `WEBCRYPTO`

- `subtle.digest` reads the algorithm name before copying the input view. A getter can change the bytes or detach the buffer. A detached input contributes zero bytes.
- WebCrypto copies the supplied input and signature ranges at invocation time. Reusing the backing buffer immediately after calling `digest`, `sign` or `verify` does not change the pending operation. Typed array offsets are honored.
- Classic `Hash.update`, `Hmac.update` and RSA operations decode encoded strings and preserve binary views. The default crypto backend reads legacy DSA keys and supports DER and IEEE P1363 signature formats for interoperability.
- Supports `AES-CBC`/`CTR`/`GCM`/`KW`, `HMAC`, `RSASSA-PKCS1-v1_5`, `RSA-PSS`, `RSA-OAEP`, `ECDSA`, `ECDH`, `Ed25519`, `Ed448`, `X25519`, `X448`, `HKDF`, `PBKDF2`, `Argon2d`/`Argon2i`/`Argon2id`, `ChaCha20-Poly1305`, and `SHA-*`.
- Omits `AES-OCB`, and availability varies on non-default crypto backends (e.g. `graviola`).

### `FETCH`

- `fetch` normalizes the URL before dispatch, preserves extension method spelling, accepts `OPTIONS` and rejects credential-bearing URLs. HTTP/1 keeps the first spelling when combining duplicate fields. Network response headers are immutable.
- A 421 response permits one retry on a fresh connection for replayable bodies. Streaming uploads are never retried. Buffered uploads snapshot the exact input view synchronously, so later mutation or transfer cannot change a retry.
- Request and response helpers lock a materialized body and update `bodyUsed` before returning the promise. Empty bodies follow their MIME type for `formData()`. Buffered byte streams support BYOB reads. A connection failure after headers rejects the reader with a `TypeError`, including `reader.closed`.
- `ReadableStream.from` rejects cancellation with a `TypeError` for a non-callable iterator `return` method.
- For HTTP/1.1 redirects with `Location` and no `Connection` header, `fetch` retires that connection before the next hop. This avoids reusing it while a peer close is in flight. Lexe does not automatically replay a failed POST.
- `--experimental-eventsource` enables `EventSource`. It decodes UTF-8 across input chunks, joins multiline data, and carries the event ID and retry delay across reconnections. A listener exception does not cause a network retry.
- Each redirect resolves `Location` against the current URL. A `Request` carries its `redirect` mode, including `manual` and `error`. A manual response retains the original response URL. Repeated header values are combined, while `getSetCookie()` preserves separate cookies.
- Aborting after headers arrive stops a pending reader or a body helper such as `text()`. Already delivered bytes are unaffected.
- Supports HTTP/1.1 & HTTP/2 (`h2` over TLS ALPN) streaming `Request`/`Response` bodies (`duplex: "half"`, abort & mid-stream error reset propagation), `Response.clone()`/`Request.clone()`, `data:`, `blob:`, and local `file:` URLs (`GET`/`HEAD` reading with HTTP `200`/`403`/`404`/`500` status mapping).
- Supports Subresource Integrity (`integrity` with `sha256`/`sha384`/`sha512` strongest-tier verification) and per-context in-memory `CacheStorage` (`caches`) / `Cache` (`open`, `has`, `keys`, `delete`, `match`, `matchAll`, `add`, `addAll`, `put`, `Vary` matching).
- `Request` validates and clones cache, credentials and referrer settings. The transport strips credentials and fragments from explicit HTTP referrers, applies the selected policy per hop and handles a redirect’s `Referrer-Policy`. Browser cookie policy, priority, CORS preflight and full forbidden-header enforcement remain outside this implementation.

### `node:http2`

- A server emits `session` before later `connection` or `secureConnection` listeners. The socket remains available to those listeners until the HTTP/2 transport takes over. Rejecting a session before the client preface sends SETTINGS followed by GOAWAY. A client can read both frames even when the peer immediately closes its write side.
- For a complete request followed by a TLS half-close, the server dispatches the stream before the socket's `end` event. The socket's `close` listeners run before the session's `close` listeners. Destroying an active session immediately detaches its streams.
- A peer half-close after request headers can still receive the pending response. Pushed streams respect the peer’s concurrent stream limit, including zero. Cancellation removes a waiting push without changing the order of the others.
- An in-memory `Duplex` transport drains pending JavaScript jobs and peer writes before treating the session as idle. This lets a producer resume after `drain` even when no OS handles keep the process alive.
- The first write is submitted immediately. Lexe can combine later writes from the same JS turn into larger DATA frames while preserving byte order, backpressure and write callbacks.
- Closing the listener drains active sessions before the server close callback. Promised streams stay active even before their response headers are submitted. Flow-controlled responses can span several windows even when `server.close()` or `session.close()` follows `stream.end(data)` immediately.
- When a server responds before finishing a POST, a paused reader or a slow file stream can still consume queued request data. On a normal shutdown the server emits request `end`, stream `close` and then session `close`. Explicit destruction still cancels a blocked reader.
- A reset during a blocked write preserves the peer's reset code. An interrupted upload or download does not report a successful `finish`. Pending write callbacks receive `ECANCELED`. A protocol error reaches the end callback as `ERR_HTTP2_STREAM_ERROR`.
- A secure HTTP/2 server enforces required client certificates at the handshake. Its native server session does not expose TLS peer details through `session.socket`. A connection lost without a reset can also produce a different stream error or close code from Node.
- An early response can end the readable side of a request while an upload continues. A graceful server-side `close(0)` after `end(data)` drains pending frames under flow control. Explicit stream errors still reset the stream.
- When a response ends before a POST upload, a graceful session close waits for the stream's pending writes. A reset decoded before a connection error retains its stream code. The client delivers that result before emitting session `close`. A nonzero peer GOAWAY reports `ERR_HTTP2_SESSION_ERROR`.
- A peer can send `RST_STREAM(NO_ERROR)` after its response to stop the upload. The client keeps buffered data available to a late reader and emits `end` before `close`. If a response that should carry a body is shorter than its declared length, the client reports `ERR_HTTP2_STREAM_ERROR`.
- For an open upload, a peer `CANCEL` after a complete response preserves the response's `end` and the reset code. Cancellation before the end of the response does not signal a successful read.
- If a server finishes its response without reading a request body, it releases the unread input so the client can stop uploading. Explicitly paused readers remain under application control.
- TCP and HTTP/2 writes honor the encoding for strings and preserve byte views. The safety probes check the receiver at 65,535, 65,536 and 65,537 bytes and across larger transfers.
- On normal completion the stream publishes its close diagnostic with `closed === true` and `destroyed === false`. Public `close` listeners see `destroyed === true`. An invalid connection preface reaches the server's `sessionError` listener without terminating the process.
- A clean transport shutdown lets active response readers deliver buffered bytes before the client session emits `close`. Explicit destruction still releases paused readers.
- A secure server can accept a forwarded socket. A client can use a CONNECT stream as the transport for another TLS connection. The [upstream inventory](../compat/audit/p1/baseline.tsv) includes the end-to-end tunnelling case.
- When both peers close at once, the client continues reading for a final `GOAWAY` after shutting down the write side. This final read stops on the frame, EOF, 64 KiB or 100 ms, whichever comes first. Closing an idle server sends a final `GOAWAY` without an extra application-visible `ping`. Active streams can finish their responses.
- Late readers, pushed responses, `pause()`/`resume()` and async iterators use the same per-stream readable queue. When the queue fills, Lexe withholds stream credit. A separate 1 MiB connection window lets other streams progress while one reader is paused. Destroying the session releases blocked readers.
- Closing a session before connection rejects queued requests with `ERR_HTTP2_GOAWAY_SESSION` before the server receives them. A compatibility response written immediately after `end()` returns `false` and calls back with `ERR_STREAM_WRITE_AFTER_END`. The peer receives `ERR_HTTP2_STREAM_ERROR`.
- Server streams support `respondWithFile`, `respondWithFD`, informational `additionalHeaders` and trailing headers. With `waitForTrailers` enabled, call `sendTrailers` from `wantTrailers` after the last DATA frame. Clients receive informational responses such as 103 via `headers`.
- Concurrent client streams preserve their own `AsyncLocalStorage` context for `response`, `data` and `end`. A thrown server handler reaches the process exception handler. If the application catches it, Lexe resets the affected stream.
- `session.request()` defaults to `GET /` using the connected authority. Stream and session timeouts measure inactivity. Setting the duration to zero disables the timer.
- Both session types support ping payloads, local and remote settings, custom settings, and peer acknowledgements. Multiple SETTINGS frames can be in flight at once. Each callback runs only after its own acknowledgement. Closing an idle client flushes queued settings without waiting for missing acknowledgements. Accessing a detached socket proxy throws `ERR_HTTP2_SOCKET_UNBOUND`. The client and server can use a JavaScript `Duplex` transport. HTTP/2 uses the [configured TLS backend](#nodetls).
- `session.state` reports stream IDs and connection windows. HPACK table sizes are unavailable and reported as zero. The queue count covers pending control frames. Configure frame and header limits at connection creation. Later updates are sent to the peer, but the underlying `h2` decoder keeps the initial local limits.
- The native module provides `createServer`, `createSecureServer`, `connect`, `performServerHandshake`, `Http2ServerRequest`, `Http2ServerResponse`, streaming full-duplex server request/response bodies & trailers, multiplexed concurrent streams, server push (`stream.pushStream`, `res.createPushResponse`, and client `"stream"` / `"push"` reception with `enablePush` setting), `getDefaultSettings`, 6-byte `getPackedSettings`/`getUnpackedSettings`, `sensitiveHeaders`, and full `constants` (253 entries).
- Browser builds may still use the embedded load-time stub when the native module is unavailable.

### `node:module`

- When an ES module exports a default value, `require()` can expose `__esModule` while preserving live bindings. An explicit `module.exports` export controls the CommonJS result. Dynamic import continues to return the ES namespace.
- Loader hooks can override conditions for one resolution without changing later requests. `--experimental-import-meta-resolve` enables the explicit parent URL argument.
- Synchronous hooks wrap resolution and loading. Registering a hook preserves the identity of built-ins already imported through `import`, `require` or `process.getBuiltinModule`. The latter accesses the built-in directly.
- `--experimental-wasm-modules` enables WebAssembly module imports. Lexe supports both instantiation and source-phase imports. QuickJS bytecode cache entries are specific to a compatible build.

- Synchronous `require()` rejects an ES module graph containing top-level `await` with `ERR_REQUIRE_ASYNC_MODULE` before evaluating the graph. Use `await import()` to load it, including when a dependency awaits filesystem I/O.
- File URL queries and fragments participate in ES module identity. The filesystem path is decoded separately. Repeated imports of the same URL reuse the module. JSON imports require `with { type: "json" }` and share the same object with `require` for an undecorated path.
- Package resolution follows the declaration order of matching `exports` and `imports` conditions. `--no-addons` disables the `node-addons` condition and native addon loading. Explicitly blocked and unexported subpaths stay inaccessible. `import.meta.resolve()` returns public URLs for CommonJS files.
- Provides CommonJS and ESM module loading (`Module`, `createRequire`, `require.resolve`, `require.cache`, `require.extensions`, writable `_resolveFilename`/`_nodeModulePaths`, `Module._load`, `Module._compile`, and internal compatibility helpers `_resolveLookupPaths`, `_findPath`, `_stat`, `_initPaths`, `_pathCache`, `_preloadModules`, `_readPackage`, `globalPaths`, `runMain`, `wrap`, `wrapper`).
- Supports `stripTypeScriptTypes(code[, options])` (`'strip'` and `'transform'` modes, inline/URL source maps, `ERR_UNSUPPORTED_TYPESCRIPT_SYNTAX` on non-erasable TypeScript syntax) and [direct TypeScript execution](typescript.md).
- Supports on-disk QuickJS bytecode compile cache (`enableCompileCache`, `flushCompileCache`, `getCompileCacheDir`, `NODE_COMPILE_CACHE`, `NODE_DISABLE_COMPILE_CACHE`) for both CommonJS and ESM modules.
- Supports synchronous `registerHooks()` and OS worker-thread `module.register(specifier[, parentURL][, options])` (`initialize`, `transferList` / `MessagePort`, async `resolve` and `load` hook chaining).
- With source maps enabled, Lexe caches maps from the source passed to the loader. `findSourceMap()` looks up those entries without reading an arbitrary script from disk. Collection of an old CommonJS module or load error leaves a newer map for the same URL intact. `require.extensions` hooks apply to CommonJS loads only.
- A failed package-private `#` import reports its own resolution error. It does not retry the package's `require` condition to construct a filename hint or emit a duplicate `DEP0166` warning.
- Native `.node` addon loading requires building with `--features napi` or `--features v8-compat` (see [Native addons](#native-addons)).

### `node:test`

- File workers set `NODE_TEST_CONTEXT`. A nested `run({ files })` warns and returns an empty plan to prevent recursive child creation. A skipped test takes precedence over `todo`.
- Use the `node:` prefix. `run({ files })` returns an object-mode readable. The API runs one file process at a time by default. `concurrency` controls the number of active files. `isolation: "none"` runs files in the current process. The API also supports discovery, shards, setup and teardown, watch events and cancellation. Consume the stream and check `test:fail` or `test:summary` for failures.
- The `lexe --test` CLI defaults to `max(1, os.availableParallelism() - 1)` file processes. `--test-concurrency` sets a limit and `--test-timeout` sets the timeout in milliseconds. `--test-isolation=none` runs files sequentially in one process. File results follow discovery order. Suites and nested tests accept their own `concurrency` option.
- Test contexts include hooks, nested tests, `assert`, `plan`, `waitFor`, `signal`, `runOnly`, mock functions, methods and timers. Module mocks require `--experimental-test-module-mocks`. `--test-update-snapshots` writes snapshots.
- `node:test/reporters` exposes `dot`, `tap`, `spec`, `junit` and `lcov`. `--test-reporter` can be paired with `--test-reporter-destination` multiple times.
- Without a file list, Lexe's `await run()` returns the current in-process plan summary. Use `lexe test -d <directory>` for [CLI file discovery](test-runner.md).
- Importing `test` or `it` from `node:test` also registers cases with `lexe test`. The CLI reports a failure when no test files match or a selected file registers no tests. A worker exiting before completion is a file-level failure, even if the child exits with code zero.

### `node:process`

- `process.config` and its nested objects are frozen. `getActiveResourcesInfo()` counts outstanding `fs.open` callback requests as `FSReqCallback`. Assignments to `debugPort` use numeric conversion and port range checks.
- With `--permission`, `process.loadEnvFile()` checks read access before reporting a missing path. It also checks the resolved target before reading.
- `util.parseEnv`, `process.loadEnvFile()` and `--env-file` share parsing of quoted multiline values, CRLF and repeated keys. The last occurrence in a file wins. Loading a file preserves values already in the environment.
- With `--permission`, filesystem grants distinguish exact file names, directory trees and wildcard prefixes. Child processes, workers, native addons and WASI have separate grants. A denied filesystem callback reports `ERR_ACCESS_DENIED` asynchronously where the Node API uses asynchronous error delivery.
- `--expose-internals` enables a limited set of diagnostic modules, including `internal/encoding` and selected option and event helpers. `internal/options` reports the test isolation mode and preserves Unicode warning paths from `NODE_OPTIONS`. Private bindings used by Node’s own tests, V8 intrinsics and OpenSSL-specific options remain incomplete. The [audit](../compat/audit/README.md#interpret-the-evidence) records the flags and the first failure for each case.
- `--trace-env` reports environment access. `--trace-env-js-stack` adds JavaScript frames. Diagnostic locations follow the QuickJS stack.

- Exceptions thrown by `queueMicrotask` and deferred filesystem callbacks reach `uncaughtException`. Without a handler the failing isolate exits. In a worker the parent receives the error and exit code, including an override set by the worker's synchronous `exit` listener.
- With redirected stdin and no script argument, or with an explicit `-`, the CLI reads a program from stdin. It uses `[stdin]` for the filename and leaves arguments after `-` in `process.argv`. Pausing a pipe-backed `process.stdin` releases the pending native read so an otherwise idle child can exit while the parent still holds the write end.
- `-p` and `--print` print the completion value of a script from an argument, a separate `-e` option or redirected stdin. Additional flags stay in `process.execArgv`. Module input reports `ERR_EVAL_ESM_CANNOT_PRINT`.
- `emitWarning` checks `noDeprecation` and `throwDeprecation` when called. A suppressed deprecation emits no event. A deprecation configured to throw raises the error on the next tick.
- Defining a string key on `process.env` requires a writable, enumerable, configurable data descriptor. A rejected definition leaves the environment unchanged.
- `beforeExit` handlers can schedule more work. Once final exit starts, timers and immediates created or refreshed by `exit` handlers cannot restart the event loop. On Unix, `SIGUSR1` listeners receive the signal name and platform signal number.
- The CLI drains `nextTick` callbacks at host callback boundaries and reports unhandled promise rejections before the next timer turn. Referenced work started in `beforeExit` can cause a later `beforeExit` event. An otherwise idle entry module with an unsettled top-level `await` exits with code 13. The [process tests](../compat/process-lifecycle/check.mjs) check the exit code and absence of a terminating signal for the entry point, a static dependency and an awaited dynamic import, including macOS debug builds.
- For process RSS and live buffer accounting, see [Memory diagnostics](memory-diagnostics.md#process-memory).
- `process.version` (`v24.3.0`) and `process.versions.node` (`24.3.0`) advertise the compatibility target. `process.release.name` is `"lexe"`. The version list identifies QuickJS and the linked libraries. `moduleLoadList` reflects Lexe's own bootstrap sequence.
- `process.config.variables.node_use_amaro` reports built-in TypeScript support even when stripping is disabled by a CLI flag. `process.features.typescript` reports the current mode. Lexe supplies its own implementation, so `process.versions` omits Amaro.
- The main Unix thread supports `process.execve()`. `process.domain` tracks active domains across native callbacks and promise reactions. `process.binding()` implements selected bindings only. `_getActiveHandles()` tracks owners of selected network, TLS, UDP and child-process handles.

### Native addons

- **N-API** native addon (`.node`) loading is supported when Lexe is built with `--features napi` on a dynamically linked target.
- Linux release binaries come in two flavours. The `-gnu` builds are dynamically linked against glibc (baseline 2.28) and support native addons. The `-musl` builds are fully static and do not load `.node` files, because `dlopen` is unavailable in a static musl binary. npm selects the right one automatically. Packages that ship native addons such as `node-pty` need the `-gnu` build.
- **V8 C++ ABI** addons targeting Node 24 (e.g. `better-sqlite3`) are supported with `--features v8-compat` through a limited QuickJS-backed V8 shim.
- Unix N-API-only builds resolve native imports before running addon initializers. When the V8 symbols are unavailable, `require()` and `process.dlopen()` throw a catchable `ERR_DLOPEN_FAILED`.
