# Lexe certificate format support

This copy comes from the crates.io release of rustls-webpki 0.103.13 (SHA-256
`61c429a8649f110dddef65e2a5ad240f747e85f7758a6bccc7e5777bd33f756e`).
See LICENSE for upstream terms.

The change in `src/cert.rs` and `src/end_entity.rs` allows **leaf** certificates
with the original X.509 v1 layout. In that layout the optional version field is
absent, the serial number is the first field, and extensions are forbidden.
Intermediates still require v3. Path construction, validity, name constraints,
signature algorithms and signature checks use the upstream implementation.
Keep these two edits isolated when updating the dependency.

The JS runtime handles the Node identity callback separately. Direct fetch
uses the normal SAN check, with an exact DNS common-name match for v1 leaves
issued directly by a user-provided, unconstrained root.

A separate `verify_pinned_root` entry point authenticates a self-signed
identity only when the application configured the entire, identical DER
certificate. It validates the issuer role, validity, EKU and self-signature
with the configured provider. It refuses name constraints, KU and CRL
distribution points. It does not participate in delegated path building.
Lexe keeps default and extra roots out of the peer pin set and independently
checks the TLS signature and peer name.

The CRL decoder accepts original X.509 v1 lists with an absent version
and no extension block. Lexe rejects extensions in v1 revoked entries,
future issuance and missing nextUpdate. Revocation uses the provider's
issuer, signature, expiry and serial checks for both formats.
