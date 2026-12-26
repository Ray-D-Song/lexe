// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::sync::OnceLock;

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
}

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
impl TrustStore {
    fn add(
        &mut self,
        der: CertificateDer<'static>,
        partial: bool,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let (_, cert) = x509_parser::parse_x509_certificate(der.as_ref())
            .map_err(|_| "Invalid CA certificate")?;
        // A configured intermediate can fill a gap in the peer chain.
        // It becomes a trust anchor only with explicit partial-chain trust.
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
    };
    if let Some(ca) = custom_ca {
        for pem in ca {
            for cert in CertificateDer::pem_slice_iter(pem) {
                trust.add(cert?, partial)?;
            }
        }
        // An explicit empty CA array must not silently enable system roots.
        return Ok(trust);
    }
    let root_certificates = &mut trust.roots;

    #[cfg(feature = "webpki-roots")]
    {
        use webpki_roots::TLS_SERVER_ROOTS;
        for cert in TLS_SERVER_ROOTS.iter().cloned() {
            root_certificates.roots.push(cert);
        }
    }

    #[cfg(feature = "native-roots")]
    {
        let load_results = rustls_native_certs::load_native_certs();
        for cert in load_results.certs {
            if let Err(err) = root_certificates.add(cert) {
                tracing::debug!("rustls failed to parse DER certificate: {err:?}");
            }
        }
    }

    if let Some(extra_ca_certs) = get_extra_ca_certs() {
        for der in extra_ca_certs {
            trust.add(der, partial)?;
        }
    }

    Ok(trust)
}

pub fn get_ca_certificates(kind: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let include_bundled = matches!(kind, "default" | "bundled");
    let include_system = matches!(kind, "default" | "system");
    let include_extra = matches!(kind, "default" | "extra");
    if !matches!(kind, "default" | "bundled" | "system" | "extra") {
        return Err(format!("Invalid CA certificate type: {kind}"));
    }

    #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
    {
        let mut add_pem = |der: &[u8]| {
            if let Ok(s) = String::from_utf8(crate::pem::der_to_pem("CERTIFICATE", der)) {
                out.push(s);
            }
        };
        if include_bundled {
            #[cfg(feature = "webpki-roots")]
            for anchor in webpki_roots::TLS_SERVER_ROOTS.iter() {
                // TrustAnchor stores subject/spki rather than full X.509 DER;
                // include native/extra certs when full X.509 DER is requested below.
                let _ = anchor;
            }
            #[cfg(feature = "native-roots")]
            {
                let load_results = rustls_native_certs::load_native_certs();
                for cert in load_results.certs {
                    add_pem(cert.as_ref());
                }
            }
        } else if include_system {
            #[cfg(feature = "native-roots")]
            {
                let load_results = rustls_native_certs::load_native_certs();
                for cert in load_results.certs {
                    add_pem(cert.as_ref());
                }
            }
        }
        if include_extra {
            if let Some(extra) = get_extra_ca_certs() {
                for cert in extra {
                    add_pem(cert.as_ref());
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
