# Node 24 safety audit

The [five boundaries and exit criteria](README.md) were frozen at Lexe `e5a8ef9739762c6570c9bd58affa39438586165d`. The reference was Node v24.3.0, seed 12345, on each target. The [six inventories](../scope.json) still contain 100,265 distinct observations. The [18 upstream files](upstream.txt) extend the [415 required IDs](../stability/README.md) to 433 on Linux. The macOS gate excludes four Linux pressure cases. The [180 safety probes](scope.mjs) and two filesystem comparisons have separate denominators.

## Results on 26 December 2026

Both arm64 builds met the frozen criteria. All 14 groups passed, with no confirmed P0 remaining in scope. The same driver also ran on the archived Linux build. Each column gives the number of passing probes. The earlier run with one variable result is described below.

| Boundary | Probes | Archived Linux | Final Linux | Final macOS |
| --- | ---: | ---: | ---: | ---: |
| Files | 48 | 22 | 48 | 48 |
| Transport | 75 | 34 | 75 | 75 |
| Process | 9 | 4 | 9 | 9 |
| Isolation | 21 | 17 | 21 | 21 |
| Data | 27 | 9 | 27 | 27 |
| Total | 180 | 86 | 180 | 180 |

The previous upstream results for the 14 groups comprised 12 failures and six timeouts. All 18 passed on both targets. The Linux gate also passed the four isolated pressure files.

| Required checks | Linux GNU | macOS |
| --- | ---: | ---: |
| Original and additional IDs | 433 / 433 | 429 / 429 |
| File argument effects | 225 / 225 | 225 / 225 |
| Path, timestamp and stream effects | 265 / 265 | 265 / 265 |
| Process lifecycle | 51 / 51 | 51 / 51 |

A separate reader verified the binary hashes, inventory IDs, raw exits and expected payloads without using the report classifier. In two early-upload controls on Linux and three on macOS, Node delivered the bytes but omitted local `finish`. The [probe](../safety.mjs) requires Lexe to emit `finish` as well as deliver the entire body. These observations remain in the raw controls.

### Linux discovery

Each row counts invocations or registrations. A P1 count does not measure the number of root causes. Review includes unavailable prerequisites, unsupported flags, reference failures and skipped observations.

| Inventory | Records | Pass | P0 | P1 | P2 | Review |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Node upstream | 4,160 | 1,553 | 0 | 1,385 | 283 | 939 |
| WPT | 215 | 104 | 0 | 39 | 0 | 72 |
| Test262 | 95,448 | 82,203 | 0 | 1,760 | 137 | 11,348 |
| Public behavior | 311 | 285 | 0 | 0 | 18 | 8 |
| API surface | 59 | 9 | 0 | 0 | 50 | 0 |
| Peer roles | 72 | 72 | 0 | 0 | 0 | 0 |
| Total | 100,265 | 84,226 | 0 | 3,184 | 488 | 12,367 |
| Previous report | 100,265 | 84,079 | 0 | 3,338 | 483 | 12,365 |

All 84,079 previous passes stayed passing. Another 147 upstream files passed, comprising 120 former failures and 27 former timeouts. Of those, 146 were P1 and one was P2.

Ten records changed priority without passing. Seven moved from P1 to P2, mostly for error text or callback counts. The JSON module count mismatch and a DNS lookup failure moved from P1 to review. One P2 moved to P1 when an encrypted key export test reached a pre-existing PKCS#8 restriction. Of the remaining non-passing status changes, 20 deadlines became failures and two failures reached the deadline. The [review below](#review-of-possible-misses) retains both outcomes.

The previous P0 column uses the original scanner. Re-examining the raw streams with the new rules recovered two hidden native failures on that build. The separate probes and process tests also exposed problems that had no direct counterpart in the original inventory.

## Fourteen groups from the original triage

The IDs below map the original findings to [the frozen Node files](upstream.txt) in file order. A single implementation can affect multiple groups.

