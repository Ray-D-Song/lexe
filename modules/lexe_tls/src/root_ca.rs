// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::sync::OnceLock;

// Select roots once at launch. Worker threads must not silently revert
// to a different trust policy when they have a separate execArgv.
#[derive(Clone, Copy)]
struct RootSources {
    bundled: bool,
    system: bool,
}

static ROOT_SOURCES: OnceLock<RootSources> = OnceLock::new();

pub fn configure_root_sources(bundled: Option<bool>, system: Option<bool>) {
    let _ = ROOT_SOURCES.set(RootSources {
        bundled: bundled.unwrap_or(cfg!(feature = "webpki-roots") || system == Some(false)),
        system: system.unwrap_or(cfg!(feature = "native-roots") && bundled != Some(true)),
    });
}

fn root_sources() -> RootSources {
    ROOT_SOURCES.get().copied().unwrap_or(RootSources {
        bundled: cfg!(feature = "webpki-roots"),
        system: cfg!(feature = "native-roots") || cfg!(feature = "tls-openssl"),
    })
}

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
use rustls::pki_types::{pem::PemObject, CertificateDer};

#[cfg(feature = "tls-openssl")]
use openssl::x509::X509;

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
static EXTRA_CA_CERTS: OnceLock<Vec<CertificateDer<'static>>> = OnceLock::new();

#[cfg(feature = "tls-openssl")]
static EXTRA_CA_CERTS_OPENSSL: OnceLock<Vec<Vec<u8>>> = OnceLock::new();

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
pub fn set_extra_ca_certs(certs: Vec<CertificateDer<'static>>) {
    _ = EXTRA_CA_CERTS.set(certs);
}

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
pub fn get_extra_ca_certs() -> Option<Vec<CertificateDer<'static>>> {
    let certs = EXTRA_CA_CERTS.get_or_init(Vec::new).clone();
    if certs.is_empty() {
        None
    } else {
        Some(certs)
    }
}

#[cfg(feature = "tls-openssl")]
pub fn set_extra_ca_certs_openssl(certs: Vec<Vec<u8>>) {
    _ = EXTRA_CA_CERTS_OPENSSL.set(certs);
}

#[cfg(feature = "tls-openssl")]
pub fn get_extra_ca_certs_openssl() -> Option<Vec<Vec<u8>>> {
    let certs = EXTRA_CA_CERTS_OPENSSL.get_or_init(Vec::new).clone();
    if certs.is_empty() {
        None
    } else {
        Some(certs)
    }
}

/// Unified entry point used by both config modules.
pub fn set_extra_ca_certs_bytes(certs: Vec<Vec<u8>>) {
    #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
    {
        let parsed: Vec<CertificateDer<'static>> = certs
            .iter()
            .filter_map(|pem| CertificateDer::from_pem_slice(pem).ok())
            .collect();
        set_extra_ca_certs(parsed);
    }
    #[cfg(feature = "tls-openssl")]
    {
        set_extra_ca_certs_openssl(certs);
    }
}

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
#[derive(Debug)]
pub(crate) struct TrustStore {
    pub roots: rustls::RootCertStore,
    pub intermediates: Vec<CertificateDer<'static>>,
    pub builtin_roots: usize,
    /// Full DER of self-signed CA identities explicitly supplied by this
    /// connection. Never populate this from system, bundled or extra roots.
    pub peer_pins: Vec<CertificateDer<'static>>,
    pub crls: Vec<webpki::CertRevocationList<'static>>,
}

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
pub(crate) fn parse_crl(pem: &[u8]) -> Result<Vec<u8>, String> {
    use rustls::pki_types::CertificateRevocationListDer;
    let der = CertificateRevocationListDer::from_pem_slice(pem)
        .map_err(|_| "Invalid certificate revocation list")?;
    let (rest, crl) = x509_parser::parse_x509_crl(der.as_ref()).map_err(|_| "Invalid CRL")?;
    if !rest.is_empty()
        || crl.next_update().is_none()
        || (crl.version().is_none()
            && (!crl.extensions().is_empty()
                || crl
                    .iter_revoked_certificates()
                    .any(|e| !e.extensions().is_empty())))
    {
        return Err("Invalid CRL extensions or validity".into());
    }
    if crl.last_update() > x509_parser::time::ASN1Time::now() {
        return Err("CRL is not yet valid".into());
    }
    webpki::OwnedCertRevocationList::from_der(der.as_ref())
        .map_err(|e| format!("Invalid CRL: {e}"))?;
    Ok(der.as_ref().to_vec())
}

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
impl TrustStore {
    pub(crate) fn from_context(
        ctx: &crate::secure_context::SecureContext,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let mut trust = load_rustls_trust(ctx.ca.as_deref(), ctx.allow_partial_trust_chain)?;
        for block in &ctx.additional_ca {
            for cert in CertificateDer::pem_slice_iter(block) {
                trust.add(cert?, ctx.allow_partial_trust_chain, false)?;
            }
        }
        if !ctx.crls.is_empty() {
            trust.peer_pins.clear();
            for der in &ctx.crls {
                trust
                    .crls
                    .push(webpki::OwnedCertRevocationList::from_der(der)?.into());
            }
        }
        Ok(trust)
    }

