# HTTP upgrade wire regression

Run `node compat/http-upgrade/check.mjs /path/to/lexe` after building Lexe.
`node compat/http-upgrade/check.mjs node` runs the same fixture against Node.
The fixture uses private ephemeral listeners and a temporary directory; it has
no npm dependencies and never connects to a deployed service.

Checks cover an asynchronous application-written WebSocket handshake, one
response on the wire, an application rejection, CONNECT tunnelling, echoed raw
data, cork/uncork on the accepted Duplex, and an ordinary response followed by a
pipelined upgrade on the same connection. The Rust `io::tests` case separately
covers suppression of Hyper's internal header across fragmented writes/flushes.

The Sonar workload in `compat/memory/sonar-workload.mjs` additionally exercises
real `@hono/node-ws`/`ws` ingestion, exact indexed frame counts and clean WebSocket
close handshakes using an independently built Sonar bundle.