| Group | Triage IDs | Verified behavior |
| --- | --- | --- |
| `fs.proxy-options` | U0502 | Arrays and nested proxies cannot turn invalid options into a read, deletion or cursor advance. FileHandle overloads keep Node's own rules. |
| `fs.stream-retry` | U0543 | Scalar and vector writes retry only the unwritten suffix. Byte counts agree with disk. Six consecutive stalls and permanent errors fail explicitly. |
| `h2.upload` | U0769, U0840 | A response EOF leaves an active upload alive across the flow-control window. |
| `h2.flush` | U0816 | A graceful close after the last write drains the complete response. A rejected upload releases its writer without discarding buffered response data. |
| `net.write-encoding` | U0959 | Receivers see the requested encoding on both write and end, including binary views. |
| `http.writable` | U0657, U0750 | Both HTTP/1 pipe directions deliver the body from a legacy source, including an empty write before the payload. |
| `http.legacy-options` | U0742, U0743, U0746 | A parsed URL and its spread copy preserve method, path, query, authorization and custom headers. |
| `worker.init` | U1437 | Worker initialization failures reach the parent with a code. Cold built-in loads survive a failed current-directory lookup. |
| `worker.fds` | U1467 | The default and explicit tracking modes release worker-owned descriptors before exit. Opt-out leaves them usable by the caller. |
| `tls.partial` | U1224 | An explicit intermediate alone can end the chain only with partial trust enabled. Root and hostname controls are independent. |
| `vm.deadline` | U1374 | A timed-out evaluation with `microtaskMode: "afterEvaluate"` leaves no late marker. A later valid evaluation still runs. |
| `crypto.hash-encoding` | U0342 | Encoded Hash and HMAC inputs agree with their byte equivalents. |
| `crypto.rsa-encoding` | U0386 | RSA inputs round-trip through binary, hex and base64. The legacy DSA fixture works in both signature formats. |
| `webcrypto.snapshot` | U1390 | Digest, sign and verify take a snapshot of the supplied view, including offset signature views. Immediate buffer reuse cannot change the result. |

## What the old scanner missed

A raw assertion, a parent process exit or an HTTP status could hide a more serious result.

- The archived Linux build returned two `SIGTRAP` signals at descriptor limits 32 and 48. In the upstream worker test the shell reported the child trap on stdout and the parent timed out. The old classification retained only the timeout. The new runner scans both output streams before clipping, including file-backed output, and preserves the strongest result across attempts.
- A second shell diagnostic, `File size limit exceeded`, masked a child `SIGXFSZ` in `test-fs-write-sigxfsz.js`. The archived CLI died on sync and async writes. The archived stream could report success with a truncated file. The [external lifecycle test](../../process-lifecycle/check.mjs) sets the limit only in the child. It compares the actual prefix on disk, error and process survival for nine overloads with a local Node control. The same shell limit allows 512 bytes on Linux and 1,024 on macOS.
- Replaying the final driver against that build produced 86 passes, 92 differences and two signals. All 18 upstream targets also failed their original controls. The first probe run had 85 passes. The one variable result was the 65,535-byte plain HTTP/2 response followed by close. Both readings are retained here.
- The original macOS build differed on 161 of 265 [path and stream comparisons](paths.cjs). In 11 cases both reported success with different disk state. In 30 Lexe reported success where Node rejected the operation and in 57 the reverse happened, with different disk state in both sets. The other 63 differences involved the reported result or stream state. Each child had its own fixtures, with a separate file at the percent-encoded spelling of the target.
- The [raw review](review.mjs) selected 397 historical observations, including 207 deadlines and five job diagnostics. Reclassification produced two P0 native diagnostics, 368 P1, two P2 and 25 review records. These leads overlap the upstream targets and must not be added to the count of independent failing probes.

An old pass could also lack the output needed for retrospective classification. The original Linux report marked `test-fs-stat-bigint.js` and `test-http-outgoing-destroy.js` as passes. Both failed as soon as uncaught job exceptions reached the host. Running the new scanner on the archived macOS binary reproduced both exceptions with exit code 0. It now records the diagnostic before discarding output from a successful process. The fixes cover assignment before and after the first read of a file timestamp and callbacks for writes to destroyed HTTP/1 messages.

