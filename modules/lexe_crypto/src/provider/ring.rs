// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use crate::hash::HashAlgorithm;
use crate::provider::{AesMode, CryptoError, CryptoProvider, HmacProvider, SimpleDigest};
use crate::subtle::EllipticCurve;
use md5::{Digest, Md5 as Md5Hasher};
use ring::{digest, hmac};

pub struct RingProvider;

// Keep the incremental state, never a copy of the message. Cloning a
// digest for Hash.copy() must use bounded memory even after a large stream.
#[derive(Clone)]
pub enum RingDigestType {
    Sha(digest::Context),
    Md5(Md5Hasher),
}

pub enum RingHmacType {
    Sha(hmac::Context),
    Md5(::hmac::Hmac<Md5Hasher>),
}

impl SimpleDigest for RingDigestType {
    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha(d) => d.update(data),
            Self::Md5(d) => Digest::update(d, data),
        }
    }

    fn finalize(self) -> Vec<u8> {
        match self {
            Self::Sha(d) => d.finish().as_ref().to_vec(),
            Self::Md5(d) => d.finalize().to_vec(),
        }
    }
}

impl HmacProvider for RingHmacType {
    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha(h) => h.update(data),
            Self::Md5(h) => ::hmac::Mac::update(h, data),
        }
    }

    fn finalize(self) -> Vec<u8> {
        match self {
            Self::Sha(h) => h.sign().as_ref().to_vec(),
            Self::Md5(h) => ::hmac::Mac::finalize(h).into_bytes().to_vec(),
        }
    }
}

impl CryptoProvider for RingProvider {
    type Digest = RingDigestType;
    type Hmac = RingHmacType;

    fn digest(&self, algorithm: HashAlgorithm) -> Self::Digest {
        let algorithm = match algorithm {
            HashAlgorithm::Md5 => return RingDigestType::Md5(Md5Hasher::new()),
            HashAlgorithm::Sha1 => &digest::SHA1_FOR_LEGACY_USE_ONLY,
            HashAlgorithm::Sha256 => &digest::SHA256,
            HashAlgorithm::Sha384 => &digest::SHA384,
            HashAlgorithm::Sha512 => &digest::SHA512,
        };
        RingDigestType::Sha(digest::Context::new(algorithm))
    }

    fn hmac(&self, algorithm: HashAlgorithm, key: &[u8]) -> Self::Hmac {
        use ::hmac::KeyInit;
        let algorithm = match algorithm {
            HashAlgorithm::Md5 => {
                return RingHmacType::Md5(
                    ::hmac::Hmac::new_from_slice(key).expect("HMAC accepts keys of any length"),
                )
            },
            HashAlgorithm::Sha1 => hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
            HashAlgorithm::Sha256 => hmac::HMAC_SHA256,
            HashAlgorithm::Sha384 => hmac::HMAC_SHA384,
            HashAlgorithm::Sha512 => hmac::HMAC_SHA512,
        };
        RingHmacType::Sha(hmac::Context::with_key(&hmac::Key::new(algorithm, key)))
    }

