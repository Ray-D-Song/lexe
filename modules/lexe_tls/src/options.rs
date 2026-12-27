// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::time::Duration;

use rquickjs::{Ctx, Exception, Object, Result, Value};

use crate::error::{throw_invalid_arg_value, throw_option_not_supported};
use crate::secure_context::SecureContext;
use crate::version::{default_versions, TlsVersion};

/// Parsed TLS options shared by connect/createServer/createSecureContext.
#[derive(Debug, Clone)]
pub struct TlsOptions {
    pub ca: Option<Vec<Vec<u8>>>,
    pub additional_ca: Vec<Vec<u8>>,
    pub crls: Vec<Vec<u8>>,
    pub allow_partial_trust_chain: bool,
    pub cert: Vec<Vec<u8>>,
    pub key: Option<Vec<u8>>,
    pub additional_keys: Vec<Vec<u8>>,
    pub ciphers: Option<String>,
    pub sigalgs: Option<String>,
    pub honor_cipher_order: bool,
    pub no_ticket: bool,
    pub request_ocsp: bool,
    pub passphrase: Option<String>,
    pub min_version: TlsVersion,
    pub max_version: TlsVersion,
    pub alpn_protocols: Option<Vec<u8>>,
    pub servername: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub reject_unauthorized: bool,
    pub request_cert: bool,
    pub secure_context: Option<SecureContext>,
    pub timeout: Option<Duration>,
    pub session: Option<Vec<u8>>,
}

impl Default for TlsOptions {
    fn default() -> Self {
        let (min_version, max_version) = default_versions();
        Self {
            ca: None,
            additional_ca: Vec::new(),
            crls: Vec::new(),
            allow_partial_trust_chain: false,
            cert: Vec::new(),
            key: None,
            additional_keys: Vec::new(),
            ciphers: None,
            sigalgs: None,
            honor_cipher_order: false,
            no_ticket: false,
            request_ocsp: false,
            passphrase: None,
            min_version,
            max_version,
            alpn_protocols: None,
            servername: None,
            host: None,
            port: None,
            reject_unauthorized: true,
            request_cert: false,
            secure_context: None,
            timeout: None,
            session: None,
        }
    }
}

const UNSUPPORTED_OPTIONS: &[&str] = &["dhparam", "psk", "ocsp"];

