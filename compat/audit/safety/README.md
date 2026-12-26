# P0 acceptance for Node 24

Frozen before changing the runtime at `e5a8ef9739762c6570c9bd58affa39438586165d`. Use the same Node 24.3.0, seed 12345, revisions and six discovery inventories as [the stability gate](../stability/README.md). The additional [contracts](scope.mjs) and [18 upstream files](upstream.txt) cover the 14 triage groups and adjacent paths that share an implementation. Keep these IDs and their Node controls fixed. Treat a confirmed safety failure anywhere in discovery as blocking.

| Boundary | Required paths and observations |
| --- | --- |
| Files | Existing 225 side-effect controls plus read, removal and directory removal options across overloads, proxied arrays, short writes, stalled writes and recoverable and permanent errors. Check the cursor, visible buffer, bytes acknowledged, on-disk content and directory entries from a fresh fixture. |
| Transport | Existing 72 peer roles plus actual TCP bytes, both HTTP/1 pipe directions, request metadata, HTTP/2 half-close, flow control, explicit graceful close and string encodings. Compare content at an independent Node peer, including 65,535/65,536/65,537 bytes and larger multi-frame bodies. A success event or status alone does not establish completion. |
| Process | Check native signals and panic diagnostics including nested failures, even when the parent times out. Constrain descriptors only in a disposable worker host. Check recoverable initialization, progress and descriptor ownership on exit, including opt-out. Retain all four pressure controls. |
| Isolation | Retain VM, structured clone, cancellation, port and worker controls. Check post-timeout effects in fresh and reused VM contexts. Exercise certificate chain and hostname verification on loopback with independent root and intermediate anchors. |
| Data | Check encoded inputs against raw bytes, standard public API round trips and immediate reuse of asynchronous input and signature views. Keep stable-input controls and nonzero offsets. |

## Exit criteria

- Run the safety matrix on the archived build first. Demonstrate detection of each prior failure family against a passing Node control. Preserve first observations, including timeouts. Recheck with a separate driver or upstream fixture after fixes.
- No confirmed P0, open high-risk signal or missing required path. Missing control, incomplete output, unexpected signal, timeout and inconsistent result cannot pass. Account for high-risk evidence across historical P1, P2 and review records and all fresh runs. Attribute resource limits, fixture issues and intentional termination with separate evidence.
- Preserve the earlier gate, regressions, unit tests and [selection digests](../scope.json). Run all six inventories on the final Linux arm64 GNU build. Compare against the same-platform reference and check native macOS controls separately. Report out-of-scope API differences and blocked cases separately. Never relax required probes to clear the gate.
