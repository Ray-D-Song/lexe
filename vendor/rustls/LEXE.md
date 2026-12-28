# Rustls integration

The source is rustls 0.23.40 from crates.io, SHA-256
`ef86cd5876211988985292b91c96a8f2d298df24e75989a43a3c73f2d4d8168b`.
Examples, benchmarks and development dependencies are omitted.
The original licenses are included.

Lexe needs the actual local and peer Finished messages on the public
TLSSocket API. CommonState keeps their verify data after generation or
successful verification. It exposes those bytes only on completed
handshakes. This does not alter the transcript or verification rules.

Accepted exposes the legacy session ID and certificate status request
already parsed from ClientHello for asynchronous server callbacks.
ClientConfig can select whether to send a status request. The default is
unchanged. An optional per-connection observer receives status bytes after
the certificate and handshake signature checks. This lets applications
cancel the connection before sending Finished. The observer makes no
assertion about the validity of the stapled response.

The record decoder checks length on a complete header before content type
and version. Oversized TLS records send a record_overflow fatal alert,
including when the same header contains other invalid fields. The maximum
record size and the accepted content types and versions remain unchanged.

An optional ServerConfig signing scheme allowlist narrows ClientHello
before certificate selection. An empty intersection fails the handshake.
ServerConnection exposes the shared list for TLSSocket.getSharedSigalgs().

The ClientHello decoder and stored session decoder use the SNI-specific
parser in the local pki-types crate for internal service routing names.

The optional `ServerConfig.session_timeout` limits the age of TLS 1.2 and
TLS 1.3 sessions, including resumption via tickets. The server checks the
recorded creation time against its clock and caps advertised lifetimes at
the smaller of the configured and provider limits. The default `None` keeps
upstream behavior. Lexe supplies its server timeout in seconds.

A ClientHello without `supported_versions` that predates TLS 1.2 fails
with the protocol-version alert before the signature extension check.
This also applies to the lazy acceptor. Supported versions are unchanged.
