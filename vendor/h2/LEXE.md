# Lexe HTTP/2 transport changes

This copy is based on h2 0.4.21 (upstream ea0a5d529280a74f133f9b2ab7ca689f2e378820,
crates.io checksum b634322c4924093fe6a6e05ecbe5717cd3c6014934455f4ae8e5cf14ba3264a8).
Keep the MIT license and review these changes on each upgrade.

* Retain the HPACK never-indexed bit on decode and preserve pseudo-header
  and repeated field order for raw headers. A Host-only request may omit the
  synthesized authority. Other h2 consumers keep their normal encoding order.
* Keep a single queued response HEADERS frame ahead of a local NO_ERROR
  reset on a peer-initiated stream. Error resets still discard queued frames.
* Include promised server streams in the graceful shutdown check before their
  first response HEADERS, without using a concurrent stream slot early.
* Allow clients to set a separate bound for reserved pushes. Charge a
  concurrent stream slot on the first final response and cancel excess
  promises through the existing reset budget. Other clients retain h2's
  shared limit.
* Accept peer resets and window updates for a promised stream while its
  response HEADERS wait for a concurrency slot. Streams whose PUSH_PROMISE
  has not been sent are still idle. Unlink cancelled responses immediately
  even when the peer keeps the concurrent stream limit at zero.
* Allow a client to skip unused odd stream IDs, without allowing reuse.
* Expose explicit GOAWAY frames with last stream ID, reason and debug data.
* Allow Lexe to queue multiple SETTINGS updates and apply acknowledged
  receive windows in order. The ordinary h2 setters retain their single
  outstanding frame limit. Lexe enforces `maxOutstandingSettings`.
* Support optional HEADERS and DATA padding. Account for the pad length and
  bytes in both flow-control windows, without consuming user data or credit
  already allocated to a different stream.

The integration tests live in tests/unit/http2-client.test.ts. Changes to
framing should also run the flow-control and cancellation cases in the
isolated upstream HTTP/2 suite.