pub fn parse_tls_options<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<TlsOptions> {
    if value.is_undefined() || value.is_null() {
        return Ok(TlsOptions::default());
    }

    let obj = value
        .as_object()
        .ok_or_else(|| Exception::throw_type(ctx, "options must be an object"))?;

    reject_unsupported_options(ctx, obj)?;

    let mut options = TlsOptions::default();

    options.ca = get_optional_pem_list(ctx, obj, "ca")?;
    if let Some(blocks) = get_optional_pem_list(ctx, obj, "crl")? {
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        for pem in blocks {
            let der =
                crate::root_ca::parse_crl(&pem).map_err(|e| Exception::throw_message(ctx, &e))?;
            options.crls.push(der);
        }
        #[cfg(not(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola")))]
        if !blocks.is_empty() {
            return Err(throw_option_not_supported(ctx, "crl"));
        }
    }
    options.allow_partial_trust_chain = obj
        .get::<_, Option<bool>>("allowPartialTrustChain")?
        .unwrap_or(false);
    if let Some(cert) = get_optional_pem_list(ctx, obj, "cert")? {
        options.cert = cert;
    }
    options.sigalgs = obj.get("sigalgs")?;
    options.ciphers = obj
        .get::<_, Option<String>>("ciphers")?
        .or_else(|| lexe_utils::crypto_constants::selected_ciphers().map(str::to_owned));
    options.request_ocsp = obj.get::<_, Option<bool>>("requestOCSP")?.unwrap_or(false);
    options.honor_cipher_order = obj
        .get::<_, Option<bool>>("honorCipherOrder")?
        .unwrap_or(true);
    options.passphrase = obj.get::<_, Option<String>>("passphrase")?;
    // A caller supplying a context has already parsed and validated the
    // potentially encrypted credentials. Do not decrypt them a second time.
    if obj.get::<_, Option<Value>>("secureContext")?.is_none() {
        for field in ["key", "pfx"] {
            let Some(value) = obj.get::<_, Option<Value>>(field)? else {
                continue;
            };
            let entries = match value.as_array() {
                Some(a) => a.iter::<Value>().collect::<Result<Vec<_>>>()?,
                None => vec![value],
            };
            for entry in entries {
                let mut pass = options.passphrase.clone();
                let mut data = entry.clone();
                let property = if field == "key" { "pem" } else { "buf" };
                if let Some(item) = entry.as_object() {
                    if let Some(content) = item.get::<_, Option<Value>>(property)? {
                        data = content;
                        if let Some(password) = item.get::<_, Option<String>>("passphrase")? {
                            pass = Some(password);
                        }
                    }
                }
                let key = if field == "key" {
                    // EC files commonly have EC PARAMETERS, bag attributes or
                    // a trailing blank line in addition to the actual key.
                    let parts = parse_pem_value(ctx, data)?;
                    let Some(key) = parts.iter().find(|k| crate::pem::is_key_pem(k)) else {
                        return Err(Exception::throw_message(
                            ctx,
                            "failed to parse private key: no start line",
                        ));
                    };
                    crate::pem::decrypt_private_key_pem_if_needed(key, pass.as_deref())
                        .map_err(|e| Exception::throw_message(ctx, &e))?
                } else {
                    let pfx = lexe_utils::bytes::ObjectBytes::from(ctx, &data)?;
                    let (key, certs, ca) = crate::pem::parse_pfx(
                        pfx.as_bytes(ctx)?,
                        pass.as_deref(),
                    )
                    .map_err(|e| {
                        if e.contains("unexpected ASN.1 DER tag") || e.contains("unsupported") {
                            crate::error::throw_tls_error(
                                ctx,
                                "ERR_CRYPTO_UNSUPPORTED_OPERATION",
                                "Unsupported PKCS12 PFX data",
                                &[],
                            )
                        } else {
                            Exception::throw_message(ctx, &e)
                        }
                    })?;
                    let key = key.ok_or_else(|| {
                        Exception::throw_message(ctx, "Unable to load private key from PFX data")
                    })?;
                    options.cert.extend(certs);
                    if !ca.is_empty() {
                        #[cfg(feature = "tls-openssl")]
                        options.ca.get_or_insert_with(Vec::new).extend(ca);
                        #[cfg(not(feature = "tls-openssl"))]
                        options.additional_ca.extend(ca);
                    }
                    key
                };
                if options.key.is_some() {
                    options.additional_keys.push(key);
                } else {
                    options.key = Some(key);
                }
            }
        }
    }
    if let Some(sess_val) = obj.get::<_, Option<Value>>("session")? {
        if !sess_val.is_undefined() && !sess_val.is_null() {
            let bytes = lexe_utils::bytes::ObjectBytes::from(ctx, &sess_val)?;
            options.session = Some(bytes.as_bytes(ctx)?.to_vec());
        }
    }
    if let Some(min_version) = obj.get::<_, Option<String>>("minVersion")? {
        options.min_version = TlsVersion::from_str(ctx, &min_version, "minimum")?;
    }
    if let Some(max_version) = obj.get::<_, Option<String>>("maxVersion")? {
        options.max_version = TlsVersion::from_str(ctx, &max_version, "maximum")?;
    }
    if let Some(mask) = obj.get::<_, Option<u32>>("secureOptions")? {
        apply_options(
            ctx,
            mask,
            &mut options.min_version,
            &mut options.max_version,
            &mut options.honor_cipher_order,
            &mut options.no_ticket,
        )?;
    }
    if options.min_version > options.max_version {
        return Err(Exception::throw_range(
            ctx,
            "minVersion cannot be greater than maxVersion",
        ));
    }
    if let Some(alpn) = obj.get::<_, Option<Value>>("ALPNProtocols")? {
        options.alpn_protocols = Some(crate::alpn::convert_alpn_protocols(ctx, alpn)?);
    }
    if let Some(servername) = obj.get::<_, Option<String>>("servername")? {
        options.servername = Some(servername);
    }
    if let Some(host) = obj.get::<_, Option<String>>("host")? {
        options.host = Some(host);
    }
    if let Some(port_val) = obj.get::<_, Option<Value>>("port")? {
        options.port = lexe_net::parse_port_value(ctx, &port_val)?;
    }
    if let Some(reject) = obj.get::<_, Option<bool>>("rejectUnauthorized")? {
        options.reject_unauthorized = reject;
    }
    if let Some(request_cert) = obj.get::<_, Option<bool>>("requestCert")? {
        options.request_cert = request_cert;
    }
    if let Some(value) = obj.get::<_, Option<Value>>("checkServerIdentity")? {
        if !value.is_undefined() && !value.is_null() && !value.is_function() {
            return Err(Exception::throw_type(
                ctx,
                "checkServerIdentity must be a function",
            ));
        }
    }
    if let Some(timeout_ms) = obj.get::<_, Option<u64>>("timeout")? {
        options.timeout = Some(Duration::from_millis(timeout_ms));
    }
    if let Some(ctx_val) = obj.get::<_, Option<Value>>("secureContext")? {
        if !ctx_val.is_undefined() && !ctx_val.is_null() {
            // ALPN belongs to the connection. Reusing a SecureContext must
            // neither discard nor persist a per-connection protocol list.
            let mut context = SecureContext::from_js_value(ctx, ctx_val)?;
            if options.alpn_protocols.is_some() {
                context.alpn_protocols.clone_from(&options.alpn_protocols);
            }
            context.no_ticket |= options.no_ticket;
            context.request_ocsp = options.request_ocsp;
            options.secure_context = Some(context);
        }
    }

    Ok(options)
}