## Review of possible misses

The [raw review](review.mjs) selected 280 distinct upstream records, comprising 255 P1, two P2 and 23 review records. The flags below overlap. None of the required cases had a flag. There were no new native or uncaught job diagnostics.

| Evidence | Count | Disposition |
| --- | ---: | --- |
| Deadline | 162 | 157 deadlines and five cases also requiring unsupported flags. The runner sent the kill signal at the time limit. These outcomes remain non-passing. |
| Unexpected success or callback | 61 | Includes missing argument checks, differences in stream events and errors delivered to a Node `mustNotCall` listener. For example the SNI test observed a certificate version rejection. The peer checks separately verified rejection of an unrelated issuer and the wrong hostname. |
| File operations | 32 | Missing internal hooks and FileHandle methods, symlink copy rejection, warnings, event order, options and error details. The two flush checks observe a JS spy. Lexe calls Rust `sync_all` directly. The write-crash fixture reported a different `EBADF` message and no crash. |
| Trust or isolation | 18 | CA enumeration, peer metadata, unsupported VM module flags, structured clone and GC requirements. The independent identity, timeout and post-exit checks passed. |
| Large numeric difference | 7 | Four stream high-water marks, two local ports and one HTTP timeout option. None was a payload length. |
| Byte assertion | 4 | Buffer inspection text, child-process skip output, a response to malformed HTTP input and pause/read scheduling. See the independent [payload checks](#interpreting-a-payload-mismatch). |

Of 397 historical leads, 95 now pass, 279 still have a flag and 23 now stop for another reason. The one additional lead was `test-crypto-dh.js`, which alternated between a failed assertion and the 15-second deadline across builds. The current result is a timeout. `test-esm-json.mjs` changed from a failure to a count mismatch. Both processes exited successfully, but only three of five tests ran in Lexe.

Most deadlines were in HTTP, HTTP/2, TLS and cluster tests. In an earlier diagnostic run, 106 of 107 selected cases reached a shorter observation deadline. A separate event log captured progress in 54 cases. Late callbacks after exit, permanently stalled pipes and dropped bodies reproduced outside those fixtures were fixed and added to the process tests. Pending worker top-level await, re-referencing a worker from `beforeExit` and missing watch notifications remain open compatibility issues.

Two deadline checks deserve separate interpretation.

- `test-fs-read-stream-pos.js` can wait 90 seconds for a write after a short read. The trace recorded repeated opens, reads and closes. An independent test appended data at the first short read, varying the read size, start and tail length. In 27 cases per host and runtime one stream returned the entire suffix with the correct cursor, `bytesRead` and file contents.
- The HTTP/2 session lifetime fixture requests `--expose-gc`. A separate check kept 208 stream and session objects reachable during 52 connections per host and runtime, using cleartext and TLS with normal completion and client destruction. All sessions closed and the descriptor count held steady. This check does not establish when finalizers run.

## How the gate caught additional failures

An intermediate Linux build passed the 415 original IDs, all 18 additional upstream IDs and all 180 probes. The full scan still blocked it on the nested `SIGXFSZ` diagnostic. Three external process checks failed on the same build. One observed the file limit signal, another timed out after a client disconnected before receiving any HTTP/1 response, and the third timed out when an `execFile` callback threw. These observations were retained separately from the final run.

A later Linux build had zero classified P0 records and passed both file matrices. It still failed three independent lifecycle checks. The table covers those failures and related regressions.

| Additional path | What the external observer checks |
| --- | --- |
| Worker exit | An outstanding DNS query had been recorded as a timeout. A loopback peer confirmed that the query had started. The worker called `process.exit()`, then its callback wrote a file and sent a message. The regression checks nine entry paths including nested workers, ports and broadcast queues. Only the synchronous exit listener may write or send. |
| Deferred exceptions | A callback threw, yet the job runner logged the exception, ran a later write and returned zero. The external parent checks the exception, file contents, worker and host exit codes, listener overrides and recovery with a handler. |
| TCP resets | `test-net-socket-reset-send.js` changed from pass to an intermittent `ENOTCONN`. An independent Node client reset an accepted socket while its connection listener was running. The previous Linux and macOS hosts exited with errors 107 and 22 respectively. HTTP could omit the close entirely. The new check requires the correct ports, one socket error and one close for TCP and both HTTP/1 parsers. |
| File and child process output | A short write under a hard file size limit reports `EFBIG`. Large paused pipes drain before `close`. A 128 KiB pull read cannot overflow the queue or lose a tail. A child callback error reaches the parent's exception handler or produces exit 1. |
| CLI and stdin | Redirected input runs exactly once with or without `-`. Pausing stdin allows exit with an open pipe. An independent macOS pseudo-terminal also checked editing and deleting a multibyte character. |
| HTTP/1 disconnect | Dropping a pending request releases the event loop's in-flight count. A disconnect before a response or during a 16 MiB response closes both server and response. A dropped body no longer loses the response's `close` event. |
| Concurrent directory changes | The old macOS build returned `ENOENT` in 57 of 120 synchronous and 64 of 120 asynchronous calls while another process renamed a file. The final builds and Node completed both sets on each host without a lost stable file or a lookup error. A Rust regression renames the directory immediately after reading an entry. |
| DNS cancellation | The archived Linux binary misordered two of 24 batches. In the same independent loopback test, Node and the final build returned all 408 callbacks once, in order, with the original hostname and `ECANCELLED`. The unit test also cancels a reverse query immediately and reuses the resolver. |

### Transport and TLS

The [process suite](../../process-lifecycle/check.mjs) observes application events and external effects. The [HTTP/2 client tests](../../../tests/unit/http2-client.test.ts) cover both directions of a stream, including delayed readers. These cases also run when the 180 probes pass.

| Path | Evidence and regression |
| --- | --- |
| Server checks of client certificates | The default server reported a verified peer without requesting a certificate. The OpenSSL backend also returned the issuer in place of the leaf. Eight client identity checks now cover default, optional and mandatory authentication, presence of the certificate, its subject, the trust anchor and application data. |
| HTTP/1 proxy | A write to a closed downstream paused the upstream indefinitely. One driver had printed a timeout while returning zero. In extended trials 12 of 36 macOS and four of 28 Linux processes still needed termination after 9.3 seconds. Two new checks cover a destination already closed and one closing between chunks while another destination is blocked. Each final build completed 44 independent trials in at most 44 ms. The destination closed before piping in 18 macOS and nine Linux trials. |
| HTTP/2 response shutdown | Closing the listener just after `end(data)` could deliver only 65,535 of 139,837 bytes over cleartext or TLS. `h2` 0.4.21 fixes the direction of the GOAWAY stream cutoff. The regression checks two concurrent responses and the close callback. |
| Session order | The server received the entire POST but the session closed before its stream in all 36 macOS trials. The test varies when the sender finishes relative to the response and observes both close events and remote EOF. |
| Blocked writes | A dropped buffer counted as a successful write. A 2 MiB transfer in either direction now distinguishes normal completion, cancellation and an internal stream error. Interrupted writes have no `finish`. Pending callbacks receive `ECANCELED` and internal errors also report `ERR_HTTP2_STREAM_ERROR`. |
| Reset precedence | Session cleanup replaced `NO_ERROR` with `CANCEL` three times in 4,096 optimized trials and never in 4,096 debug trials. A test now coalesces the response, reset and failing GOAWAY. Draining up to two connection windows for at most 100 ms after rejecting an upload also eliminated 24 connection errors in 6,144 trials. |
| Reset after EOF | For an active upload the client tracks complete HEADERS and DATA frames. `CANCEL` after a complete response preserves `end` and the reset code. An earlier cancellation or three bytes of a declared six cannot produce a successful read. A Rust test covers split and interleaved frames. |
| Late POST reader | Early close lost access to 37 or 8,191 buffered response bytes. Eight of 72 macOS and seven of 72 Linux data-listener cases failed, plus two of 12 iterators per host. The regression checks the full response, the cancelled upload and `end` before `close`. |

### Failures found by comparing former passes

- `test-http2-many-writes-and-destroy.js` sent 4,000 six-byte writes without receiving the first echo. The peer reported excessive load with one DATA frame per write. Initial batching also broke `test-http2-backpressure.js`. The first five bytes must arrive separately and the next 40 must exceed the 20-byte high-water mark. Lexe now sends the first write immediately and batches later small writes from the same turn. The process test checks all 24,000 bytes plus a four-byte tail and the callback order in both directions.
- `test-http2-client-jsstream-destroy.js` intermittently reported `read ECONNRESET` after local TLS socket destruction, including once in 90 archived Linux trials. A reset inside a data callback reproduced the spurious error in 12 of 16 macOS and 13 of 16 Linux runs. The reader now prioritizes a pending local destroy. The peer-only case still delivers one error.

All 128 selected former passes, including 102 HTTP/2 files, passed on Linux. The custom TLS transport test also passed in 90 Linux and 48 macOS trials. The controlled local destroy test recorded one clean close per trial across 24 trials per host.

### Slow file writes after an early HTTP/2 response

A separate driver piped a 139,837-byte file into a POST and the server piped the request into another file. The server sent a response immediately. The client reported `finish`, `close` and reset code zero. In 49 of 96 Lexe-to-Lexe transfers and one of 16 transfers with a Node client, the server file was incomplete. All 16 controls with an in-memory consumer passed.

The server closed its session while the file writer was paused. In one trace, the writer had accepted 65,536 bytes, another 65,536 bytes were in the readable queue and the last 8,765 bytes were still in the transport. Session teardown cancelled the stream before the last frames reached JavaScript. A normal session close now waits for active request readers. Explicit destruction still releases blocked reads.

The [process regression](../../process-lifecycle/check.mjs) covers a blocked writer, a body already buffered in JavaScript and a reader paused before attaching the destination. It checks disk contents, completion and the order of request `end`, stream `close` and session `close`. The preceding candidate emitted `close` with code 8 and no `end` in the first case.

On the final Linux build the same 128 transfers all matched. Another 24 TLS transfers of 139,837 bytes and 24 cleartext transfers of 524,301 bytes also matched. The file checks required the destination's `finish` event and compared every byte. On macOS both Node and Lexe completed 16 controlled slow reads apiece with the complete body and the expected close order.

### Worker descriptors after exit

The file ownership probes passed even when every normally exiting worker retained two internal descriptors. On Linux these were an event poller and its wakeup descriptor. With a limit of 64 and only one worker running at a time, Node completed all 40 requests and Lexe reported `ERR_WORKER_INIT_FAILED` before finishing. The same growth occurred on macOS.

The JavaScript handle kept the last receiver wakeup alive through the worker mailbox. The registry and event pump now own the mailbox. The [regression](../../process-lifecycle/check.mjs) keeps all eight JavaScript objects alive and compares the process descriptor count after each batch of four workers. The old count went from 18 to 26 on macOS. This check also covers a process where the application never opens a file in the worker.

On each final platform, 64 sequential workers completed with a 64-descriptor limit. Lexe used ten descriptors throughout. A separate check opened a file twice per worker in 54 trials per runtime, covering sync and callback opens, three tracking modes, normal exit, explicit exit and termination. Each runtime reused only two descriptor numbers. The parent could still read its own file in every trial. A further 14 scenarios, including nested workers, transferred ports, network I/O and exceptions, showed no growth after warm-up.

## Independent checks

The following are separate experiments. Their counts overlap the frozen cases.

- A separate driver on Linux checked 28 HTTP/2 peer and size combinations and 40 more transfers, split between 200,000-byte TLS downloads followed by close and 139,837-byte cleartext uploads. All payloads matched. It also checked 15 TCP writes, five HTTP requests, three HTTP/2 encodings, two streamed archives, a 100-continue exchange and 36 certificate chain decisions across TLS, HTTPS and HTTP/2.
- On each host, 80 immediate, 72 data-listener and 12 delayed-iterator HTTP/2 rejection cases delivered the expected response and ended before close. None of the Lexe clients needed forced cleanup. In the Linux Node comparison 20 data-listener cases and four delayed reads needed explicit teardown after receiving the expected payload. A deliberately short declared response produced a stream error.
- Each host matched the independent Node results for 24 additional option and descriptor checks and 96 encoding, pipe, split-character, pull-read and stdin checks. The parent compared the bytes at the reader and the filesystem state after the child exited.
- On each host a separate driver exercised 12 file status shapes, four Node/Lexe HTTP/1 late-write pairings, 36 HTTP/2 uploads, six reset and GOAWAY combinations and 30 GET and POST cases with different reset codes, lengths and end flags. In another 96 Lexe runs per host the rejected POST ended before `aborted`, stream close and session close. Lexe completed the frame cases without forced shutdown. The Node control needed teardown on four POST cases per host.
- A second parent on each platform checked three outstanding DNS operations, 24 nested port reuses, 48 queued dispatches during exit, nine thrown callbacks, 15 explicit terminations and 24 TCP or HTTP resets for each runtime. It checked the external effects after exit, including files, messages and socket events.
- Under a 128-descriptor limit, eight Linux hosts and 24 macOS hosts each accounted for 256 worker starts through messages or recoverable errors. Separate 32, 48 and 128 descriptor tests used 12 Linux and 24 macOS hosts. A cold load of 12 built-ins after descriptor exhaustion completed on both platforms.
- Each host ran 32 HTTP/2 shutdown cases over cleartext and TLS, with 2 or 139,837 bytes, with and without a declared length, and four combinations of stream, listener and session close. In another 28 runs per host, Node and Lexe completed or interrupted 2 MiB uploads and downloads. A dropped TCP connection without a reset led to different close codes (0 or 8 in Node, 2 or 8 in Lexe). No interrupted write emitted `finish`.
- Per host the TLS driver checked 12 direct connections and 24 HTTPS and HTTP/2 handoffs across the two runtimes. Required client authentication rejected a missing or untrusted certificate. Lexe's secure HTTP/2 server does not expose the same peer metadata through `session.socket`. The trust tests use the same v3 client certificate with a valid root and an unrelated issuer so that a certificate format failure cannot stand in for an issuer check.
- The macOS release also passed the HTTP upgrade checks, all four Node/Lexe CONNECT pairings and the 69-case passing upstream manifest. The API checker found no failures or stale entries across 53 modules and 58 globals.
- On macOS, 3,960 JS tests passed, nine were skipped and two additional browser-platform checks passed. The scanner passed 34 tests. Rust passed 407 library tests across 30 crates and the CLI test. A separate debug build with the OpenSSL transport passed nine focused process checks covering client identity, HTTP/2 shutdown, small and blocked writes, delayed uploads, HTTP/1 pipes, socket resets and worker descriptor cleanup. The default debug build passed all 51 process tests under the Node 22.18 driver used by CI.

### Interpreting a payload mismatch

In `test-http-chunk-problem.js`, a subprocess printed a missing-crypto skip message in place of the expected digest. The upstream record remains a failure. An independent check used a file, a `cat` subprocess, a chunked HTTP response, client stdout and another process reading stdin. The parent and final reader compared every byte to the file. Each host ran four combinations of Node and Lexe with 10,485,760 zero bytes and 10,485,779 patterned bytes.

Closing the server immediately after queuing the response truncated some transfers even in the Node-only control. With the upstream order, closing the server after the receiver finished, all 16 transfers matched. A separate peer deliberately ended a fixed-length response early and omitted the last chunk of a chunked response. Both clients on both hosts emitted `aborted`, `ECONNRESET` and `close`, with `complete` false. Valid fixed, chunked and close-delimited responses emitted `end` and `close` with `complete` true.

### Remaining differences in independent controls

- The archived `test-fs-watchfile.js` stopped at an argument validation error. It now reaches a wait for the initial missing-file notification. An independent client on each platform recorded zero links for both stat objects in Node and no initial callback in Lexe. When a timer created the file, both received the transition from zero to one link, read the correct content and exited after `unwatchFile()`. The upstream test creates the file in the missing callback and still times out.
- `fs.createWriteStream()` with empty flags or the encoding `buffer` rejected the operation in both runtimes. In the Linux comparison the Node process could truncate the target before the error. Lexe left the original bytes in place. A manual `close()` after `end()` with `autoClose: false` also emitted an extra `close` in Lexe. Both wrote the same three bytes.
- `FileHandle.readLines()` and `FileHandle.readableWebStream()` are missing. `stream/promises.finished()` on a closed Web `ReadableStream` and `net.Server.listen({ port: "0" })` raised type errors in Lexe.
- Both runtimes reported `ETIMEDOUT` and `SIGTERM` for a shell command with a 50 ms timeout on Linux. Lexe waited about 457 ms for the inherited output pipes to close. Direct execution returned in about 54 ms.
- A conflicting global declaration in `vm.Script` produced a syntax error at construction in Lexe and at execution in Node. Re-entering a context after a timed-out `SourceTextModule` evaluation could run an earlier queued job in Node. Lexe discards that work. See [the VM and worker limitations](../../../docs/compatibility.md) for the cases outside the frozen checks.
- Some event sequences, experimental warnings, test runner output and the amount of buffered request data at the moment of a rejection differ. The comparisons above separately check the bytes delivered at the peer and the final completion state.

### Interruptions and nondeterministic outcomes

- Three preliminary runs stopped during the upstream lane after independent checks found server authentication, delayed reader or worker descriptor failures. Another completed upstream and WPT and stopped during Test262 after two HTTP/2 regressions. No partial inventory contributes to the final counts.
- Sleep interrupted a preliminary macOS run, including a process check that elapsed almost 698 seconds. Several process group cleanups returned `EPERM` and stopped entire lanes. The runner now records a failed cleanup as a failed observation. That build's directory race was reproduced separately and fixed. Four Test262 observations on the intermediate Linux build timed out during the interrupted run, three in Node.
- A macOS JS unit run on an intermediate binary stopped with a worker socket reset (`read ECONNRESET`). It did not name the worker. Two diagnostic batches covering the active network-related suites ran 220 and 370 test invocations without reproducing the reset. The standalone unit suite on the same binary passed 3,954 tests with nine skipped. The reset remains unattributed.
- A later macOS run exposed an incorrect expectation that a fractional file timestamp always rounds down. The Node control rounded a value with a fractional part of 0.8701171875 up. The corrected test checks exact rounded dates on both sides of the half-millisecond boundary and assignments before and after the first access.

## Reproduction

Use the [six-lane command](../README.md#run-the-frozen-scope) with the pinned WPT and Test262 trees, `JOBS=5`, seed 12345 and a fresh output directory. The main upstream lane used 15 seconds per case on both Linux builds. The separate safety probes used four jobs and 7 seconds on the archived build, three jobs and 15 seconds on Linux, and three jobs and 8.5 seconds on macOS. None of the 94 archived probe differences or signals were deadlines.

The Linux GNU release used the default Lexe features, `cargo zigbuild` for `aarch64-unknown-linux-gnu.2.28`, a size-optimized standard library and immediate abort on panic. The macOS binary used `cargo build --locked --release -p lexe`. Both report v0.1.19. The SHA-256 values identify the tested builds.

- Archived Linux `144500f7906cc49246a7dde823024151cdec4a09a1eea107d92a9a0fc439fde8`
- Final Linux `de8d54499c116b08dcd4a2bdcaf145ab97a7e1d49e469b9995d3667be3594498`
- Final macOS `8cbd7d063b21cf5d0ab22375f53263d13d4090144a79efbf4c226c1a65c4f14f`
