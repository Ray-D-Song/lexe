use rquickjs::Result;
use std::sync::OnceLock;

static TLS_DEFAULTS: OnceLock<(String, Option<String>)> = OnceLock::new();

pub fn configure_ciphers(core: String, selected: Option<String>) {
    let _ = TLS_DEFAULTS.set((core, selected));
}

pub fn core_ciphers() -> &'static str {
    TLS_DEFAULTS
        .get()
        .map(|(core, _)| core.as_str())
        .unwrap_or(DEFAULT_CIPHER_LIST)
}

pub fn selected_ciphers() -> Option<&'static str> {
    TLS_DEFAULTS.get().and_then(|(_, custom)| custom.as_deref())
}

const DEFAULT_CIPHER_LIST: &str = "TLS_AES_256_GCM_SHA384:TLS_CHACHA20_POLY1305_SHA256:TLS_AES_128_GCM_SHA256:ECDHE-RSA-AES128-GCM-SHA256:ECDHE-ECDSA-AES128-GCM-SHA256:ECDHE-RSA-AES256-GCM-SHA384:ECDHE-ECDSA-AES256-GCM-SHA384:DHE-RSA-AES128-GCM-SHA256:ECDHE-RSA-AES128-SHA256:DHE-RSA-AES128-SHA256:ECDHE-RSA-AES256-SHA384:DHE-RSA-AES256-SHA384:ECDHE-RSA-AES256-SHA256:DHE-RSA-AES256-SHA256:HIGH:!aNULL:!eNULL:!EXPORT:!DES:!RC4:!MD5:!PSK:!SRP:!CAMELLIA";

const CRYPTO_I32_CONSTANTS: &[(&str, i32)] = &[
    ("ENGINE_METHOD_RSA", 1),
    ("ENGINE_METHOD_DSA", 2),
    ("ENGINE_METHOD_DH", 4),
    ("ENGINE_METHOD_RAND", 8),
    ("ENGINE_METHOD_EC", 2048),
    ("ENGINE_METHOD_CIPHERS", 64),
    ("ENGINE_METHOD_DIGESTS", 128),
    ("ENGINE_METHOD_PKEY_METHS", 512),
    ("ENGINE_METHOD_PKEY_ASN1_METHS", 1024),
    ("ENGINE_METHOD_ALL", 65535),
    ("ENGINE_METHOD_NONE", 0),
    ("DH_CHECK_P_NOT_SAFE_PRIME", 2),
    ("DH_CHECK_P_NOT_PRIME", 1),
    ("DH_UNABLE_TO_CHECK_GENERATOR", 4),
    ("DH_NOT_SUITABLE_GENERATOR", 8),
    ("RSA_PKCS1_PADDING", 1),
    ("RSA_NO_PADDING", 3),
    ("RSA_PKCS1_OAEP_PADDING", 4),
    ("RSA_X931_PADDING", 5),
    ("RSA_PKCS1_PSS_PADDING", 6),
    ("RSA_PSS_SALTLEN_DIGEST", -1),
    ("RSA_PSS_SALTLEN_MAX_SIGN", -2),
    ("RSA_PSS_SALTLEN_AUTO", -2),
    ("TLS1_VERSION", 769),
    ("TLS1_1_VERSION", 770),
    ("TLS1_2_VERSION", 771),
    ("TLS1_3_VERSION", 772),
    ("POINT_CONVERSION_COMPRESSED", 2),
    ("POINT_CONVERSION_UNCOMPRESSED", 4),
    ("POINT_CONVERSION_HYBRID", 6),
];

const CRYPTO_U32_CONSTANTS: &[(&str, u32)] = &[
    ("OPENSSL_VERSION_NUMBER", 0x3000_0100),
    ("SSL_OP_ALL", 0x8000_0850),
    ("SSL_OP_ALLOW_NO_DHE_KEX", 1024),
    ("SSL_OP_ALLOW_UNSAFE_LEGACY_RENEGOTIATION", 262_144),
    ("SSL_OP_CIPHER_SERVER_PREFERENCE", 4_194_304),
    ("SSL_OP_CISCO_ANYCONNECT", 32_768),
    ("SSL_OP_COOKIE_EXCHANGE", 8192),
    ("SSL_OP_CRYPTOPRO_TLSEXT_BUG", 0x8000_0000),
    ("SSL_OP_DONT_INSERT_EMPTY_FRAGMENTS", 2048),
    ("SSL_OP_LEGACY_SERVER_CONNECT", 4),
    ("SSL_OP_NO_COMPRESSION", 131_072),
    ("SSL_OP_NO_ENCRYPT_THEN_MAC", 524_288),
    ("SSL_OP_NO_QUERY_MTU", 4096),
    ("SSL_OP_NO_RENEGOTIATION", 1_073_741_824),
    ("SSL_OP_NO_SESSION_RESUMPTION_ON_RENEGOTIATION", 65_536),
    ("SSL_OP_NO_SSLv2", 0),
    ("SSL_OP_NO_SSLv3", 33_554_432),
    ("SSL_OP_NO_TICKET", 16_384),
    ("SSL_OP_NO_TLSv1", 67_108_864),
    ("SSL_OP_NO_TLSv1_1", 268_435_456),
    ("SSL_OP_NO_TLSv1_2", 134_217_728),
    ("SSL_OP_NO_TLSv1_3", 536_870_912),
    ("SSL_OP_PRIORITIZE_CHACHA", 2_097_152),
    ("SSL_OP_TLS_ROLLBACK_BUG", 8_388_608),
];

/// Visit every crypto/OpenSSL constant exposed by Node's `constants` module.
pub fn visit_crypto_constants(
    mut on_i32: impl FnMut(&'static str, i32) -> Result<()>,
    mut on_u32: impl FnMut(&'static str, f64) -> Result<()>,
    mut on_str: impl FnMut(&'static str, &'static str) -> Result<()>,
) -> Result<()> {
    for &(name, val) in CRYPTO_I32_CONSTANTS {
        on_i32(name, val)?;
    }
    for &(name, val) in CRYPTO_U32_CONSTANTS {
        on_u32(name, f64::from(val))?;
    }
    on_str("defaultCoreCipherList", core_ciphers())?;
    Ok(())
}