pub fn parse_connect_options<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<TlsOptions> {
    parse_tls_options(ctx, value)
}

pub fn parse_server_options<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<TlsOptions> {
    parse_tls_options(ctx, value)
}

pub(crate) fn apply_options(
    ctx: &Ctx<'_>,
    flags: u32,
    min: &mut TlsVersion,
    max: &mut TlsVersion,
    server_preference: &mut bool,
    no_ticket: &mut bool,
) -> Result<()> {
    const NO_TICKET: u32 = 0x0000_4000;
    const NO_TLS12: u32 = 0x0800_0000;
    const NO_TLS13: u32 = 0x2000_0000;
    const SERVER_PREFERENCE: u32 = 0x0040_0000;
    // SSLv3, TLS 1.0 / 1.1, compression and renegotiation are already off.
    const ALWAYS_DISABLED: u32 =
        0x0200_0000 | 0x0400_0000 | 0x1000_0000 | 0x0002_0000 | 0x4000_0000;
    if flags & !(NO_TLS12 | NO_TLS13 | NO_TICKET | SERVER_PREFERENCE | ALWAYS_DISABLED) != 0 {
        return Err(throw_option_not_supported(ctx, "secureOptions"));
    }
    let low = if flags & NO_TLS12 != 0 {
        TlsVersion::V1_3
    } else {
        *min
    };
    let high = if flags & NO_TLS13 != 0 {
        TlsVersion::V1_2
    } else {
        *max
    };
    if low > high {
        return Err(throw_invalid_arg_value(
            ctx,
            "secureOptions",
            "all supported protocols disabled",
        ));
    }
    *min = low;
    *max = high;
    *no_ticket |= flags & NO_TICKET != 0;
    *server_preference |= flags & SERVER_PREFERENCE != 0;
    Ok(())
}