    fn add(
        &mut self,
        der: CertificateDer<'static>,
        partial: bool,
        explicit: bool,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let (_, cert) = x509_parser::parse_x509_certificate(der.as_ref())
            .map_err(|_| "Invalid CA certificate")?;
        // A configured intermediate can fill a gap in the peer chain.
        // It becomes a trust anchor only with explicit partial-chain trust.
        if explicit && cert.subject() == cert.issuer() && cert.is_ca() {
            self.peer_pins.push(der.clone());
        }
        if partial || cert.subject() == cert.issuer() {
            self.roots.add(der)?;
        } else {
            self.intermediates.push(der);
        }
        Ok(())
    }
}

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
pub(crate) fn load_rustls_trust(
    custom_ca: Option<&[Vec<u8>]>,
    partial: bool,
) -> Result<TrustStore, Box<dyn std::error::Error + Send + Sync>> {
    let mut trust = TrustStore {
        roots: rustls::RootCertStore::empty(),
        intermediates: Vec::new(),
        builtin_roots: 0,
        peer_pins: Vec::new(),
        crls: Vec::new(),
    };
    if let Some(ca) = custom_ca {
        for pem in ca {
            for cert in CertificateDer::pem_slice_iter(pem) {
                trust.add(cert?, partial, true)?;
            }
        }
        // An explicit empty CA array must not silently enable system roots.
        return Ok(trust);
    }
    let root_certificates = &mut trust.roots;

    let sources = root_sources();
    #[cfg(any(feature = "webpki-roots", feature = "native-roots"))]
    if sources.bundled {
        // Use the anchors with Mozilla's additional name constraints here.
        // The full certificates are used only by the JS inventory API.
        root_certificates.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }

    #[cfg(feature = "native-roots")]
    if sources.system {
        let load_results = rustls_native_certs::load_native_certs();
        for cert in load_results.certs {
            if let Err(err) = root_certificates.add(cert) {
                tracing::debug!("rustls failed to parse DER certificate: {err:?}");
            }
        }
    }

    trust.builtin_roots = trust.roots.len();
    if let Some(extra_ca_certs) = get_extra_ca_certs() {
        for der in extra_ca_certs {
            trust.add(der, partial, false)?;
        }
    }

    Ok(trust)
}

pub fn get_ca_certificates(kind: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let sources = root_sources();
    let include_bundled = kind == "bundled" || (kind == "default" && sources.bundled);
    let include_system = kind == "system" || (kind == "default" && sources.system);
    let include_extra = matches!(kind, "default" | "extra");
    if !matches!(kind, "default" | "bundled" | "system" | "extra") {
        return Err(format!("Invalid CA certificate type: {kind}"));
    }

    #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
    {
        let mut add_pem = |der: &[u8], bundled: bool| {
            if let Ok(s) = String::from_utf8(crate::pem::der_to_pem("CERTIFICATE", der)) {
                out.push(if bundled { s.trim_end().to_owned() } else { s });
            }
        };
        #[cfg(any(feature = "webpki-roots", feature = "native-roots"))]
        if include_bundled {
            for cert in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
                add_pem(cert.as_ref(), true);
            }
        }
        #[cfg(feature = "native-roots")]
        if include_system {
            for cert in rustls_native_certs::load_native_certs().certs {
                add_pem(cert.as_ref(), false);
            }
        }
        if include_extra {
            if let Some(extra) = get_extra_ca_certs() {
                for cert in extra {
                    add_pem(cert.as_ref(), false);
                }
            }
        }
    }

    #[cfg(all(
        feature = "tls-openssl",
        not(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))
    ))]
    {
        let _ = (include_bundled, include_system);
        if include_extra {
            if let Some(extra) = get_extra_ca_certs_openssl() {
                for cert in extra {
                    if let Ok(s) = String::from_utf8(cert) {
                        out.push(s);
                    }
                }
            }
        }
    }

    Ok(out)
}

#[cfg(feature = "tls-openssl")]
pub fn load_openssl_ca_store(
    builder: &mut openssl::ssl::SslConnectorBuilder,
    custom_ca: Option<&[Vec<u8>]>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if let Some(ca) = custom_ca {
        let mut store = openssl::x509::store::X509StoreBuilder::new()?;
        for cert_pem in ca {
            for cert in X509::stack_from_pem(cert_pem)? {
                store.add_cert(cert)?;
            }
        }
        builder.set_cert_store(store.build());
    } else {
        builder.set_default_verify_paths()?;
        if let Some(extra_certs) = get_extra_ca_certs_openssl() {
            for cert_der in extra_certs {
                if let Ok(cert) = X509::from_der(&cert_der) {
                    let _ = builder.cert_store_mut().add_cert(cert);
                }
            }
        }
    }
    Ok(())
}

#[cfg(feature = "tls-openssl")]
pub fn load_openssl_server_ca(
    builder: &mut openssl::ssl::SslAcceptorBuilder,
    custom_ca: Option<&[Vec<u8>]>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if let Some(ca) = custom_ca {
        for cert_pem in ca {
            let cert = X509::from_pem(cert_pem)?;
            builder.cert_store_mut().add_cert(cert)?;
        }
    }
    Ok(())
}