    fn ecdsa_sign(
        &self,
        _curve: EllipticCurve,
        _private_key_der: &[u8],
        _digest: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn ecdsa_verify(
        &self,
        _curve: EllipticCurve,
        _public_key_sec1: &[u8],
        _signature: &[u8],
        _digest: &[u8],
    ) -> Result<bool, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn ed25519_sign(&self, _private_key_der: &[u8], _data: &[u8]) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn ed25519_verify(
        &self,
        _public_key_bytes: &[u8],
        _signature: &[u8],
        _data: &[u8],
    ) -> Result<bool, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn rsa_pss_sign(
        &self,
        _private_key_der: &[u8],
        _digest: &[u8],
        _salt_length: usize,
        _hash_alg: HashAlgorithm,
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn rsa_pss_verify(
        &self,
        _public_key_der: &[u8],
        _signature: &[u8],
        _digest: &[u8],
        _salt_length: usize,
        _hash_alg: HashAlgorithm,
    ) -> Result<bool, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn rsa_pkcs1v15_sign(
        &self,
        _private_key_der: &[u8],
        _digest: &[u8],
        _hash_alg: HashAlgorithm,
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn rsa_pkcs1v15_verify(
        &self,
        _public_key_der: &[u8],
        _signature: &[u8],
        _digest: &[u8],
        _hash_alg: HashAlgorithm,
    ) -> Result<bool, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn rsa_oaep_encrypt(
        &self,
        _public_key_der: &[u8],
        _data: &[u8],
        _hash_alg: HashAlgorithm,
        _label: Option<&[u8]>,
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn rsa_oaep_decrypt(
        &self,
        _private_key_der: &[u8],
        _data: &[u8],
        _hash_alg: HashAlgorithm,
        _label: Option<&[u8]>,
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn ecdh_derive_bits(
        &self,
        _curve: EllipticCurve,
        _private_key_der: &[u8],
        _public_key_sec1: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn x25519_derive_bits(
        &self,
        _private_key: &[u8],
        _public_key: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn aes_encrypt(
        &self,
        _mode: AesMode,
        _key: &[u8],
        _iv: &[u8],
        _data: &[u8],
        _additional_data: Option<&[u8]>,
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn aes_decrypt(
        &self,
        _mode: AesMode,
        _key: &[u8],
        _iv: &[u8],
        _data: &[u8],
        _additional_data: Option<&[u8]>,
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn aes_kw_wrap(&self, _kek: &[u8], _key: &[u8]) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn aes_kw_unwrap(&self, _kek: &[u8], _wrapped_key: &[u8]) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn hkdf_derive_key(
        &self,
        _key: &[u8],
        _salt: &[u8],
        _info: &[u8],
        _length: usize,
        _hash_alg: HashAlgorithm,
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn pbkdf2_derive_key(
        &self,
        _password: &[u8],
        _salt: &[u8],
        _iterations: u32,
        _length: usize,
        _hash_alg: HashAlgorithm,
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn generate_aes_key(&self, _length_bits: u16) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn generate_hmac_key(
        &self,
        _hash_alg: HashAlgorithm,
        _length_bits: u16,
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn generate_ec_key(&self, _curve: EllipticCurve) -> Result<(Vec<u8>, Vec<u8>), CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn generate_ed25519_key(&self) -> Result<(Vec<u8>, Vec<u8>), CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn generate_x25519_key(&self) -> Result<(Vec<u8>, Vec<u8>), CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn generate_rsa_key(
        &self,
        _modulus_length: u32,
        _public_exponent: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>), CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }

    fn import_rsa_public_key_pkcs1(
        &self,
        _der: &[u8],
    ) -> Result<super::RsaImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn import_rsa_private_key_pkcs1(
        &self,
        _der: &[u8],
    ) -> Result<super::RsaImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn import_rsa_public_key_spki(
        &self,
        _der: &[u8],
    ) -> Result<super::RsaImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn import_rsa_private_key_pkcs8(
        &self,
        _der: &[u8],
    ) -> Result<super::RsaImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn export_rsa_public_key_pkcs1(&self, _key_data: &[u8]) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn export_rsa_public_key_spki(&self, _key_data: &[u8]) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn export_rsa_private_key_pkcs8(&self, _key_data: &[u8]) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn import_ec_public_key_sec1(
        &self,
        _data: &[u8],
        _curve: EllipticCurve,
    ) -> Result<super::EcImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn import_ec_public_key_spki(&self, _der: &[u8]) -> Result<super::EcImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn import_ec_private_key_pkcs8(
        &self,
        _der: &[u8],
    ) -> Result<super::EcImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn import_ec_private_key_sec1(
        &self,
        _data: &[u8],
        _curve: EllipticCurve,
    ) -> Result<super::EcImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn export_ec_public_key_sec1(
        &self,
        _key_data: &[u8],
        _curve: EllipticCurve,
        _is_private: bool,
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn export_ec_public_key_spki(
        &self,
        _key_data: &[u8],
        _curve: EllipticCurve,
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn export_ec_private_key_pkcs8(
        &self,
        _key_data: &[u8],
        _curve: EllipticCurve,
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn import_okp_public_key_raw(
        &self,
        _data: &[u8],
    ) -> Result<super::OkpImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn import_okp_public_key_spki(
        &self,
        _der: &[u8],
        _expected_oid: &[u8],
    ) -> Result<super::OkpImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn import_okp_private_key_pkcs8(
        &self,
        _der: &[u8],
        _expected_oid: &[u8],
    ) -> Result<super::OkpImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn export_okp_public_key_raw(
        &self,
        _key_data: &[u8],
        _is_private: bool,
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn export_okp_public_key_spki(
        &self,
        _key_data: &[u8],
        _oid: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn export_okp_private_key_pkcs8(
        &self,
        _key_data: &[u8],
        _oid: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn import_rsa_jwk(
        &self,
        _jwk: super::RsaJwkImport<'_>,
    ) -> Result<super::RsaImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn export_rsa_jwk(
        &self,
        _key_data: &[u8],
        _is_private: bool,
    ) -> Result<super::RsaJwkExport, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn import_ec_jwk(
        &self,
        _jwk: super::EcJwkImport<'_>,
        _curve: EllipticCurve,
    ) -> Result<super::EcImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn export_ec_jwk(
        &self,
        _key_data: &[u8],
        _curve: EllipticCurve,
        _is_private: bool,
    ) -> Result<super::EcJwkExport, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn import_okp_jwk(
        &self,
        _jwk: super::OkpJwkImport<'_>,
        _is_ed25519: bool,
    ) -> Result<super::OkpImportResult, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
    fn export_okp_jwk(
        &self,
        _key_data: &[u8],
        _is_private: bool,
        _is_ed25519: bool,
    ) -> Result<super::OkpJwkExport, CryptoError> {
        Err(CryptoError::UnsupportedAlgorithm)
    }
}
