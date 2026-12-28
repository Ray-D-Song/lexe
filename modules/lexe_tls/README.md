# lexe_tls

Node.js `tls` / `node:tls` compatibility module and shared TLS configuration for HTTP/HTTPS/Fetch.

## Node module (`tls`)

- `connect()` and `TLSSocket` support TLS 1.2 and 1.3. Pass a connected `net.Socket` as `socket` for STARTTLS. When `write()` returns `false`, wait for `drain` before resuming.
- `createSecureContext()` returns a `SecureContext`. Its `context` property holds the credential handle. Applications can reuse the wrapper with `connect({ secureContext })`, `server.addContext()`, `server.setSecureContext()` and `SNICallback`.
- `createServer()` supports asynchronous SNI selection, ALPN callbacks, client certificates and session resumption. The default `tls-ring` build supports PFX, CRLs and OCSP stapling. Alternative builds use `tls-aws-lc`, `tls-graviola` or `tls-openssl`.

See [TLS behavior and backend limits](../../docs/compatibility.md#nodetls) for trust checks, cipher configuration and unsupported options.

### Internal HTTP/Fetch API

`build_client_config(BuildClientConfigOptions)`, `TLS_CONFIG`, and root-store helpers remain available for `lexe_http` and Fetch without going through the JS module.
