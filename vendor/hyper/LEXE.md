# Lexe HTTP/1 header spelling

This is hyper 1.9.0 from crates.io, checksum
`6299f016b246a94207e63da54dbe807655bf9e00044f73ded42c3ac5305fbcca`. Keep the upstream MIT
license and check the patch on each upgrade.

The only change is `ext::append_header_case` in `src/ext/mod.rs`. Fetch
uses it to supply the spelling of a field name to the existing HTTP/1
encoder. The private case map is never exposed. The helper validates the
token and derives its key from the same bytes, so callers cannot substitute
a different name or inject an invalid field. HTTP/2 ignores this extension.
