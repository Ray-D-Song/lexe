// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::sync::Arc;

use rquickjs::{class::Trace, Ctx, Exception, JsLifetime, Result, Value};

use crate::options::parse_tls_options;
use crate::pem::pem_certs_to_der;
use crate::version::TlsVersion;

type SecureResult<T> = std::result::Result<T, String>;

#[derive(Clone, Debug)]
pub struct Identity {
    pub key: Vec<u8>,
    pub cert_chain: Vec<Vec<u8>>,
}

/// Normalized TLS configuration held by a SecureContext.
#[derive(Debug, Clone)]
pub struct SecureContext {
    pub ca: Option<Vec<Vec<u8>>>,
    pub additional_ca: Vec<Vec<u8>>,
    pub crls: Vec<Vec<u8>>,
    pub allow_partial_trust_chain: bool,
    pub cert_chain: Vec<Vec<u8>>,
    pub key: Option<Vec<u8>>,
    pub additional_identities: Vec<Identity>,
    pub ciphers: Option<String>,
    pub sigalgs: Option<String>,
    pub honor_cipher_order: bool,
    pub no_ticket: bool,
    pub request_ocsp: bool,
    pub stapled_ocsp: Option<Vec<u8>>,
    pub passphrase: Option<String>,
    pub min_version: TlsVersion,
    pub max_version: TlsVersion,
    pub alpn_protocols: Option<Vec<u8>>,
}

impl<'js> Trace<'js> for SecureContext {
    fn trace<'a>(&self, _: rquickjs::class::Tracer<'a, 'js>) {}
}

impl SecureContext {
    pub fn from_options(options: &crate::options::TlsOptions) -> SecureResult<Self> {
        let mut cert_chain = options.cert.clone();
        cert_chain.retain(|cert| crate::pem::is_cert_pem(cert));
        if !options.cert.is_empty() && cert_chain.is_empty() {
            return Err("failed to parse certificate: no start line".to_string());
        }
        for cert in &cert_chain {
            crate::certificate::parse_cert_pem(cert)?;
        }

        let mut key = options.key.clone();
        let mut additional_identities = Vec::new();
        // Match by public key, never by the order of a key or certificate
        // array. Each identity must carry only its own issuer chain.
        if let Some(primary) = &options.key {
            if !cert_chain.is_empty() {
                let mut identities = Vec::new();
                for raw_key in std::iter::once(primary).chain(&options.additional_keys) {
                    let raw = crate::pem::decrypt_private_key_pem_if_needed(
                        raw_key,
                        options.passphrase.as_deref(),
                    )?;
                    let mut matching = None;
                    for leaf in &cert_chain {
                        match validate_cert_key_match(std::slice::from_ref(leaf), Some(&raw), None)
                        {
                            Ok(()) => {
                                matching = Some(leaf);
                                break;
                            },
                            Err(e) if e == "key values mismatch" => continue,
                            Err(e) => return Err(e),
                        }
                    }
                    let leaf = matching.ok_or_else(|| "key values mismatch".to_string())?;
                    let mut chain = vec![leaf.clone()];
                    crate::certificate::append_issuers(&mut chain, &cert_chain, true);
                    if let Some(ca) = &options.ca {
                        crate::certificate::append_issuers(&mut chain, ca, true);
                    }
                    crate::certificate::append_issuers(&mut chain, &options.additional_ca, true);
                    identities.push(Identity {
                        key: raw,
                        cert_chain: chain,
                    });
                }
                let first = identities.remove(0);
                key = Some(first.key);
                cert_chain = first.cert_chain;
                additional_identities = identities;
            }
        }
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        crate::backend::signature_schemes(options.sigalgs.as_deref())?;
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        if let Some(ciphers) = &options.ciphers {
            crate::backend::provider_for_ciphers(
                ciphers,
                options.min_version,
                options.max_version,
            )?;
        }
        Ok(Self {
            ca: options.ca.clone(),
            additional_ca: options.additional_ca.clone(),
            crls: options.crls.clone(),
            allow_partial_trust_chain: options.allow_partial_trust_chain,
            cert_chain,
            key,
            additional_identities,
            ciphers: options.ciphers.clone(),
            sigalgs: options.sigalgs.clone(),
            honor_cipher_order: options.honor_cipher_order,
            no_ticket: options.no_ticket,
            request_ocsp: options.request_ocsp,
            stapled_ocsp: None,
            passphrase: options.passphrase.clone(),
            min_version: options.min_version,
            max_version: options.max_version,
            alpn_protocols: options.alpn_protocols.clone(),
        })
    }

