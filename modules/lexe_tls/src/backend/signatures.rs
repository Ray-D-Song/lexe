// SPDX-License-Identifier: Apache-2.0
//! Map OpenSSL signature list syntax to a strict subset of the provider.
use rustls::{
    sign::{Signer, SigningKey},
    DigitallySignedStruct, Error, SignatureScheme,
};
use std::sync::Arc;
use SignatureScheme::*;

const SCHEMES: &[(SignatureScheme, &str, &str)] = &[
    (RSA_PSS_SHA256, "RSA-PSS+SHA256", "rsa_pss_rsae_sha256"),
    (RSA_PSS_SHA384, "RSA-PSS+SHA384", "rsa_pss_rsae_sha384"),
    (RSA_PSS_SHA512, "RSA-PSS+SHA512", "rsa_pss_rsae_sha512"),
    (
        ECDSA_NISTP256_SHA256,
        "ECDSA+SHA256",
        "ecdsa_secp256r1_sha256",
    ),
    (
        ECDSA_NISTP384_SHA384,
        "ECDSA+SHA384",
        "ecdsa_secp384r1_sha384",
    ),
    (
        ECDSA_NISTP521_SHA512,
        "ECDSA+SHA512",
        "ecdsa_secp521r1_sha512",
    ),
    (RSA_PKCS1_SHA256, "RSA+SHA256", "rsa_pkcs1_sha256"),
    (RSA_PKCS1_SHA384, "RSA+SHA384", "rsa_pkcs1_sha384"),
    (RSA_PKCS1_SHA512, "RSA+SHA512", "rsa_pkcs1_sha512"),
    (ED25519, "Ed25519", "ed25519"),
    (ED448, "Ed448", "ed448"),
];

pub(crate) fn signature_names(schemes: &[SignatureScheme]) -> Vec<String> {
    schemes
        .iter()
        .filter_map(|scheme| {
            SCHEMES
                .iter()
                .find(|(s, _, _)| s == scheme)
                .map(|(_, name, _)| name.to_string())
        })
        .collect()
}

pub(crate) fn signature_schemes(
    input: Option<&str>,
) -> Result<Option<Vec<SignatureScheme>>, String> {
    let Some(list) = input else { return Ok(None) };
    let supported = super::rustls::get_crypto_provider()
        .signature_verification_algorithms
        .supported_schemes();
    let mut allowed = Vec::new();
    for item in list.split(':') {
        let (scheme, _, _) = SCHEMES
            .iter()
            .find(|(_, name, iana)| {
                item.eq_ignore_ascii_case(name) || item.eq_ignore_ascii_case(iana)
            })
            .filter(|(s, _, _)| supported.contains(s))
            .ok_or_else(|| format!("unsupported signature algorithm: {item}"))?;
        if !allowed.contains(scheme) {
            allowed.push(*scheme);
        }
    }
    Ok(Some(allowed))
}

pub(super) fn check(
    allowed: &Option<Vec<SignatureScheme>>,
    dss: &DigitallySignedStruct,
) -> Result<(), Error> {
    if allowed
        .as_ref()
        .is_some_and(|schemes| !schemes.contains(&dss.scheme))
    {
        return Err(Error::PeerIncompatible(
            rustls::PeerIncompatible::NoSignatureSchemesInCommon,
        ));
    }
    Ok(())
}

/// Apply the same local policy to CertificateRequest, which can advertise
/// more schemes than the client offered for verifying the server.
#[derive(Debug)]
pub(super) struct ClientSigningKey {
    pub key: Arc<dyn SigningKey>,
    pub allowed: Vec<SignatureScheme>,
}
impl SigningKey for ClientSigningKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        let common: Vec<_> = offered
            .iter()
            .copied()
            .filter(|s| self.allowed.contains(s))
            .collect();
        self.key.choose_scheme(&common)
    }
    fn algorithm(&self) -> rustls::SignatureAlgorithm {
        self.key.algorithm()
    }
    fn public_key(&self) -> Option<rustls::pki_types::SubjectPublicKeyInfoDer<'_>> {
        self.key.public_key()
    }
}
