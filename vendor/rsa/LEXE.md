# RSA-PSS interoperability

RustCrypto rsa 0.10.0-rc.18 from crates.io has SHA-256
`30b2aa4ba0d89f73d1e332df05be0eeab8840351c36ca5654341dfdb57bb3caf`.
Development targets and dependencies are omitted. Both original licenses
are included.

The local patch allows the key's declared MGF1 digest to be passed to the
existing PSS encoder and verifier. The default remains the message digest.
The provider still handles randomness, encoding, signing, verification
and MGF1. Lexe checks the key's message digest and minimum salt length
before calling the provider. This patch can be dropped when the upstream
PSS API supports a separate MGF1 digest.