    pub(crate) fn from_js_options(
        ctx: &Ctx<'_>,
        options: &crate::options::TlsOptions,
    ) -> Result<Self> {
        Self::from_options(options).map_err(|err| match err.as_str() {
            "no cipher match" => {
                crate::error::throw_tls_error(ctx, "ERR_SSL_NO_CIPHER_MATCH", &err, &[])
            },
            "key values mismatch" => crate::error::throw_tls_error(
                ctx,
                "ERR_OSSL_X509_KEY_VALUES_MISMATCH",
                "error:05800074:x509 certificate routines::key values mismatch",
                &[],
            ),
            "ee key too small" => {
                crate::error::throw_tls_error(ctx, "ERR_SSL_EE_KEY_TOO_SMALL", &err, &[])
            },
            _ => Exception::throw_message(ctx, &err),
        })
    }

    // TLS, HTTP/2 and SNI all accept the JS wrapper. Only a branded native
    // handle can supply its credentials, including after setOptions/addCACert.
    pub(crate) fn from_handle(value: &Value<'_>) -> Result<Option<Self>> {
        let Some(obj) = value.as_object() else {
            return Ok(None);
        };
        let handle: Option<Value> = obj.get("context")?;
        let handle = handle.as_ref().unwrap_or(value);
        match rquickjs::Class::<JsSecureContext>::from_value(handle) {
            Ok(class) => Ok(Some(class.borrow().inner.clone())),
            Err(_) => {
                // A failed rquickjs class probe can set a pending exception
                // when given a plain TLS options object.
                if value.ctx().has_exception() {
                    value.ctx().catch();
                }
                Ok(None)
            },
        }
    }

    pub fn from_js_value<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        if let Some(context) = Self::from_handle(&value)? {
            return Ok(context);
        }
        let options = parse_tls_options(ctx, value)?;
        Self::from_js_options(ctx, &options)
    }
}

unsafe impl<'js> JsLifetime<'js> for JsSecureContext {
    type Changed<'to> = JsSecureContext;
}

#[rquickjs::class(rename = "SecureContext")]
pub struct JsSecureContext {
    pub inner: SecureContext,
}

impl<'js> Trace<'js> for JsSecureContext {
    fn trace<'a>(&self, _: rquickjs::class::Tracer<'a, 'js>) {}
}

#[rquickjs::methods]
impl<'js> JsSecureContext {
    // A branded, opaque credential. Never expose a native pointer to JS.
    #[qjs(get, rename = "_external")]
    pub fn external(
        this: rquickjs::function::This<rquickjs::Class<'js, Self>>,
    ) -> rquickjs::Class<'js, Self> {
        this.0
    }

    #[qjs(rename = "setOptions")]
    pub fn set_options(
        this: rquickjs::function::This<Value<'js>>,
        ctx: Ctx<'js>,
        mask: rquickjs::function::Opt<u32>,
    ) -> Result<()> {
        let handle = rquickjs::Class::<Self>::from_value(&this.0)
            .map_err(|_| Exception::throw_type(&ctx, "Illegal invocation"))?;
        let inner = &mut handle.borrow_mut().inner;
        crate::options::apply_options(
            &ctx,
            mask.0.unwrap_or_default(),
            &mut inner.min_version,
            &mut inner.max_version,
            &mut inner.honor_cipher_order,
            &mut inner.no_ticket,
        )
    }

    #[qjs(rename = "addCACert")]
    pub fn add_ca_cert(&mut self, ctx: Ctx<'js>, value: Value<'js>) -> Result<()> {
        let roots = crate::options::parse_pem_value(&ctx, value)?;
        for cert in roots.iter().filter(|c| crate::pem::is_cert_pem(c)) {
            crate::certificate::parse_cert_pem(cert)
                .map_err(|e| Exception::throw_message(&ctx, &e))?;
        }
        #[cfg(feature = "tls-openssl")]
        self.inner.ca.get_or_insert_with(Vec::new).extend(roots);
        #[cfg(not(feature = "tls-openssl"))]
        self.inner.additional_ca.extend(roots);
        Ok(())
    }

    #[qjs(constructor)]
    pub fn ctor(ctx: Ctx<'js>, options: Value<'js>) -> Result<rquickjs::Class<'js, Self>> {
        let inner = create_secure_context(&ctx, options)?;
        rquickjs::Class::instance(ctx, Self { inner })
    }
}

