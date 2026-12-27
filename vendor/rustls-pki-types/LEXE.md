# SNI service names

This is rustls-pki-types 1.14.0 from crates.io, SHA-256
`be040f8b0a225e40375822a563fa9524378b9d63112f53e19ffff34df5d33fdd`.
The licenses and package metadata are included.

Only the opt-in SNI constructor in `src/server_name.rs` accepts a final
numeric service label after an unambiguous textual name. Names made of
numeric address components (including hex) are excluded. The normal
DnsName and ServerName parsers, address parsing, certificate verification
and name constraints remain unchanged.
