# Compatibility matrix

> [!NOTE]
> This matrix tracks the [API probe](../compat/api-surface/probe.mjs) against Node.js 24.3.0. A check mark means the entry point is available. [Unit tests](../tests/unit), [process tests](../compat/process-lifecycle/check.mjs) and [required Node tests](../compat/node-upstream/manifest.json) cover selected behaviors. A passing export check alone does not establish behavioral equivalence.
>
> The table excludes internal names. The Node 24.3 entry points `node:test/reporters`, `node:trace_events`, `node:domain`, `node:punycode` and `node:sys` are currently unavailable.
>
> The [26 December audit](../compat/audit/safety/RESULTS.md) found no remaining P0 within the [five frozen boundaries](../compat/audit/safety/README.md). All 433 required Linux IDs and 429 macOS IDs passed, including the [14 repair groups](../compat/audit/safety/RESULTS.md#fourteen-groups-from-the-original-triage). Both builds passed 180 additional probes, [225 file argument checks](../compat/audit/stability/fs.mjs), [265 path and stream checks](../compat/audit/safety/paths.cjs) and [51 process tests](../compat/process-lifecycle/check.mjs).
>
> The full Linux inventory still contains 3,184 P1 and 488 P2 observations, with 12,367 more requiring review. Compare the [previous stability run](../compat/audit/stability/RESULTS.md) and [0.1.18 baseline](../compat/audit/BASELINE.md).

| [Node.js API](https://nodejs.org/api/index.html) | Node.js | lexe | Key differences from Node.js |
| --- | --- | --- | --- |
| node:assert | ✔︎ | ✔︎ | — |
| node:assert/strict | ✔︎ | ✔︎ | Strict comparison methods |
| node:async_hooks | ✔︎ | ✔︎ | `AsyncLocalStorage`, `AsyncResource`, and on-demand `createHook()` lifecycle tracking ([notes](#nodeasync_hooks)) |
| node:buffer | ✔︎ | ✔︎ | 31-bit `MAX_LENGTH` (`2147483647`) due to QuickJS-ng `ArrayBuffer` limit ([notes](#nodebuffer)) |
| node:child_process | ✔︎ | ✔︎⚠️ | [Child lifecycle and output](#nodechild_process). Missing internal `_forkChild` |
| node:cluster | ✔︎ | ✔︎\*⚠️ | JS cluster coordination via `node:child_process.fork` (Unix workers, IPC, `setupPrimary()`, `schedulingPolicy`, `SO_REUSEPORT` on `net.Server`); omits TCP handle passing and Windows `fork` workers |
| node:console | ✔︎ | ✔︎ | — |
| node:constants | ✔︎ | ✔︎ | — |
| node:crypto | ✔︎ | ✔︎⚠️ | WebCrypto + classic APIs (`hash`, `Hash`/`Hmac`, `createSign`/`createVerify`, `pbkdf2*`, `scrypt*`, `generateKey*`/`generateKeyPair*`, `DiffieHellman*`, `checkPrime*`/`generatePrime*`, RSA encrypt/decrypt, `chacha20-poly1305`, `getCipherInfo`, Ed448/X448); omits OpenSSL engine/FIPS/SPKAC `Certificate` ([details](#nodecrypto)) |
| node:dgram | ✔︎ | ✔︎⚠️ | `sendBlockList` rejects blocked UDP destinations on send or connect. `receiveBlockList` drops matching datagrams before the `message` event. Missing internal `_createSocketHandle` |
| node:diagnostics_channel | ✔︎ | ✔︎ | — |
| node:dns | ✔︎ | ✔︎ | [Resolver cancellation and local addresses](#nodedns) |
| node:dns/promises | ✔︎ | ✔︎ | [Resolver cancellation and local addresses](#nodedns) |
| node:events | ✔︎ | ✔︎ | `EventTarget` accepts listener objects with `handleEvent`. Aborting the registration signal removes the listener, including before the first dispatch |
| node:fs | ✔︎ | ✔︎⚠️ | [Copy and write behavior](#nodefspromises). `lchmod` and `lchmodSync` are undefined on Linux, matching Node |
| node:fs/promises | ✔︎ | ✔︎⚠️ | [File copying, handles and cancellation](#nodefspromises) |
| node:http | ✔︎ | ✔︎\* | [Streaming, connection pooling and limits](#nodehttp) |
| node:http2 | ✔︎ | ✔︎⚠️ | Native HTTP/2 (`createServer`, `createSecureServer`, `connect`, `performServerHandshake`, streaming request/response bodies & trailers, multiplexed streams, server push) ([notes](#nodehttp2)) |
| node:https | ✔︎ | — | Requires TLS feature build; follows `node:tls` security policy ([notes](#nodehttps)) |
| node:inspector | ✔︎ | ✔︎⚠️ | `url()` returns `undefined`; `Session` supports in-process memory profiling; no remote server ([details](#nodeinspector)) |
| node:inspector/promises | ✔︎ | ✔︎⚠️ | `url()` returns `undefined`; promise-only `Session` subclass supporting in-process HeapProfiler; no remote server ([details](#nodeinspector)) |
| node:module | ✔︎ | ✔︎ | TypeScript stripping, worker `register`, on-disk bytecode compile cache, `Module._load`, and CJS/ESM loader ([notes](#nodemodule)) |
| node:net | ✔︎ | ✔︎⚠️ | `blockList` checks each resolved TCP address before connecting and drops blocked peers before the server callback. Blocked attempts report `ERR_IP_BLOCKED`. Aborting the connection signal also closes a connected socket with `ABORT_ERR`. `resetAndDestroy()` sends a TCP reset. A reading peer receives `ECONNRESET`. Missing `_createServerHandle` and some `SocketAddress` and `BlockList` static helpers |
| node:os | ✔︎ | ✔︎ | — |
| node:path | ✔︎ | ✔︎ | — |
| node:path/posix | ✔︎ | ✔︎ | POSIX path semantics |
| node:path/win32 | ✔︎ | ✔︎ | Windows path semantics |
| node:perf_hooks | ✔︎ | ✔︎ | — |
| node:process | ✔︎ | ✔︎⚠️ | Runtime identity; missing `execve`, deprecated `domain`, and internal C++/V8 hooks (`binding`, `_linkedBinding`, `moduleLoadList`, `_debugProcess`, etc.) ([notes](#nodeprocess)) |
| node:querystring | ✔︎ | ✔︎ | — |
| node:readline | ✔︎ | ✔︎ | — |
| node:readline/promises | ✔︎ | ✔︎ | — |
| node:repl | ✔︎ | ✔︎\* | JS implementation (`REPLServer`, `start()`, `writer`, `Recoverable`, `REPL_MODE_*`, dot commands, completion, and history) |
| node:sea | ✔︎ | ✔︎ | Asset APIs supported; Lexe uses its own compiled SEA container format ([notes](#nodesea)) |
| node:sqlite | ✔︎ | ✔︎⚠️ | [64-bit integer handling and limits](#nodesqlite) |
| node:stream | ✔︎ | ✔︎\* | `compose()` writes to the first stage and reads from the last. The duplex propagates backpressure and errors through the chain |
| node:stream/consumers | ✔︎ | ✔︎\* | Collect a readable as bytes, text, JSON or a Blob |
| node:stream/promises | ✔︎ | ✔︎\* | JavaScript stream implementation |
| node:stream/web | ✔︎ | ✔︎ | — |
| node:string_decoder | ✔︎ | ✔︎ | — |
| node:test | ✔︎ | ✔︎\*⚠️ | [JavaScript test runner](#nodetest) |
| node:timers | ✔︎ | ✔︎ | A callback can cancel a later callback in the same batch. Numeric timeout IDs and their decimal strings work with `clearTimeout`. An unreferenced immediate alone allows exit |
| node:timers/promises | ✔︎ | ✔︎ | — |
| node:tls | ✔︎ | ✔︎ | Supports `pfx`/encrypted PEMs, async `SNICallback`, `ALPNCallback`, soft mTLS (`requestCert: true, rejectUnauthorized: false`), TLS session resumption, `rootCertificates`/`getCACertificates()`, and write backpressure; intentionally disables TLS < 1.2, weak `ciphers`/`sigalgs`/`dhparam`/`crl`/`psk`/`ocsp`, and `renegotiate()` ([notes](#nodetls)) |
| node:tty | ✔︎ | ✔︎ | — |
| node:url | ✔︎ | ✔︎ | `URL` and `URLSearchParams` replace lone surrogates with U+FFFD. Iterators observe subsequent query edits |
| node:util | ✔︎ | ✔︎ | `MIMEParams` supports JSON serialization and quotes parameter values containing separators |
| node:util/types | ✔︎ | ✔︎ | — |
| node:v8 | ✔︎ | ✔︎⚠️ | QuickJS memory stats (`"quickjs"` heap space); `setFlagsFromString` no-op; structured-clone-backed serialization; experimental QuickJS heap snapshots; missing `GCProfiler` ([details](#nodev8)) |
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
| ECMASCRIPT | ✔︎ | QuickJS-ng engine (31-bit `ArrayBuffer` limit, no `ShadowRealm`, stub `Error.captureStackTrace`/`CallSite` fields) ([notes](#ecmascript)) |
| ENCODING | ✔︎ | `TextEncoder` replaces lone surrogates with U+FFFD. `encodeInto` consumes only complete code points that fit in the destination |
| FETCH | ✔︎ | Supports HTTP/1.1 and HTTP/2 streaming, `file:`, `blob:` and `data:` URLs, SRI `integrity` and in-memory `caches`. Browser-origin policies are limited ([notes](#fetch)) |
| FILEAPI | ✔︎ | — |
| HR-TIME | ✔︎ | — |
| HTML | ✔︎ | — |
| STREAMS | ✔︎ | — |
| URL | ✔︎ | — |
| URLPATTERN | ✔︎ | — |
| WASM-JS-API-2 | ✔︎⚠️ | `wasmz` engine (GC, exception handling, typed function references, shared memory, Memory64, multi-value, bulk memory, reference types, SIMD); missing JS constructors `WebAssembly.Function`/`Tag`/`Exception`, JSPI (`Suspending`/`promising`), and `v128` JS boundary; synchronously mirrored `Memory.buffer`; retained `externref`s ([details](#wasm-js-api-2)) |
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
| Temporal | ✔︎⚠️ | Implements `Duration`, `Instant`, `PlainDate`, `PlainDateTime`, `PlainTime`, `PlainYearMonth`, `PlainMonthDay`, `ZonedDateTime`, and `Now`; ISO-8601 calendar only, without non-ISO calendars or full ICU `toLocaleString()` ([details](#temporal)) |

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

## Partial support details

### Node.js APIs

#### `node:crypto`

- `randomFill` and `randomFillSync` interpret offsets relative to the supplied view. Typed arrays use element counts. Buffer, DataView and ArrayBuffer use bytes. An invalid range throws before the callback is scheduled.
- WebCrypto accepts the `RSA-OAEP` JWK label for SHA-1 and the matching suffixed labels for SHA-2. A mismatched label rejects the import with `DataError`. The default backend also round-trips RSA private keys through PKCS#8.

- Supports WebCrypto and classic Node crypto APIs: streaming `Hash`/`Hmac`, one-shot `crypto.hash()`, `createSign`/`createVerify`, `Sign`/`Verify`, `pbkdf2`/`pbkdf2Sync`, `scrypt`/`scryptSync`, `generateKey`/`generateKeySync`, `generateKeyPair`/`generateKeyPairSync`, `DiffieHellman`/`DiffieHellmanGroup`/`createDiffieHellman*`/`getDiffieHellman`, `checkPrime*`/`generatePrime*`, `privateEncrypt`/`publicDecrypt`/`publicEncrypt`/`privateDecrypt`, `chacha20-poly1305`, `getCipherInfo`, `Ed448`/`X448`, encrypted PKCS#8 PEM import/export, and `prng`/`pseudoRandomBytes`/`rng`/`fips`/`getFips`/`DH_*`/`OPENSSL_VERSION_NUMBER`.
- Intentionally rejects `RSA_PKCS1_PADDING` on `privateDecrypt` (CVE-2023-46809 mitigation matching Node 24) and `MD5` in RSA-OAEP; omits OpenSSL engine/SPKAC/FIPS mutability APIs (`Certificate`, `setFips`, `setEngine`, `secureHeapUsed`, `ENGINE_*`/`SSL_OP_*`/`RSA_X931_PADDING` constants); algorithm availability depends on the compiled backend (default RustCrypto vs `graviola`).

#### `node:inspector`

- `url()` always returns `undefined`. `Session` supports in-process HeapProfiler snapshot, GC and allocation-sampling commands. Other domains and cross-thread session routing report `ERR_INSPECTOR_NOT_AVAILABLE`.
- No CDP/WebSocket debugging protocol server; `open()`, `close()`, `waitForDebugger()`, `Network`, and `console` are omitted by design.

#### `node:v8`

- Backed by QuickJS `JS_ComputeMemoryUsage` rather than V8: `getHeapSpaceStatistics()` always returns a single `"quickjs"` space, and `heap_size_limit` falls back to `Number.MAX_SAFE_INTEGER` when `malloc_limit === 0`.
- `setFlagsFromString()` is a no-op; `cachedDataVersionTag()`, `serialize()`, `deserialize()`, `Serializer`, `Deserializer`, `DefaultSerializer`, and `DefaultDeserializer` are implemented (backed by structured clone wire format rather than V8 binary snapshots).
- `writeHeapSnapshot` and `getHeapSnapshot` export a QuickJS graph with [documented coverage limits](memory-diagnostics.md). Sampling is available through `lexe:diagnostics` and in-process HeapProfiler commands. `GCProfiler`, `queryObjects`, `startupSnapshot`, and coverage APIs (`takeCoverage`, `stopCoverage`) remain unavailable.

#### `node:wasi`

- Implements WASI Preview 1 (`version: "preview1"`) backed by `wasmz`: `new WASI({ version, args, env, preopens, returnOnExit, stdin, stdout, stderr })`, `wasi.wasiImport` (46 Preview 1 functions, overridable with custom JS functions), `wasi.getImportObject()`, `wasi.start(instance)` (returns exit code when `returnOnExit: true`), and `wasi.initialize(instance)`.
- WASI Preview 2 (`preview2` / Component Model) is not supported.

### Web Platform APIs

#### `WASM-JS-API-2`

- Backed by `wasmz` (`wasmz` bytecode VM) rather than V8.
- Supports GC types (`struct`/`array`/`i31`), exception handling, typed function references, shared memory (`new WebAssembly.Memory({ initial, maximum, shared: true })`), threads/atomics, `Memory64`, multi-value, bulk memory, reference types (`externref`/`funcref`), and internal `v128` SIMD.
- Missing JS-level constructors/helpers (`WebAssembly.Function`, `Tag`, `Exception`, JSPI `Suspending`/`promising`) and crossing `v128` SIMD values at the JS/Wasm boundary (`TypeError`).
- `Memory.buffer` uses a synchronously copied mirror `ArrayBuffer` instead of zero-copy shared memory, and `externref` entries are retained until realm teardown.

#### `WASM-WEB-API-2`

- `compileStreaming()` and `instantiateStreaming()` validate `Response.ok` and `Content-Type: application/wasm`, then buffer the entire response via `response.arrayBuffer()` before compiling (no incremental streaming compilation).

### Other features

#### `Intl`

- Implements `Intl.DateTimeFormat`, `Intl.Collator`, `Intl.NumberFormat`, `Intl.ListFormat`, `Intl.Segmenter`, `Intl.Locale`, `Intl.PluralRules`, `Intl.RelativeTimeFormat`, `Intl.DisplayNames`, `Intl.DurationFormat`, and `Intl.supportedValuesOf()` (`timeZone`, `calendar`, `collation`, `currency`, `numberingSystem`, `unit`), plus `Date.prototype.toLocaleString` with `timeZone`.
- `Intl.getCanonicalLocales` normalizes and deduplicates language tags. The nine formatter constructors expose `supportedLocalesOf` using a compact locale inventory. Coverage is smaller than full ICU. Unsupported labels may fall back to English or to the supplied code.
- Serbian duration formatting uses Cyrillic or Latin unit labels, local number separators and the `one`, `few` and `other` plural forms. `Date.prototype.toLocaleString` uses the corresponding date patterns. The separate `toLocaleDateString` method still uses the engine's default date format for these locales.
- `NumberFormat` accepts the 45 sanctioned simple units and their `-per-` combinations. Unit labels use English data, including short, narrow and long liter forms. Full locale-specific unit patterns remain outside this subset.

#### `Temporal`

- Implements `Duration`, `Instant`, `PlainDate`, `PlainDateTime`, `PlainTime`, `PlainYearMonth`, `PlainMonthDay`, `ZonedDateTime`, and `Now` (backed by `jiff`), including `PlainDate.prototype.toPlainYearMonth()` / `toPlainMonthDay()`.
- Supports the `iso8601` calendar only (no non-ISO calendar systems or full ICU-backed `toLocaleString()`).

## Pending Decisions

All previously tracked architectural/product decisions have been resolved: QuickJS engine limits (`ArrayBuffer` 31-bit limit, no `ShadowRealm` or V8 engine integration), no CDP inspector server, Lexe's native SEA container format, no `XMLHttpRequest`, and compact WebIDL coercions are accepted as documented runtime positioning. Remaining internal-only or platform/engine API-surface exclusions are enforced in [`compat/api-surface/allowlist.json`](../compat/api-surface/allowlist.json).

## Other notes

### `node:buffer`

- `constants.MAX_LENGTH` and `kMaxLength` are capped at `2147483647` by QuickJS.
- `Buffer.from({ buffer })` produces an empty Buffer when the object wraps an ArrayBuffer or SharedArrayBuffer without an array-like length. `Buffer.from(buffer)` uses the backing store directly.
- `Buffer.from()` accepts serialized `{ type: "Buffer", data: [...] }` objects and array-like values. Passing a typed array copies its elements. Passing its `ArrayBuffer` shares the specified byte range and checks the offset and length.

### `node:child_process`

- `spawn`, `spawnSync` and `fork` take the current JavaScript environment when called. Updating or deleting a `process.env` key changes the next child's default environment. Explicit environments omit undefined entries.
- A synchronous shell command can still wait for inherited output pipes after the shell receives its timeout signal. A direct executable with the same timeout returned promptly in the Linux comparison.
- `spawnSync`, `execSync` and `execFileSync` apply the requested encoding to string input. A typed array or DataView contributes only the bytes in the view. `exec` and `execFile` default to UTF-8 when the encoding option is omitted. An explicit `undefined`, `null`, `"buffer"` or unknown encoding requests binary output. A `maxBuffer` error preserves the prefix returned by Node's per-stream limit.
- The child can exit before its pipes finish. `close` waits for pending stdout and stderr reads. Large `read(n)` requests increase the buffering limit without reserving all the requested memory up front. The [lifecycle tests](../compat/process-lifecycle/check.mjs) verify the actual bytes at both `end` and `close` with a slow reader and a 128 KiB read.
- `child.stdin.write()` counts queued and in-flight bytes. After it returns `false`, wait for `drain` before resuming. The exact threshold depends on the platform and how quickly the child reads. Calling `end()` with pending data flushes those writes before `finish`.
- An exception thrown by an `exec` or `execFile` callback reaches the parent process. Handling it through `uncaughtException` permits normal exit. Without a handler the process exits with code 1.
- A successful `spawn` event precedes pipe data and exit events, even for short-lived commands. A failed spawn emits `error` followed by `close` without an `exit` event. `spawnSync` preserves the chunk that triggers `ENOBUFS`.
- `util.promisify(execFile)` and `util.promisify(exec)` expose `.child` on the promise. Both output streams are available on the result or the rejection error.

### `node:dns`

- `Resolver.cancel()` includes requests made in the same turn. Outstanding lookups and reverse lookups reject with `ECANCELLED` in submission order. New queries can use the resolver immediately. Normal replies are delivered as they arrive.
- `Resolver.setLocalAddress` accepts IPv4 and IPv6 in either order and rejects two addresses of the same family.

### `node:sqlite`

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

- `stat`, `lstat` and `fstat` expose writable numeric fields on each result. A first read caches each `Date` using the rounded millisecond value. Assigning a date field before or after that read changes only that instance. The number and BigInt forms have separate prototypes. Explicitly calling the deprecated `fs.Stats` constructor emits `DEP0180`.
- Promise-based `readFile`, `writeFile` and `appendFile` accept a path or a `FileHandle`. Numeric descriptors work in the sync and callback variants. `fs.read`, `fs.readSync`, `rm` and `rmdir` reject array options, including nested proxies. `FileHandle.read(buffer, options)` follows Node's separate destructuring rules.
- `WriteStream` retries short writes from the first unacknowledged byte. Six consecutive zero-byte or `EAGAIN` attempts fail the stream. With `start` and a partial `writev`, Lexe advances by the acknowledged bytes. Node 24.3.0 can leave a gap on that retry. The [regression](../tests/unit/fs-streams.test.ts) checks contiguous output.
- On Unix, a process file size limit can cause a short write followed by `EFBIG`. The CLI catches `SIGXFSZ` so the caller can handle the error. The written prefix remains on disk. File streams report the accepted byte count and emit an error without a successful `finish`.
- An invalid stream encoding fails before the file is opened. In particular, `createWriteStream(path, { encoding: "buffer" })` preserves the existing file on `ERR_UNKNOWN_ENCODING`. Node 24.3.0 can truncate it before returning that error.
- `createReadStream` and `createWriteStream` read enumerable options once. A descriptor takes precedence over the path. Supplying both a `FileHandle` and a custom `fs` provider throws `ERR_METHOD_NOT_IMPLEMENTED`. `WriteStream.close()` drains queued writes. Closing a shared handle waits for its streams to release it.
- Callback reads and writes on file descriptors run off the JS thread. The operation retains the file it was given even if the caller closes that descriptor. A short read from a stream copies the returned bytes into a smaller buffer.
- Recursive `mkdir` applies the requested mode and umask when creating a directory, preserves existing modes and respects symlinks before `..`. `mkdtemp` requires an existing parent. Recursive `opendir` traverses descendants and iteration closes the directory on early return.
- `rename` decodes file URLs once and accepts raw Buffer paths on Unix. On platforms without `O_SYMLINK`, `fs.promises.lchmod()` rejects with `ERR_METHOD_NOT_IMPLEMENTED`.
- `utimes`, `lutimes`, `futimes` and `FileHandle.utimes` accept numeric timestamps, numeric strings and dates. Invalid timestamp arguments leave both times unchanged.
- `fs.writeSync`, `fs.write` and `FileHandle.write` validate byte offsets and lengths against the supplied view before writing. An invalid range leaves file contents and the shared cursor unchanged. The sync and callback APIs throw at the call site without invoking the callback. `FileHandle.write` rejects its promise. An empty view passed to `FileHandle.write` returns zero before reading options.
- Truncation lengths, open modes, copy and removal options, write encodings and abort signals are checked before filesystem mutations. Vector I/O validates all views before transferring data. A failed validation leaves the destination and cursor unchanged.
- Single-buffer reads accept BigInt file positions, including `-1n` for the current cursor. Positions outside the supported signed 64-bit range fail without wrapping.
- `readdir` and `readdirSync` return names relative to the requested directory for both `.` and `./`. A Dirent reports its basename and the containing `parentPath`. Both APIs use the type from the directory entry when available so that a concurrent rename does not require reopening the old path. Recursive Buffer encoding still differs from Node 24.3.0 on some inputs.
- Positional writes preserve the shared cursor on Unix, including vector writes and FileHandle calls. On append descriptors, macOS honors the explicit offset and Linux appends. Both behaviors follow the host Node runtime.

- `copyFile` preserves the source when both paths identify the same file, including hard links. On macOS, if `COPYFILE_FICLONE_FORCE` fails on an existing target, Lexe preserves that entry. Node 24.3 can remove it on failure.
- `cp` rejects self-copies and file/directory conflicts before replacing a destination. With `dereference: true`, the checks follow symbolic links. When replacing an existing regular file, `cp` writes the new contents separately so other hard links keep their original bytes. These checks also apply to the synchronous APIs.
- Invalid `flush` options fail before the file is opened. Writes with `flush: true` synchronize the descriptor before closing. Write streams report synchronization errors and still close owned descriptors. ASCII and Latin-1 writes use the same byte conversion as `Buffer.from`.
- `FileHandle.writeFile` and `appendFile` respect the open descriptor's position and flags. Open with `"a"` for append-only writes. Opening a path with `"w"` truncates it.
- Reads and writes check `AbortSignal` before starting and between chunks. Cancellation can leave bytes that have already been written in the file.
- A transferred file handle keeps its open descriptor and position. The sender loses access once the transfer succeeds.
- The `FileHandle.readLines()` and `readableWebStream()` convenience methods are still missing. Use the Node-style file stream APIs for incremental reads.
- When `fs.watchFile()` starts on a missing file, Lexe omits Node's initial notification with two zeroed stat objects. It reports subsequent file creation. Code that waits for the first notification before creating the file can stall.
- Recursive watch events can differ across platforms. A file update on macOS produced `rename` where Node reported `change`. A watched symlink on Linux produced the opposite difference.

### `node:worker_threads`

- `trackUnmanagedFds` defaults to true. A worker releases raw descriptors from sync and callback opens before emitting `exit`. With `false`, the caller retains responsibility for closing them. Retaining a finished `Worker` object does not keep its I/O driver open. A failure during VM or I/O driver initialization reports `ERR_WORKER_INIT_FAILED` to the parent.
- Worker entries accept absolute paths, paths starting with `./` or `../`, and `file:` or `data:` URL objects. With `eval: true` the source must be a string. Entry, environment and name validation runs before detaching the caller's buffers. The Worker constructor reads indexed entries of `transferList`.
- An explicit worker `env` object replaces the inherited environment. Use `SHARE_ENV` to share updates. A first `require()` of a built-in module still works if the current directory becomes unavailable.
- Transfer validation checks `markAsUntransferable`, `markAsUncloneable`, port identity and file-handle state before detaching the sender. A failed clone leaves unrelated transferable buffers usable. Port delivery yields between batches so a self-posting channel can coexist with timers.
- A worker receives its own `argv` and `execArgv`. Explicit worker options support `--import`, `--no-warnings`, `--trace-warnings`, `--enable-source-maps`, `--no-addons`, `--no-experimental-sqlite` and `--experimental-vm-modules`. File and data URL workers await imports before the entry point. CommonJS eval workers expose the flags without running those imports. Worker code cannot replace the process with `process.execve`.
- `await worker.terminate()` waits for the worker runtime and its listeners to shut down. The parent receives one `exit` event and sees `threadId === -1`. Nested workers release their own message handlers. A transferred port retains pending messages and stops keeping the sender alive.
- `postMessageToThread()` waits for the destination to dispatch the message and reports a missing listener, a handler error or a timeout.
- Worker threads reserve space for native calls in addition to the QuickJS stack budget. Exceeding `stackSizeMb` raises a `RangeError` on the worker and exits it with code 1. The parent can continue starting workers. Termination cancels outstanding jobs and releases timer callbacks before the isolate is freed.
- A worker's `process.exit()`, `process.exitCode` and uncaught failures affect that worker. The parent receives the worker's `exit` event. Workers cannot change the process working directory. Worker-owned listeners are released before the parent receives the exit code.
- An explicit worker `process.exit()` runs synchronous `exit` listeners once. Pending promise reactions, I/O callbacks, timers and queued port messages cannot run afterward. The worker stops its own children before reporting exit. This does not roll back work already issued to the operating system.
- A worker with an unsettled top-level `await` can stay alive where Node exits with code 13. Calling `ref()` from the parent's `beforeExit` after an earlier `unref()` can also leave the parent waiting. The [audit](../compat/audit/safety/RESULTS.md) records both timeouts.
- Uses **OS-thread worker isolates** (QuickJS per thread) with structured-clone `postMessage`, in-process `MessageChannel`, environment data sync, `SHARE_ENV`, `postMessageToThread()`, `moveMessagePortToContext()`, piped worker stdio (`stdin`, `stdout`, `stderr`), QuickJS-backed `resourceLimits` (`stackSizeMb` via QuickJS max stack size, `maxOldGenerationSizeMb` via `JS_SetMemoryLimit`), and **SharedArrayBuffer** hooks for shared memory within the process.
- `Worker.prototype.getHeapSnapshot()` requests a QuickJS snapshot on the worker thread and returns a file-backed Readable; see [Memory diagnostics](memory-diagnostics.md).

### `node:vm`

- In an `afterEvaluate` context, a deadline interrupt discards that context's pending jobs before returning to the caller. Subsequent turns and context reuse cannot run the timed-out jobs. The caller's own queue remains intact.
- This also applies to `SourceTextModule.evaluate()`. In the Node 24.3.0 comparison, explicitly re-entering a context after a module timeout could run an earlier queued job. Lexe keeps only work submitted after the interruption.
- A conflicting global lexical declaration can produce a `SyntaxError` at `new vm.Script()` in Lexe. The Node 24.3.0 control reports it at evaluation.
- VM imports use the loader selected for that compilation. Scripts, linked modules, cached code and functions cannot inherit another script's loader by sharing its filename. Direct `eval` inherits the enclosing VM loader. In VM code, indirect `eval` and `Function` have no loader. Calling `import()` with no loader rejects with `ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING`.

### `ECMASCRIPT`

- Powered by QuickJS-ng rather than V8: `ArrayBuffer` maximum length is `2147483647` (31-bit limit).
- Full ES2024 RegExp `/v` (`unicodeSets`) is supported, including `--`/`&&`/nested character classes, `\q{...}`, and Unicode 17.0.0 emoji properties of strings (`Basic_Emoji`, `Emoji_Keycap_Sequence`, `RGI_Emoji_*`, `RGI_Emoji`).
- `ShadowRealm` is not implemented (intentional engine boundary).
- V8-specific `Error.captureStackTrace` and `CallSite` methods (`isEval`, `isNative`, `isConstructor`, `isToplevel`, `getEvalOrigin`, `getMethodName`, `getTypeName`, `getThis`) are lightweight stub polyfills.

### `WEBIDL`

- `DOMException` instances expose their own stack. Lexe implements core JS/Rust conversions. Full WebIDL prototype, branding, dictionary and overload checks remain outside the supported subset (`idlharness`).

### `XHR`

- Implements `FormData` and `ProgressEvent`; omits `XMLHttpRequest` intentionally (matching Node.js; server/CLI runtimes use `fetch()` or `node:http`/`node:https`).

### `node:async_hooks`

- Implements `AsyncLocalStorage`, `AsyncResource`, `createHook()`, `executionAsyncId()`, `executionAsyncResource()`, `triggerAsyncId()`, and `asyncWrapProviders`.
- Async lifecycle tracking stays on a zero-overhead fast path when no `AsyncLocalStorage` instance or enabled `createHook()` hook is active, and activates dynamically on demand as soon as any `createHook().enable()` (or `AsyncLocalStorage`) is enabled without requiring `LEXE_ASYNC_HOOKS=1`.

### `node:http`

- `IncomingMessage.setEncoding()` uses a single decoder per request or response. Split characters and Base64 groups survive chunk boundaries. All data listeners see the same decoded strings. Sized reads count JavaScript string units, including the last partial group at EOF.
- A write to a destroyed HTTP/1 message returns `false` and reports `ERR_STREAM_DESTROYED` to its callback on the next tick. A write after `end()` reports `ERR_STREAM_WRITE_AFTER_END` to the callback before emitting `error` on a live message.
- Outgoing requests and responses expose `writable` for legacy pipe sources. A legacy `url.parse()` result preserves request options, including the method, headers and explicit authorization.
- Piping a response into an already disconnected client no longer waits indefinitely for `drain`. If a destination closes while the source is paused, any other blocked destinations must still drain before reading resumes.
- `Expect: 100-continue` sends the headers before the body and dispatches `continue` on the interim response. A successful `CONNECT` passes the socket and unread bytes to the application and removes the socket from the HTTP agent pool.
- A `101` upgrade preserves binary bytes following the headers. Client requests accept flat header arrays and arrays of name/value pairs.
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

### `node:tls`

- Server sockets report `authorized === false` if the server never requested a client certificate. With `requestCert: true`, a verified client reports `true`. With `rejectUnauthorized: false`, an absent or untrusted client certificate leaves the socket unauthorized and sets `authorizationError`. The OpenSSL backend includes the client leaf in `getPeerCertificate()`.
- With certificate verification enabled, a configured intermediate can complete a chain to a trusted root. Treating that intermediate as the trust anchor requires `allowPartialTrustChain: true`. An explicit empty CA list supplies no anchors. HTTPS and HTTP/2 clients check the peer identity after chain verification.
- An empty client `servername` disables the SNI extension. The HTTPS client still checks the certificate against the destination host when verification is enabled.
- The default Rustls build rejects some legacy certificates accepted by Node, including X.509 v1 fixtures. This can prevent a connection before a custom hostname callback runs.
- A TLS socket flushes application data before sending `close_notify`. If the peer has already closed, a failed reciprocal shutdown after EOF can still complete cleanly. Application write and flush errors reach the caller.
- Supports `pfx`/passphrase, encrypted PKCS#8 PEMs, async `SNICallback`, `ALPNCallback`, soft mTLS (`requestCert: true, rejectUnauthorized: false`), TLS session resumption (`session` / `ticket` / `"session"` event / `isSessionReused()`), `tls.rootCertificates`, `tls.getCACertificates()`, and write backpressure / `"drain"` signaling.
- Intentionally enforces TLS 1.2+ (`TLS < 1.2` unsupported), rejects weak/custom `ciphers`/`sigalgs`/`dhparam`/`crl`/`psk`/`ocsp`, and disables `TLSSocket.renegotiate()` for security.

### `WEBCRYPTO`

- WebCrypto copies the supplied input and signature ranges at invocation time. Reusing the backing buffer immediately after calling `digest`, `sign` or `verify` does not change the pending operation. Typed array offsets are honored.
- Classic `Hash.update`, `Hmac.update` and RSA operations decode encoded strings and preserve binary views. The default crypto backend reads legacy DSA keys and supports DER and IEEE P1363 signature formats for interoperability.
- Supports `AES-CBC`/`CTR`/`GCM`/`KW`, `HMAC`, `RSASSA-PKCS1-v1_5`, `RSA-PSS`, `RSA-OAEP`, `ECDSA`, `ECDH`, `Ed25519`, `Ed448`, `X25519`, `X448`, `HKDF`, `PBKDF2`, `Argon2d`/`Argon2i`/`Argon2id`, `ChaCha20-Poly1305`, and `SHA-*`.
- Omits `AES-OCB`, and availability varies on non-default crypto backends (e.g. `graviola`).

### `FETCH`

- A peer that closes an HTTP/1.1 connection without declaring `Connection: close` can race a subsequent request on that connection. In the loopback test, the next POST could fail with `SendRequest`. Lexe does not automatically replay that POST.
- Each redirect resolves `Location` against the current URL. A `Request` carries its `redirect` mode, including `manual` and `error`. A manual response retains the original response URL. Repeated header values are combined, while `getSetCookie()` preserves separate cookies.
- Aborting after headers arrive stops a pending reader or a body helper such as `text()`. Already delivered bytes are unaffected.
- Supports HTTP/1.1 & HTTP/2 (`h2` over TLS ALPN) streaming `Request`/`Response` bodies (`duplex: "half"`, abort & mid-stream error reset propagation), `Response.clone()`/`Request.clone()`, `data:`, `blob:`, and local `file:` URLs (`GET`/`HEAD` reading with HTTP `200`/`403`/`404`/`500` status mapping).
- Supports Subresource Integrity (`integrity` with `sha256`/`sha384`/`sha512` strongest-tier verification) and per-context in-memory `CacheStorage` (`caches`) / `Cache` (`open`, `has`, `keys`, `delete`, `match`, `matchAll`, `add`, `addAll`, `put`, `Vary` matching).
- `Request` validates and clones `credentials`, `referrer` and `referrerPolicy`. These fields describe the request. The transport does not implement browser cookie policy, referrer policy, priority, CORS preflight or forbidden-header enforcement.

### `node:http2`

- The first write is submitted immediately. Lexe can combine later writes from the same JS turn into larger DATA frames while preserving byte order, backpressure and write callbacks.
- Closing the listener drains active sessions before the server close callback. Flow-controlled responses can span several windows even when `server.close()` or `session.close()` follows `stream.end(data)` immediately.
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
- The upstream TLS tunnelling case that forwards a raw socket to `createSecureServer()` and wraps a CONNECT stream in another TLS socket remains unsupported. Its setup can time out before the proxy sends a response.
- When both peers close at once, the client continues reading for a final `GOAWAY` after shutting down the write side. This final read stops on the frame, EOF, 64 KiB or 100 ms, whichever comes first. Closing an idle server sends a final `GOAWAY` without an extra application-visible `ping`. Active streams can finish their responses.
- Late readers, pushed responses, `pause()`/`resume()` and async iterators use the same per-stream readable queue. When the queue fills, Lexe withholds stream credit. A separate 1 MiB connection window lets other streams progress while one reader is paused. Destroying the session releases blocked readers.
- Closing a session before connection rejects queued requests with `ERR_HTTP2_GOAWAY_SESSION` before the server receives them. A compatibility response written immediately after `end()` returns `false` and calls back with `ERR_STREAM_WRITE_AFTER_END`. The peer receives `ERR_HTTP2_STREAM_ERROR`.
- Server streams support `respondWithFile`, `respondWithFD`, informational `additionalHeaders` and trailing headers. With `waitForTrailers` enabled, call `sendTrailers` from `wantTrailers` after the last DATA frame. Clients receive informational responses such as 103 via `headers`.
- Concurrent client streams preserve their own `AsyncLocalStorage` context for `response`, `data` and `end`. A thrown server handler reaches the process exception handler. If the application catches it, Lexe resets the affected stream.
- `session.request()` defaults to `GET /` using the connected authority. Stream and session timeouts measure inactivity. Setting the duration to zero disables the timer.
- Both session types support ping payloads, local and remote settings, custom settings, and peer acknowledgements. The client and server can use a JavaScript `Duplex` transport. HTTP/2 uses the configured TLS backend. Rustls rejects legacy X.509 v1 certificates.
- `session.state` reports stream IDs and connection windows. HPACK table sizes are unavailable and reported as zero. The queue count covers pending control frames. Configure frame and header limits at connection creation. Later updates are sent to the peer, but the underlying `h2` decoder keeps the initial local limits.
- The native module provides `createServer`, `createSecureServer`, `connect`, `performServerHandshake`, `ServerHttp2Session`, `ClientHttp2Session`, `Http2ServerRequest`, `Http2ServerResponse`, streaming full-duplex server request/response bodies & trailers, multiplexed concurrent streams, server push (`stream.pushStream`, `res.createPushResponse`, and client `"stream"` / `"push"` reception with `enablePush` setting), `getDefaultSettings`, 6-byte `getPackedSettings`/`getUnpackedSettings`, `sensitiveHeaders`, and full `constants` (253 entries).
- Browser builds may still use the embedded load-time stub when the native module is unavailable.

### `node:module`

- Synchronous `require()` rejects an ES module graph containing top-level `await` with `ERR_REQUIRE_ASYNC_MODULE` before evaluating the graph. Use `await import()` to load it, including when a dependency awaits filesystem I/O.
- File URL queries and fragments participate in ES module identity. The filesystem path is decoded separately. Repeated imports of the same URL reuse the module. JSON imports require `with { type: "json" }` and share the same object with `require` for an undecorated path.
- Package resolution follows the declaration order of matching `exports` and `imports` conditions. `--no-addons` disables the `node-addons` condition and native addon loading. Explicitly blocked and unexported subpaths stay inaccessible. `import.meta.resolve()` returns public URLs for CommonJS files.
- Provides CommonJS and ESM module loading (`Module`, `createRequire`, `require.resolve`, `require.cache`, `require.extensions`, writable `_resolveFilename`/`_nodeModulePaths`, `Module._load`, `Module._compile`, and internal compatibility helpers `_resolveLookupPaths`, `_findPath`, `_stat`, `_initPaths`, `_pathCache`, `_preloadModules`, `_readPackage`, `globalPaths`, `runMain`, `wrap`, `wrapper`).
- Supports `stripTypeScriptTypes(code[, options])` (`'strip'` and `'transform'` modes, inline/URL source maps, `ERR_UNSUPPORTED_TYPESCRIPT_SYNTAX` on non-erasable TypeScript syntax) and [direct TypeScript execution](typescript.md).
- Supports on-disk QuickJS bytecode compile cache (`enableCompileCache`, `flushCompileCache`, `getCompileCacheDir`, `NODE_COMPILE_CACHE`, `NODE_DISABLE_COMPILE_CACHE`) for both CommonJS and ESM modules.
- Supports synchronous `registerHooks()` and OS worker-thread `module.register(specifier[, parentURL][, options])` (`initialize`, `transferList` / `MessagePort`, async `resolve` and `load` hook chaining).
- `findSourceMap` reads file source maps on demand when source map support is enabled without rewriting `Error.prepareStackTrace`; CJS `require.extensions` hooks apply to CommonJS loads only.
- Native `.node` addon loading requires building with `--features napi` or `--features v8-compat` (see [Native addons](#native-addons)).

### `node:test`

- File workers set `NODE_TEST_CONTEXT`. A nested `run({ files })` warns and returns an empty plan to prevent recursive child creation. A skipped test takes precedence over `todo`.
- Use the `node:` prefix. `run({ files })` runs explicit files sequentially in separate processes and returns an object-mode readable. Consume it with `for await` or `resume()`. Check `test:fail` or the final `test:summary` for failures. A failed test file need not change the calling process's exit code.
- Tests and suites run in declaration order. The context includes hooks, nested tests, `assert`, `plan`, `waitFor`, `signal`, `runOnly` and function/method mocks. Tests can compare existing snapshot files. Snapshot updates, mock timers, Node reporters and watch mode are outside this implementation.
- Without a file list, Lexe's `await run()` returns the current in-process plan summary. Use `lexe test -d <directory>` for [CLI file discovery](test-runner.md).
- Importing `test` or `it` from `node:test` also registers cases with `lexe test`. The CLI reports a failure when no test files match or a selected file registers no tests. A worker exiting before completion is a file-level failure, even if the child exits with code zero.

### `node:process`

- Exceptions thrown by `queueMicrotask` and deferred filesystem callbacks reach `uncaughtException`. Without a handler the failing isolate exits. In a worker the parent receives the error and exit code, including an override set by the worker's synchronous `exit` listener.
- With redirected stdin and no script argument, or with an explicit `-`, the CLI reads a program from stdin. It uses `[stdin]` for the filename and leaves arguments after `-` in `process.argv`. Pausing a pipe-backed `process.stdin` releases the pending native read so an otherwise idle child can exit while the parent still holds the write end.
- `emitWarning` checks `noDeprecation` and `throwDeprecation` when called. A suppressed deprecation emits no event. A deprecation configured to throw raises the error on the next tick.
- Defining a string key on `process.env` requires a writable, enumerable, configurable data descriptor. A rejected definition leaves the environment unchanged.
- `beforeExit` handlers can schedule more work. Once final exit starts, timers and immediates created or refreshed by `exit` handlers cannot restart the event loop. On Unix, `SIGUSR1` listeners receive the signal name and platform signal number.
- The CLI drains `nextTick` callbacks at host callback boundaries and reports unhandled promise rejections before the next timer turn. Referenced work started in `beforeExit` can cause a later `beforeExit` event. An otherwise idle entry module with an unsettled top-level `await` exits with code 13. The [process tests](../compat/process-lifecycle/check.mjs) check the exit code and absence of a terminating signal for the entry point, a static dependency and an awaited dynamic import, including macOS debug builds.
- For process RSS and live buffer accounting, see [Memory diagnostics](memory-diagnostics.md#process-memory).
- `process.version` (`v24.3.0`) and `process.versions.node` (`24.3.0`) advertise Node 24.3 compatibility while `process.release.name` is `"lexe"` and V8/libuv/OpenSSL-specific keys (`v8`, `uv`, `openssl`) are replaced by Lexe runtime keys (`lexe`, `node`, `sqlite`).

### Native addons

- **N-API** native addon (`.node`) loading is supported when Lexe is built with `--features napi` on a dynamically linked target.
- Linux release binaries come in two flavours. The `-gnu` builds are dynamically linked against glibc (baseline 2.28) and support native addons. The `-musl` builds are fully static and do not load `.node` files, because `dlopen` is unavailable in a static musl binary. npm selects the right one automatically. Packages that ship native addons such as `node-pty` need the `-gnu` build.
- **V8 C++ ABI** addons targeting Node 24 (e.g. `better-sqlite3`) are supported with `--features v8-compat` through a limited QuickJS-backed V8 shim.
- Unix N-API-only builds resolve native imports before running addon initializers. When the V8 symbols are unavailable, `require()` and `process.dlopen()` throw a catchable `ERR_DLOPEN_FAILED`.
