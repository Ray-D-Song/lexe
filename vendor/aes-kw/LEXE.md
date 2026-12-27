Based on RustCrypto aes-kw 0.3.0, as pinned in the original Cargo.lock
(40e4645e6ea320665abf87e13821f9a37ab204b34bcb18e34e7d1dcf2366516e).

Lexe's classic cipher interface accepts an explicit eight-byte KW initial
value or four-byte KWP prefix. The local `with_iv` constructor supplies that
same value to both wrap and integrity verification. The default constructors
used by WebCrypto retain the upstream values. The AES, length, padding and
integrity checks are unchanged.