pub fn create_secure_context<'js>(ctx: &Ctx<'js>, options: Value<'js>) -> Result<SecureContext> {
    let options = parse_tls_options(ctx, options)?;
    SecureContext::from_js_options(ctx, &options)
}

pub fn create_js_secure_context<'js>(
    ctx: &Ctx<'js>,
    options: Value<'js>,
) -> Result<rquickjs::Class<'js, JsSecureContext>> {
    let inner = create_secure_context(ctx, options)?;
    rquickjs::Class::instance(ctx.clone(), JsSecureContext { inner })
}

pub fn secure_context_from_value<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
) -> Result<Arc<SecureContext>> {
    Ok(Arc::new(SecureContext::from_js_value(ctx, value)?))
}

fn validate_cert_key_match(
    cert_chain: &[Vec<u8>],
    key_pem: Option<&[u8]>,
    passphrase: Option<&str>,
) -> SecureResult<()> {
    let _passphrase = passphrase;
    let key_pem = key_pem.ok_or_else(|| "key is required when cert is provided".to_string())?;

    let cert_der = pem_certs_to_der(cert_chain)?;
    let leaf = cert_der
        .first()
        .ok_or_else(|| "certificate chain is empty".to_string())?;

    #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
    {
        use rustls::pki_types::{pem::PemObject, PrivateKeyDer};
        use x509_parser::prelude::*;

        if key_pem.starts_with(b"-----BEGIN ENCRYPTED") {
            return Err(crate::error::ERR_TLS_OPTION_NOT_SUPPORTED.to_string());
        }

        let key_der = PrivateKeyDer::from_pem_slice(key_pem)
            .map_err(|e| format!("failed to parse private key: {e}"))?;

        let (_, cert) = X509Certificate::from_der(leaf).map_err(|e| e.to_string())?;
        let provider = crate::rustls_config::crypto_provider();
        let signing_key = provider
            .key_provider
            .load_private_key(key_der)
            .map_err(|e| {
                // Translate the provider's refusal without retrying under a
                // weaker policy. Other certificates keep their original error.
                if matches!(cert.public_key().parsed(), Ok(x509_parser::public_key::PublicKey::RSA(key)) if (1..2048).contains(&key.key_size())) {
                    "ee key too small".to_string()
                } else {
                    format!("failed to load private key: {e}")
                }
            })?;
        let cert_spki = cert.public_key().raw;

        let key_pub = signing_key
            .public_key()
            .ok_or_else(|| "failed to extract public key from private key".to_string())?;

        if cert_spki != key_pub.as_ref() {
            return Err("key values mismatch".to_string());
        }
        return Ok(());
    }

    #[cfg(all(
        feature = "tls-openssl",
        not(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))
    ))]
    {
        use openssl::pkey::PKey;
        use openssl::x509::X509;
        let cert = X509::from_der(leaf).map_err(|e| e.to_string())?;
        let pkey = if key_pem.starts_with(b"-----BEGIN ENCRYPTED") {
            let pass = passphrase.unwrap_or("");
            PKey::private_key_from_pem_passphrase(key_pem, pass.as_bytes())
        } else {
            PKey::private_key_from_pem(key_pem)
        }
        .map_err(|e| e.to_string())?;
        let cert_pubkey = cert.public_key().map_err(|e| e.to_string())?;
        if !pkey.public_eq(&cert_pubkey) {
            return Err("key values mismatch".to_string());
        }
        return Ok(());
    }

    #[allow(unreachable_code)]
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::TlsOptions;

    #[test]
    fn requires_paired_cert_key() {
        let mut options = TlsOptions::default();
        options.cert =
            vec![b"-----BEGIN CERTIFICATE-----\nYQ==\n-----END CERTIFICATE-----\n".to_vec()];
        assert!(SecureContext::from_options(&options).is_err());
    }

    #[test]
    fn accepts_matching_fixture_cert_key() {
        let mut options = TlsOptions::default();
        options.cert = vec![include_bytes!("../../../libs/lexe_test_tls/data/server.pem").to_vec()];
        options.key = Some(include_bytes!("../../../libs/lexe_test_tls/data/server.key").to_vec());
        assert!(SecureContext::from_options(&options).is_ok());
    }
}