fn reject_unsupported_options<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Result<()> {
    for key in UNSUPPORTED_OPTIONS {
        if let Some(value) = obj.get::<_, Option<Value>>(*key)? {
            if !value.is_undefined() && !value.is_null() {
                return Err(throw_option_not_supported(ctx, key));
            }
        }
    }
    Ok(())
}

fn get_optional_pem_list<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    key: &str,
) -> Result<Option<Vec<Vec<u8>>>> {
    let Some(value) = obj.get::<_, Option<Value>>(key)? else {
        return Ok(None);
    };
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    let mut blocks = parse_pem_value(ctx, value)?;
    if key == "ca" || key == "cert" {
        for block in &mut blocks {
            crate::pem::normalize_certificate(block)
                .map_err(|e| Exception::throw_message(ctx, &e))?;
        }
    }
    Ok(Some(blocks))
}

pub fn parse_pem_value<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Vec<Vec<u8>>> {
    if let Some(s) = value.as_string() {
        let s = s.to_string()?;
        if s.is_empty() {
            return Ok(Vec::new());
        }
        return Ok(crate::pem::split_pem_chain(s.as_bytes()));
    }

    if let Some(array) = value.as_array() {
        let mut result = Vec::new();
        for item in array.iter::<Value>() {
            let item = item?;
            result.extend(parse_pem_value(ctx, item)?);
        }
        return Ok(result);
    }

    let bytes = lexe_utils::bytes::ObjectBytes::from(ctx, &value)?;
    let data: Vec<u8> = bytes
        .try_into()
        .map_err(|_| throw_invalid_arg_value(ctx, "value", "must be string, Buffer, or Array"))?;
    if data.is_empty() {
        return Ok(Vec::new());
    }
    Ok(crate::pem::split_pem_chain(&data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rquickjs::{Context, Runtime};

    fn with_ctx(f: impl FnOnce(&Ctx<'_>)) {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        ctx.with(|ctx| f(&ctx));
    }

    #[test]
    fn allows_soft_mtls() {
        with_ctx(|ctx| {
            let obj = Object::new(ctx.clone()).unwrap();
            obj.set("requestCert", true).unwrap();
            obj.set("rejectUnauthorized", false).unwrap();
            let parsed = parse_tls_options(ctx, obj.into_value()).unwrap();
            assert!(parsed.request_cert);
            assert!(!parsed.reject_unauthorized);
        });
    }

    #[test]
    fn rejects_invalid_pfx() {
        with_ctx(|ctx| {
            let obj = Object::new(ctx.clone()).unwrap();
            obj.set("pfx", "data").unwrap();
            assert!(parse_tls_options(ctx, obj.into_value()).is_err());
        });
    }

    #[test]
    fn rejects_non_function_check_server_identity() {
        with_ctx(|ctx| {
            let obj = Object::new(ctx.clone()).unwrap();
            obj.set("checkServerIdentity", true).unwrap();
            assert!(parse_tls_options(ctx, obj.into_value()).is_err());
        });
    }

    #[test]
    fn allows_function_check_server_identity() {
        with_ctx(|ctx| {
            let result: bool = ctx
                .eval(
                    r#"
                    (() => {
                        const obj = { checkServerIdentity: () => undefined };
                        return typeof obj.checkServerIdentity === 'function';
                    })()
                "#,
                )
                .unwrap();
            assert!(result);
            let obj = Object::new(ctx.clone()).unwrap();
            ctx.eval::<(), _>("globalThis.__tlsTestCb = () => undefined;")
                .unwrap();
            let func: rquickjs::Function = ctx.globals().get("__tlsTestCb").unwrap();
            obj.set("checkServerIdentity", func).unwrap();
            assert!(parse_tls_options(ctx, obj.into_value()).is_ok());
        });
    }
}
