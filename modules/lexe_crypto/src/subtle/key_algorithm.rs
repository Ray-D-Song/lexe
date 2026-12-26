// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#![allow(clippy::uninlined_format_args)]

use std::rc::Rc;

#[cfg(feature = "_subtle-full")]
use der::{asn1::OctetStringRef, Decode, Encode};
#[cfg(feature = "_subtle-full")]
use lexe_encoding::bytes_from_b64_url_safe;
use lexe_utils::{bytes::ObjectBytes, object::ObjectExt, result::ResultExt, str_enum};
#[cfg(feature = "_subtle-full")]
use pkcs8::PrivateKeyInfoRef;
use rquickjs::{
    atom::PredefinedAtom, Array, Ctx, Exception, FromJs, Object, Result, TypedArray, Value,
};
#[cfg(feature = "_subtle-full")]
use spki::{AlgorithmIdentifier, ObjectIdentifier};

use crate::hash::HashAlgorithm;

#[cfg(feature = "_subtle-full")]
use super::algorithm_mismatch_error;
use super::{
    algorithm_not_supported_error, crypto_key::KeyKind, to_name_and_maybe_object, EllipticCurve,
};

#[derive(Clone, Copy, PartialEq)]
pub enum KeyUsage {
    //7 values, can be max 255 (u8) 0b11111111
    Encrypt,
    Decrypt,
    WrapKey,
    UnwrapKey,
    Sign,
    Verify,
    DeriveKey,
    DeriveBits,
}

impl TryFrom<&str> for KeyUsage {
    type Error = String;

    fn try_from(s: &str) -> std::result::Result<Self, Self::Error> {
        Ok(match s {
            "encrypt" => KeyUsage::Encrypt,
            "decrypt" => KeyUsage::Decrypt,
            "wrapKey" => KeyUsage::WrapKey,
            "unwrapKey" => KeyUsage::UnwrapKey,
            "sign" => KeyUsage::Sign,
            "verify" => KeyUsage::Verify,
            "deriveKey" => KeyUsage::DeriveKey,
            "deriveBits" => KeyUsage::DeriveBits,
            _ => return Err(["Invalid key usage: ", s].concat()),
        })
    }
}

impl KeyUsage {
    fn classify_and_check_usages<'js>(
        ctx: &Ctx<'js>,
        key_usage_algorithm: KeyUsageAlgorithm,
        key_usages: &Array<'js>,
        private_usages: &mut Vec<String>,
        public_usages: &mut Vec<String>,
        kind: Option<&KeyKind>,
    ) -> Result<()> {
        let (mut private_usages_mask, mut public_usages_mask) = key_usage_algorithm.masks();

        match kind {
            Some(KeyKind::Private) => public_usages_mask = 0,
            Some(KeyKind::Secret) | Some(KeyKind::Public) => private_usages_mask = 0,
            None => {},
        };

        let allowed_usages = private_usages_mask | public_usages_mask;

        let mut generated_public_usages = Vec::with_capacity(4);
        let mut generated_private_usages = Vec::with_capacity(4);

        let mut has_any_usages = false;

        for usage in key_usages.iter::<String>() {
            has_any_usages = true;
            let value = usage?;
            let usage = KeyUsage::try_from(value.as_str()).or_throw(ctx)?;
            let usage = usage.mask();
            if allowed_usages & usage != usage {
                let message = match key_usage_algorithm {
                    KeyUsageAlgorithm::Hmac => "Unsupported key usage for an HMAC key",
                    _ => "Unsupported key usage",
                };
                return Err(super::dom_error(ctx, "SyntaxError", message));
            }

            if private_usages_mask == public_usages_mask {
                generated_private_usages.push(value.clone());
                generated_public_usages.push(value);
            } else if private_usages_mask & usage == usage {
                generated_private_usages.push(value);
            } else if public_usages_mask & usage == usage {
                generated_public_usages.push(value);
            }
        }

        *private_usages = generated_private_usages;
        *public_usages = generated_public_usages;

        if !has_any_usages && kind == Some(&KeyKind::Public) {
            return Ok(());
        }
        if !has_any_usages {
            return Err(super::dom_error(
                ctx,
                "SyntaxError",
                match kind {
                    Some(KeyKind::Private) => {
                        "Usages cannot be empty when importing a private key."
                    },
                    Some(KeyKind::Secret) => "Usages cannot be empty when importing a secret key.",
                    _ => "Usages cannot be empty when creating a key.",
                },
            ));
        }

        if private_usages_mask > 0 && private_usages.is_empty() {
            return Err(Exception::throw_message(
                ctx,
                "No required private key usages provided",
            ));
        }

        if private_usages != public_usages {
            let valid_usage = match kind {
                Some(KeyKind::Secret) | Some(KeyKind::Public) => {
                    private_usages.is_empty() && !public_usages.is_empty()
                },
                Some(KeyKind::Private) => !private_usages.is_empty() && public_usages.is_empty(),
                None => true,
            };

            if !valid_usage {
                return Err(Exception::throw_message(ctx, "Invalid key usage"));
            }
        }

        Ok(())
    }

    const fn mask(self) -> u16 {
        1 << self as u16
    }
}

#[repr(u16)]
#[derive(Clone, Copy)]
pub enum KeyUsageAlgorithm {
    //single mask algorithms (symmetric)
    AesKw = KeyUsage::WrapKey.mask() | KeyUsage::UnwrapKey.mask(),
    //all non-KW AES
    Symmetric = (KeyUsage::Encrypt.mask())
        | (KeyUsage::Decrypt.mask())
        | (KeyUsage::WrapKey.mask())
        | (KeyUsage::UnwrapKey.mask()),

    Hmac = (KeyUsage::Sign.mask()) | (KeyUsage::Verify.mask()),

    //two mask algorithms (asymmetric) - use high bits as for private, low bits for public
    // HKDF and PBKDF2 use a secret key. ECDH and X25519/X448 only
    // authorize derivation on the private half of a pair.
    Derive = KeyUsage::DeriveKey.mask() | KeyUsage::DeriveBits.mask(),
    Agreement = (KeyUsage::DeriveKey.mask() | KeyUsage::DeriveBits.mask()) << 8,

    RsaOaep = ((KeyUsage::Decrypt.mask() | KeyUsage::UnwrapKey.mask()) << 8) //private
    | KeyUsage::Encrypt.mask() | KeyUsage::WrapKey.mask(), //public

    //ECDSA, ED25519, all non-OEAP RSA
    Sign = (KeyUsage::Sign.mask() << 8) //private
        | KeyUsage::Verify.mask(), //public
}
impl KeyUsageAlgorithm {
    fn masks(&self) -> (u16, u16) {
        let value = *self as u16;
        let private_mask = value >> 8;
        let public_mask = value & 0xFF;
        (private_mask, public_mask)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Argon2Variant {
    Argon2d,
    Argon2i,
    Argon2id,
}

#[derive(Debug, Clone)]
pub enum KeyDerivation {
    Hkdf {
        hash: HashAlgorithm,
        salt: Box<[u8]>,
        info: Box<[u8]>,
    },
    Pbkdf2 {
        hash: HashAlgorithm,
        salt: Box<[u8]>,
        iterations: u32,
    },
    Argon2 {
        variant: Argon2Variant,
        nonce: Box<[u8]>,
        parallelization: u32,
        memory: u32,
        passes: u32,
        version: u8,
        secret_value: Option<Box<[u8]>>,
        associated_data: Option<Box<[u8]>>,
    },
}

impl KeyDerivation {
    pub fn for_argon2_object<'js>(
        ctx: &Ctx<'js>,
        obj: Object<'js>,
        variant: Argon2Variant,
    ) -> Result<Self> {
        let nonce = obj
            .get_required::<_, ObjectBytes>("nonce", "algorithm")?
            .into_bytes(ctx)?
            .into_boxed_slice();
        let parallelization: u32 = obj.get_required("parallelization", "algorithm")?;
        let memory: u32 = obj.get_required("memory", "algorithm")?;
        let passes: u32 = obj.get_required("passes", "algorithm")?;
        let version = obj.get_optional::<_, u8>("version")?.unwrap_or(0x13);
        let secret_value = obj
            .get_optional::<_, ObjectBytes>("secretValue")?
            .map(|b| b.into_bytes(ctx))
            .transpose()?
            .map(|v| v.into_boxed_slice());
        let associated_data = obj
            .get_optional::<_, ObjectBytes>("associatedData")?
            .map(|b| b.into_bytes(ctx))
            .transpose()?
            .map(|v| v.into_boxed_slice());
        Ok(KeyDerivation::Argon2 {
            variant,
            nonce,
            parallelization,
            memory,
            passes,
            version,
            secret_value,
            associated_data,
        })
    }

    pub fn for_hkdf_object<'js>(ctx: &Ctx<'js>, obj: Object<'js>) -> Result<Self> {
        let hash = extract_sha_hash(ctx, &obj)?;

        let salt = super::required_option::<super::InputBytes>(&obj, "salt")?
            .0
            .into_boxed_slice();

        let info = super::required_option::<super::InputBytes>(&obj, "info")?
            .0
            .into_boxed_slice();

        Ok(KeyDerivation::Hkdf { hash, salt, info })
    }

    pub fn for_pbkf2_object<'js>(ctx: &&Ctx<'js>, obj: Object<'js>) -> Result<Self> {
        let hash = extract_sha_hash(ctx, &obj)?;

        let salt = super::required_option::<super::InputBytes>(&obj, "salt")?
            .0
            .into_boxed_slice();

        let iterations = obj.get_required("iterations", "algorithm")?;
        Ok(KeyDerivation::Pbkdf2 {
            hash,
            salt,
            iterations,
        })
    }
}

#[derive(Debug, Clone)]
pub enum EcAlgorithm {
    Ecdh,
    Ecdsa,
}

#[derive(Debug, Clone)]
pub enum KeyAlgorithm {
    Aes {
        length: u16,
    },
    Ec {
        curve: EllipticCurve,
        algorithm: EcAlgorithm,
    },
    X25519,
    X448,
    Ed25519,
    Ed448,
    ChaCha20Poly1305,
    Hmac {
        hash: HashAlgorithm,
        length: u32,
    },
    Rsa {
        modulus_length: u32,
        public_exponent: Rc<Box<[u8]>>,
        hash: HashAlgorithm,
    },
    Derive(KeyDerivation),
    HkdfImport,
    Pbkdf2Import,
    Argon2Import(Argon2Variant),
}

pub enum KeyFormat {
    Jwk,
    Raw,
    Spki,
    Pkcs8,
}

str_enum!(KeyFormat, Jwk => "jwk", Raw => "raw", Spki => "spki", Pkcs8 => "pkcs8");

impl<'js> FromJs<'js> for KeyFormat {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        if let Some(string) = value.as_string() {
            let string = string.to_string()?;
            match string.as_str() {
                "jwk" => return Ok(KeyFormat::Jwk),
                "raw" => return Ok(KeyFormat::Raw),
                "spki" => return Ok(KeyFormat::Spki),
                "pkcs8" => return Ok(KeyFormat::Pkcs8),
                _ => {},
            };
        }
        let value = rquickjs::Coerced::<String>::from_js(ctx, value)?.0;
        Err(lexe_utils::error::with_code(
            ctx,
            Exception::throw_type(
                ctx,
                &format!("'{value}' is not a valid enum value of type KeyFormat"),
            ),
            "ERR_INVALID_ARG_VALUE",
        ))
    }
}

pub enum KeyFormatData<'js> {
    Jwk(Object<'js>),
    Raw(ObjectBytes<'js>),
    Spki(ObjectBytes<'js>),
    Pkcs8(ObjectBytes<'js>),
}

pub enum KeyAlgorithmMode<'a, 'js> {
    Import {
        format: KeyFormatData<'js>,
        kind: &'a mut KeyKind,
        data: &'a mut Vec<u8>,
    },
    Generate,
    Derive,
}

pub struct KeyAlgorithmWithUsages {
    pub name: String,
    pub algorithm: KeyAlgorithm,
    pub public_usages: Vec<String>,
    pub private_usages: Vec<String>,
}

fn from_ed25519<'js>(
    ctx: &Ctx<'js>,
    mode: KeyAlgorithmMode<'_, 'js>,
    algorithm_name: &str,
    usages: &Array<'js>,
    private_usages: &mut Vec<String>,
    public_usages: &mut Vec<String>,
) -> Result<KeyAlgorithm> {
    #[cfg(feature = "_subtle-full")]
    #[inline]
    fn import<'js>(
        ctx: &Ctx<'js>,
        mode: KeyAlgorithmMode<'_, 'js>,
        algorithm_name: &str,
    ) -> Result<Option<KeyKind>> {
        if let KeyAlgorithmMode::Import { format, kind, data } = mode {
            import_okp_key(
                ctx,
                format,
                kind,
                data,
                const_oid::db::rfc8410::ID_ED_25519,
                algorithm_name,
            )?;
            Ok(Some(*kind))
        } else {
            Ok(None)
        }
    }

    #[cfg(not(feature = "_subtle-full"))]
    #[inline]
    fn import<'js>(
        _ctx: &Ctx<'js>,
        _mode: KeyAlgorithmMode<'_, 'js>,
        _algorithm_name: &str,
    ) -> Result<Option<KeyKind>> {
        Ok(None)
    }

    let key_kind = import(ctx, mode, algorithm_name)?;
    KeyUsage::classify_and_check_usages(
        ctx,
        KeyUsageAlgorithm::Sign,
        usages,
        private_usages,
        public_usages,
        key_kind.as_ref(),
    )?;
    Ok(KeyAlgorithm::Ed25519)
}

fn from_ed448<'js>(
    ctx: &Ctx<'js>,
    #[allow(unused_variables)] mode: KeyAlgorithmMode<'_, 'js>,
    #[allow(unused_variables)] algorithm_name: &str,
    usages: &Array<'js>,
    private_usages: &mut Vec<String>,
    public_usages: &mut Vec<String>,
) -> Result<KeyAlgorithm> {
    #[cfg(feature = "_subtle-full")]
    let key_kind = if let KeyAlgorithmMode::Import { format, kind, data } = mode {
        import_okp_key(
            ctx,
            format,
            kind,
            data,
            const_oid::db::rfc8410::ID_ED_448,
            algorithm_name,
        )?;
        Some(*kind)
    } else {
        None
    };
    #[cfg(not(feature = "_subtle-full"))]
    let key_kind: Option<KeyKind> = None;

    KeyUsage::classify_and_check_usages(
        ctx,
        KeyUsageAlgorithm::Sign,
        usages,
        private_usages,
        public_usages,
        key_kind.as_ref(),
    )?;
    Ok(KeyAlgorithm::Ed448)
}

fn from_x25519<'js>(
    ctx: &Ctx<'js>,
    mode: KeyAlgorithmMode<'_, 'js>,
    algorithm_name: &str,
    usages: &Array<'js>,
    private_usages: &mut Vec<String>,
    public_usages: &mut Vec<String>,
) -> Result<KeyAlgorithm> {
    #[cfg(feature = "_subtle-full")]
    #[inline]
    fn import<'js>(
        ctx: &Ctx<'js>,
        mode: KeyAlgorithmMode<'_, 'js>,
        algorithm_name: &str,
    ) -> Result<Option<KeyKind>> {
        if let KeyAlgorithmMode::Import { format, kind, data } = mode {
            import_okp_key(
                ctx,
                format,
                kind,
                data,
                const_oid::db::rfc8410::ID_X_25519,
                algorithm_name,
            )?;
            Ok(Some(*kind))
        } else {
            Ok(None)
        }
    }

    #[cfg(not(feature = "_subtle-full"))]
    #[inline]
    fn import<'js>(
        _ctx: &Ctx<'js>,
        _mode: KeyAlgorithmMode<'_, 'js>,
        _algorithm_name: &str,
    ) -> Result<Option<KeyKind>> {
        Ok(None)
    }

    let key_kind = import(ctx, mode, algorithm_name)?;
    KeyUsage::classify_and_check_usages(
        ctx,
        KeyUsageAlgorithm::Agreement,
        usages,
        private_usages,
        public_usages,
        key_kind.as_ref(),
    )?;
    Ok(KeyAlgorithm::X25519)
}

fn from_x448<'js>(
    ctx: &Ctx<'js>,
    #[allow(unused_variables)] mode: KeyAlgorithmMode<'_, 'js>,
    #[allow(unused_variables)] algorithm_name: &str,
    usages: &Array<'js>,
    private_usages: &mut Vec<String>,
    public_usages: &mut Vec<String>,
) -> Result<KeyAlgorithm> {
    #[cfg(feature = "_subtle-full")]
    let key_kind = if let KeyAlgorithmMode::Import { format, kind, data } = mode {
        import_okp_key(
            ctx,
            format,
            kind,
            data,
            const_oid::db::rfc8410::ID_X_448,
            algorithm_name,
        )?;
        Some(*kind)
    } else {
        None
    };
    #[cfg(not(feature = "_subtle-full"))]
    let key_kind: Option<KeyKind> = None;

    KeyUsage::classify_and_check_usages(
        ctx,
        KeyUsageAlgorithm::Agreement,
        usages,
        private_usages,
        public_usages,
        key_kind.as_ref(),
    )?;
    Ok(KeyAlgorithm::X448)
}

fn from_chacha20_poly1305<'js>(
    ctx: &Ctx<'js>,
    #[allow(unused_variables)] mode: KeyAlgorithmMode<'_, 'js>,
    usages: &Array<'js>,
    private_usages: &mut Vec<String>,
    public_usages: &mut Vec<String>,
) -> Result<KeyAlgorithm> {
    #[cfg(feature = "_subtle-full")]
    let key_kind = if let KeyAlgorithmMode::Import { format, kind, data } = mode {
        match format {
            KeyFormatData::Raw(bytes) => {
                let raw = bytes.into_bytes(ctx)?;
                if raw.len() != 32 {
                    return Err(Exception::throw_type(
                        ctx,
                        "ChaCha20-Poly1305 key must be 256 bits (32 bytes)",
                    ));
                }
                *data = raw;
            },
            KeyFormatData::Jwk(obj) => {
                let kty: String = obj.get_required("kty", "keyData")?;
                if kty != "oct" {
                    return algorithm_mismatch_error(ctx, "ChaCha20-Poly1305");
                }
                if let Some(alg) = obj.get_optional::<_, String>("alg")? {
                    if alg != "C20P" {
                        return algorithm_mismatch_error(ctx, "ChaCha20-Poly1305");
                    }
                }
                let k: String = obj.get_required("k", "keyData")?;
                let raw = bytes_from_b64_url_safe(k.as_bytes()).or_throw(ctx)?;
                if raw.len() != 32 {
                    return Err(Exception::throw_type(
                        ctx,
                        "ChaCha20-Poly1305 key must be 256 bits (32 bytes)",
                    ));
                }
                *data = raw;
            },
            _ => {
                return Err(Exception::throw_message(
                    ctx,
                    "ChaCha20-Poly1305 only supports 'raw' and 'jwk' key formats",
                ));
            },
        }
        *kind = KeyKind::Secret;
        Some(*kind)
    } else {
        None
    };
    #[cfg(not(feature = "_subtle-full"))]
    let key_kind: Option<KeyKind> = None;

    KeyUsage::classify_and_check_usages(
        ctx,
        KeyUsageAlgorithm::Symmetric,
        usages,
        private_usages,
        public_usages,
        key_kind.as_ref(),
    )?;
    Ok(KeyAlgorithm::ChaCha20Poly1305)
}

#[allow(clippy::too_many_arguments)]
fn from_argon2<'js>(
    ctx: &Ctx<'js>,
    mode: KeyAlgorithmMode<'_, 'js>,
    obj: std::result::Result<Object<'js>, &str>,
    #[allow(unused_variables)] algorithm_name: &str,
    variant: Argon2Variant,
    usages: &Array<'js>,
    private_usages: &mut Vec<String>,
    public_usages: &mut Vec<String>,
) -> Result<KeyAlgorithm> {
    #[cfg(feature = "_subtle-full")]
    let (algorithm, key_kind) = match mode {
        KeyAlgorithmMode::Import { format, kind, data } => {
            import_derive_key(ctx, format, kind, data, algorithm_name)?;
            (KeyAlgorithm::Argon2Import(variant), Some(*kind))
        },
        KeyAlgorithmMode::Derive => {
            let obj = obj.or_throw(ctx)?;
            (
                KeyAlgorithm::Derive(KeyDerivation::for_argon2_object(ctx, obj, variant)?),
                None,
            )
        },
        _ => return algorithm_not_supported_error(ctx),
    };
    #[cfg(not(feature = "_subtle-full"))]
    let (algorithm, key_kind) = match mode {
        KeyAlgorithmMode::Derive => {
            let obj = obj.or_throw(ctx)?;
            (
                KeyAlgorithm::Derive(KeyDerivation::for_argon2_object(ctx, obj, variant)?),
                None,
            )
        },
        _ => return algorithm_not_supported_error(ctx),
    };

    KeyUsage::classify_and_check_usages(
        ctx,
        KeyUsageAlgorithm::Derive,
        usages,
        private_usages,
        public_usages,
        key_kind.as_ref(),
    )?;
    Ok(algorithm)
}

fn from_aes<'js>(
    ctx: &Ctx<'js>,
    mode: KeyAlgorithmMode<'_, 'js>,
    obj: std::result::Result<Object<'js>, &str>,
    algorithm_name: &str,
    usages: &Array<'js>,
    private_usages: &mut Vec<String>,
    public_usages: &mut Vec<String>,
) -> Result<KeyAlgorithm> {
    #[cfg(feature = "_subtle-full")]
    #[inline]
    fn import<'js>(
        ctx: &Ctx<'js>,
        mode: KeyAlgorithmMode<'_, 'js>,
        obj: std::result::Result<Object<'js>, &str>,
        algorithm_name: &str,
    ) -> Result<(u16, Option<KeyKind>)> {
        if let KeyAlgorithmMode::Import { data, format, kind } = mode {
            let length =
                import_symmetric_key(ctx, format, kind, data, algorithm_name, None)? as u16;
            Ok((length, Some(*kind)))
        } else {
            let length: u16 = obj.or_throw(ctx)?.get_required("length", "algorithm")?;
            Ok((length, None))
        }
    }

    #[cfg(not(feature = "_subtle-full"))]
    #[inline]
    fn import<'js>(
        ctx: &Ctx<'js>,
        _mode: KeyAlgorithmMode<'_, 'js>,
        obj: std::result::Result<Object<'js>, &str>,
        _algorithm_name: &str,
    ) -> Result<(u16, Option<KeyKind>)> {
        let length: u16 = obj.or_throw(ctx)?.get_required("length", "algorithm")?;
        Ok((length, None))
    }

    let (length, key_kind) = import(ctx, mode, obj, algorithm_name)?;

    if !matches!(length, 128 | 192 | 256) {
        return Err(Exception::throw_message(
            ctx,
            &format!(
                "Algorithm 'length' must be one of: 128, 192, or 256 = {}",
                length
            ),
        ));
    }

    KeyUsage::classify_and_check_usages(
        ctx,
        if algorithm_name == "AES-KW" {
            KeyUsageAlgorithm::AesKw
        } else {
            KeyUsageAlgorithm::Symmetric
        },
        usages,
        private_usages,
        public_usages,
        key_kind.as_ref(),
    )?;

    Ok(KeyAlgorithm::Aes { length })
}

fn from_hmac<'js>(
    ctx: &Ctx<'js>,
    mode: KeyAlgorithmMode<'_, 'js>,
    obj: std::result::Result<Object<'js>, &str>,
    algorithm_name: &str,
    usages: &Array<'js>,
    private_usages: &mut Vec<String>,
    public_usages: &mut Vec<String>,
) -> Result<KeyAlgorithm> {
    let obj = obj.or_throw(ctx)?;
    let hash = extract_sha_hash(ctx, &obj)?;
    let requested: Option<u32> = obj.get_optional("length")?;
    let mut length = requested.unwrap_or_default();

    #[cfg(feature = "_subtle-full")]
    #[inline]
    fn import<'js>(
        ctx: &Ctx<'js>,
        mode: KeyAlgorithmMode<'_, 'js>,
        algorithm_name: &str,
        hash: &HashAlgorithm,
        length: &mut u32,
    ) -> Result<Option<KeyKind>> {
        if let KeyAlgorithmMode::Import { data, format, kind } = mode {
            let data_length =
                import_symmetric_key(ctx, format, kind, data, algorithm_name, Some(hash))?;
            if *length != 0 && *length % 8 == 0 && *length as usize != data_length {
                return Err(super::dom_error(ctx, "DataError", "Invalid key length"));
            }
            if *length == 0 {
                *length = u32::try_from(data_length)
                    .map_err(|_| super::dom_error(ctx, "DataError", "Invalid key length"))?;
            }
            Ok(Some(*kind))
        } else {
            Ok(None)
        }
    }

    #[cfg(not(feature = "_subtle-full"))]
    #[inline]
    fn import<'js>(
        _ctx: &Ctx<'js>,
        _mode: KeyAlgorithmMode<'_, 'js>,
        _algorithm_name: &str,
        _hash: &HashAlgorithm,
        _length: &mut u32,
    ) -> Result<Option<KeyKind>> {
        Ok(None)
    }

    let key_kind = import(ctx, mode, algorithm_name, &hash, &mut length)?;
    if key_kind.is_some() {
        if requested == Some(0) || length == 0 {
            return Err(super::dom_error(
                ctx,
                "DataError",
                "Zero-length key is not supported",
            ));
        }
        if length % 8 != 0 {
            return Err(super::dom_error(
                ctx,
                "NotSupportedError",
                "Unsupported algorithm.length",
            ));
        }
    }

    KeyUsage::classify_and_check_usages(
        ctx,
        KeyUsageAlgorithm::Hmac,
        usages,
        private_usages,
        public_usages,
        key_kind.as_ref(),
    )?;

    Ok(KeyAlgorithm::Hmac { hash, length })
}

fn from_rsa<'js>(
    ctx: &Ctx<'js>,
    mode: KeyAlgorithmMode<'_, 'js>,
    obj: std::result::Result<Object<'js>, &str>,
    algorithm_name: &str,
    usages: &Array<'js>,
    private_usages: &mut Vec<String>,
    public_usages: &mut Vec<String>,
) -> Result<KeyAlgorithm> {
    let obj = obj.or_throw(ctx)?;
    let hash = extract_sha_hash(ctx, &obj)?;

    #[cfg(feature = "_subtle-full")]
    #[inline]
    fn import<'js>(
        ctx: &Ctx<'js>,
        mode: KeyAlgorithmMode<'_, 'js>,
        obj: &Object<'js>,
        algorithm_name: &str,
        hash: &HashAlgorithm,
    ) -> Result<(u32, Box<[u8]>, Option<KeyKind>)> {
        if let KeyAlgorithmMode::Import { format, kind, data } = mode {
            let (mod_length, exp) = import_rsa_key(ctx, format, kind, data, algorithm_name, hash)?;
            Ok((mod_length, exp, Some(*kind)))
        } else {
            let modulus_length = obj.get_required("modulusLength", "algorithm")?;
            let public_exponent: TypedArray<u8> =
                obj.get_required("publicExponent", "algorithm")?;
            let public_exponent = public_exponent
                .as_bytes()
                .ok_or_else(|| Exception::throw_message(ctx, "Array buffer has been detached"))?
                .to_owned()
                .into_boxed_slice();
            Ok((modulus_length, public_exponent, None))
        }
    }

    #[cfg(not(feature = "_subtle-full"))]
    #[inline]
    fn import<'js>(
        ctx: &Ctx<'js>,
        _mode: KeyAlgorithmMode<'_, 'js>,
        obj: &Object<'js>,
        _algorithm_name: &str,
        _hash: &HashAlgorithm,
    ) -> Result<(u32, Box<[u8]>, Option<KeyKind>)> {
        let modulus_length = obj.get_required("modulusLength", "algorithm")?;
        let public_exponent: TypedArray<u8> = obj.get_required("publicExponent", "algorithm")?;
        let public_exponent = public_exponent
            .as_bytes()
            .ok_or_else(|| Exception::throw_message(ctx, "Array buffer has been detached"))?
            .to_owned()
            .into_boxed_slice();
        Ok((modulus_length, public_exponent, None))
    }

    let (modulus_length, public_exponent, key_kind) =
        import(ctx, mode, &obj, algorithm_name, &hash)?;

    if key_kind == Some(KeyKind::Private) && usages.is_empty() {
        return Err(super::dom_error(
            ctx,
            "SyntaxError",
            "Usages cannot be empty when importing a private key.",
        ));
    }
    if key_kind == Some(KeyKind::Public) && usages.is_empty() {
        return Ok(KeyAlgorithm::Rsa {
            modulus_length,
            public_exponent: Rc::new(public_exponent),
            hash,
        });
    }
    KeyUsage::classify_and_check_usages(
        ctx,
        if algorithm_name == "RSA-OAEP" {
            KeyUsageAlgorithm::RsaOaep
        } else {
            KeyUsageAlgorithm::Sign
        },
        usages,
        private_usages,
        public_usages,
        key_kind.as_ref(),
    )?;

    Ok(KeyAlgorithm::Rsa {
        modulus_length,
        public_exponent: Rc::new(public_exponent),
        hash,
    })
}

fn from_hkdf<'js>(
    ctx: &Ctx<'js>,
    mode: KeyAlgorithmMode<'_, 'js>,
    obj: std::result::Result<Object<'js>, &str>,
    algorithm_name: &str,
    usages: &Array<'js>,
    private_usages: &mut Vec<String>,
    public_usages: &mut Vec<String>,
) -> Result<KeyAlgorithm> {
    #[cfg(feature = "_subtle-full")]
    #[inline]
    fn import<'js>(
        ctx: &Ctx<'js>,
        mode: KeyAlgorithmMode<'_, 'js>,
        obj: std::result::Result<Object<'js>, &str>,
        algorithm_name: &str,
    ) -> Result<(KeyAlgorithm, Option<KeyKind>)> {
        match mode {
            KeyAlgorithmMode::Import { format, kind, data } => {
                import_derive_key(ctx, format, kind, data, algorithm_name)?;
                Ok((KeyAlgorithm::HkdfImport, Some(*kind)))
            },
            KeyAlgorithmMode::Derive => {
                let obj = obj.or_throw(ctx)?;
                Ok((
                    KeyAlgorithm::Derive(KeyDerivation::for_hkdf_object(ctx, obj)?),
                    None,
                ))
            },
            _ => algorithm_not_supported_error(ctx),
        }
    }

    #[cfg(not(feature = "_subtle-full"))]
    #[inline]
    fn import<'js>(
        ctx: &Ctx<'js>,
        mode: KeyAlgorithmMode<'_, 'js>,
        obj: std::result::Result<Object<'js>, &str>,
        _algorithm_name: &str,
    ) -> Result<(KeyAlgorithm, Option<KeyKind>)> {
        match mode {
            KeyAlgorithmMode::Derive => {
                let obj = obj.or_throw(ctx)?;
                Ok((
                    KeyAlgorithm::Derive(KeyDerivation::for_hkdf_object(ctx, obj)?),
                    None,
                ))
            },
            _ => algorithm_not_supported_error(ctx),
        }
    }

    let (algorithm, key_kind) = import(ctx, mode, obj, algorithm_name)?;

    KeyUsage::classify_and_check_usages(
        ctx,
        KeyUsageAlgorithm::Derive,
        usages,
        private_usages,
        public_usages,
        key_kind.as_ref(),
    )?;

    Ok(algorithm)
}

fn from_pbkdf2<'js>(
    ctx: &Ctx<'js>,
    mode: KeyAlgorithmMode<'_, 'js>,
    obj: std::result::Result<Object<'js>, &str>,
    algorithm_name: &str,
    usages: &Array<'js>,
    private_usages: &mut Vec<String>,
    public_usages: &mut Vec<String>,
) -> Result<KeyAlgorithm> {
    #[cfg(feature = "_subtle-full")]
    #[inline]
    fn import<'js>(
        ctx: &Ctx<'js>,
        mode: KeyAlgorithmMode<'_, 'js>,
        obj: std::result::Result<Object<'js>, &str>,
        algorithm_name: &str,
    ) -> Result<(KeyAlgorithm, Option<KeyKind>)> {
        match mode {
            KeyAlgorithmMode::Import { format, kind, data } => {
                import_derive_key(ctx, format, kind, data, algorithm_name)?;
                Ok((KeyAlgorithm::Pbkdf2Import, Some(*kind)))
            },
            KeyAlgorithmMode::Derive => {
                let obj = obj.or_throw(ctx)?;
                Ok((
                    KeyAlgorithm::Derive(KeyDerivation::for_pbkf2_object(&ctx, obj)?),
                    None,
                ))
            },
            _ => algorithm_not_supported_error(ctx),
        }
    }

    #[cfg(not(feature = "_subtle-full"))]
    #[inline]
    fn import<'js>(
        ctx: &Ctx<'js>,
        mode: KeyAlgorithmMode<'_, 'js>,
        obj: std::result::Result<Object<'js>, &str>,
        _algorithm_name: &str,
    ) -> Result<(KeyAlgorithm, Option<KeyKind>)> {
        match mode {
            KeyAlgorithmMode::Derive => {
                let obj = obj.or_throw(ctx)?;
                Ok((
                    KeyAlgorithm::Derive(KeyDerivation::for_pbkf2_object(&ctx, obj)?),
                    None,
                ))
            },
            _ => algorithm_not_supported_error(ctx),
        }
    }

    let (algorithm, key_kind) = import(ctx, mode, obj, algorithm_name)?;

    KeyUsage::classify_and_check_usages(
        ctx,
        KeyUsageAlgorithm::Derive,
        usages,
        private_usages,
        public_usages,
        key_kind.as_ref(),
    )?;

    Ok(algorithm)
}

impl KeyAlgorithm {
    pub fn from_js<'js>(
        ctx: &Ctx<'js>,
        mode: KeyAlgorithmMode<'_, 'js>,
        value: Value<'js>,
        usages: Array<'js>,
    ) -> Result<KeyAlgorithmWithUsages> {
        // When _subtle-full is not enabled, Import mode is not supported
        #[cfg(not(feature = "_subtle-full"))]
        if matches!(mode, KeyAlgorithmMode::Import { .. }) {
            return Err(Exception::throw_message(
                ctx,
                "Key import is not supported with this crypto provider",
            ));
        }

        let (name, obj) = to_name_and_maybe_object(ctx, value)?;
        let mut public_usages = vec![];
        let mut private_usages = vec![];
        let algorithm_name = name.as_str();
        let algorithm = match algorithm_name {
            "Ed25519" => from_ed25519(
                ctx,
                mode,
                algorithm_name,
                &usages,
                &mut private_usages,
                &mut public_usages,
            )?,
            "Ed448" => from_ed448(
                ctx,
                mode,
                algorithm_name,
                &usages,
                &mut private_usages,
                &mut public_usages,
            )?,
            "X25519" => from_x25519(
                ctx,
                mode,
                algorithm_name,
                &usages,
                &mut private_usages,
                &mut public_usages,
            )?,
            "X448" => from_x448(
                ctx,
                mode,
                algorithm_name,
                &usages,
                &mut private_usages,
                &mut public_usages,
            )?,
            "ChaCha20-Poly1305" => {
                from_chacha20_poly1305(ctx, mode, &usages, &mut private_usages, &mut public_usages)?
            },
            "Argon2d" | "Argon2i" | "Argon2id" => {
                let variant = match algorithm_name {
                    "Argon2d" => Argon2Variant::Argon2d,
                    "Argon2i" => Argon2Variant::Argon2i,
                    _ => Argon2Variant::Argon2id,
                };
                from_argon2(
                    ctx,
                    mode,
                    obj,
                    algorithm_name,
                    variant,
                    &usages,
                    &mut private_usages,
                    &mut public_usages,
                )?
            },
            "AES-CBC" | "AES-CTR" | "AES-GCM" | "AES-KW" => from_aes(
                ctx,
                mode,
                obj,
                algorithm_name,
                &usages,
                &mut private_usages,
                &mut public_usages,
            )?,
            "ECDH" => Self::from_ec(
                ctx,
                mode,
                obj,
                algorithm_name,
                EcAlgorithm::Ecdh,
                &usages,
                &mut private_usages,
                &mut public_usages,
                KeyUsageAlgorithm::Agreement,
            )?,
            "ECDSA" => Self::from_ec(
                ctx,
                mode,
                obj,
                algorithm_name,
                EcAlgorithm::Ecdsa,
                &usages,
                &mut private_usages,
                &mut public_usages,
                KeyUsageAlgorithm::Sign,
            )?,
            "HMAC" => from_hmac(
                ctx,
                mode,
                obj,
                algorithm_name,
                &usages,
                &mut private_usages,
                &mut public_usages,
            )?,
            "RSA-OAEP" | "RSA-PSS" | "RSASSA-PKCS1-v1_5" => from_rsa(
                ctx,
                mode,
                obj,
                algorithm_name,
                &usages,
                &mut private_usages,
                &mut public_usages,
            )?,
            "HKDF" => from_hkdf(
                ctx,
                mode,
                obj,
                algorithm_name,
                &usages,
                &mut private_usages,
                &mut public_usages,
            )?,
            "PBKDF2" => from_pbkdf2(
                ctx,
                mode,
                obj,
                algorithm_name,
                &usages,
                &mut private_usages,
                &mut public_usages,
            )?,
            _ => return algorithm_not_supported_error(ctx),
        };

        Ok(KeyAlgorithmWithUsages {
            name,
            algorithm,
            public_usages,
            private_usages,
        })
    }

    pub fn as_object<'js, T: AsRef<str>>(&self, ctx: &Ctx<'js>, name: T) -> Result<Object<'js>> {
        let obj = Object::new(ctx.clone())?;
        obj.set(PredefinedAtom::Name, name.as_ref())?;
        match self {
            KeyAlgorithm::Aes { length } => {
                obj.set(PredefinedAtom::Length, length)?;
            },
            KeyAlgorithm::Ec { curve, .. } => {
                obj.set("namedCurve", curve.as_str())?;
            },

            KeyAlgorithm::Hmac { hash, length } => {
                let hash_obj = create_hash_object(ctx, hash)?;
                obj.set("hash", hash_obj)?;

                obj.set(PredefinedAtom::Length, length)?;
            },
            KeyAlgorithm::Rsa {
                modulus_length,
                public_exponent,
                hash,
            } => {
                let public_exponent = public_exponent.as_ref().to_vec();
                let array = TypedArray::new(ctx.clone(), public_exponent)?;

                let hash_obj = create_hash_object(ctx, hash)?;
                obj.set("hash", hash_obj)?;

                obj.set("modulusLength", modulus_length)?;
                obj.set("publicExponent", array)?;
            },
            KeyAlgorithm::Derive(KeyDerivation::Hkdf { hash, salt, info }) => {
                let salt = TypedArray::<u8>::new(ctx.clone(), salt.to_vec())?;
                let info = TypedArray::<u8>::new(ctx.clone(), info.to_vec())?;

                obj.set("hash", hash.as_str())?;
                obj.set("salt", salt)?;
                obj.set("info", info)?;
            },
            KeyAlgorithm::Derive(KeyDerivation::Pbkdf2 {
                hash,
                salt,
                iterations,
            }) => {
                let salt = TypedArray::<u8>::new(ctx.clone(), salt.to_vec())?;
                obj.set("hash", hash.as_str())?;
                obj.set("salt", salt)?;
                obj.set("iterations", iterations)?;
            },
            _ => {},
        };
        Ok(obj)
    }

    #[allow(clippy::too_many_arguments)]
    fn from_ec<'js>(
        ctx: &Ctx<'js>,
        #[allow(unused_variables)] mode: KeyAlgorithmMode<'_, 'js>,
        obj: std::result::Result<Object<'js>, &str>,
        #[allow(unused_variables)] algorithm_name: &str,
        algorithm: EcAlgorithm,
        key_usages: &Array<'js>,
        private_usages: &mut Vec<String>,
        public_usages: &mut Vec<String>,
        key_usage_algorithm: KeyUsageAlgorithm,
    ) -> Result<KeyAlgorithm> {
        let obj = obj.or_throw(ctx)?;
        let curve_name: String = obj.get_required("namedCurve", "algorithm")?;
        let curve = EllipticCurve::try_from(curve_name.as_str()).or_throw(ctx)?;

        #[cfg(feature = "_subtle-full")]
        let key_kind = if let KeyAlgorithmMode::Import { format, kind, data } = mode {
            import_ec_key(ctx, format, kind, data, algorithm_name, &curve, &curve_name)?;
            Some(kind)
        } else {
            None
        };
        #[cfg(not(feature = "_subtle-full"))]
        let key_kind: Option<&KeyKind> = None;

        KeyUsage::classify_and_check_usages(
            ctx,
            key_usage_algorithm,
            key_usages,
            private_usages,
            public_usages,
            key_kind.as_deref(),
        )?;

        Ok(KeyAlgorithm::Ec { curve, algorithm })
    }
}

#[cfg(feature = "_subtle-full")]
fn import_derive_key<'js>(
    ctx: &Ctx<'js>,
    format: KeyFormatData<'js>,
    kind: &mut KeyKind,
    data: &mut Vec<u8>,
    algorithm_name: &str,
) -> Result<()> {
    if let KeyFormatData::Raw(object_bytes) = format {
        *data = object_bytes.into_bytes(ctx)?;
        *kind = KeyKind::Secret;
    } else {
        return Err(Exception::throw_message(
            ctx,
            &[algorithm_name, " only supports 'raw' import format"].concat(),
        ));
    }

    Ok(())
}

// Use one mapping for import and export. RSA-OAEP with SHA-1 has no suffix.
#[cfg(feature = "_subtle-full")]
pub(super) fn rsa_jwk_algorithm(ctx: &Ctx<'_>, name: &str, hash: &HashAlgorithm) -> Result<String> {
    let prefix = match name {
        "RSA-OAEP" if matches!(hash, HashAlgorithm::Sha1) => return Ok("RSA-OAEP".into()),
        "RSA-OAEP" => "RSA-OAEP-",
        "RSA-PSS" => "PS",
        "RSASSA-PKCS1-v1_5" => "RS",
        _ => return algorithm_mismatch_error(ctx, name),
    };
    Ok([prefix, hash.as_numeric_str()].concat())
}

#[cfg(feature = "_subtle-full")]
fn import_rsa_key<'js>(
    ctx: &Ctx<'js>,
    format: KeyFormatData<'js>,
    kind: &mut KeyKind,
    data: &mut Vec<u8>,
    algorithm_name: &str,
    hash: &HashAlgorithm,
) -> Result<(u32, Box<[u8]>)> {
    use crate::{
        provider::{CryptoProvider, RsaJwkImport},
        CRYPTO_PROVIDER,
    };

    let validate_oid = |other_oid: const_oid::ObjectIdentifier| -> Result<()> {
        if other_oid != const_oid::db::rfc5912::RSA_ENCRYPTION {
            return Err(super::dom_error(ctx, "DataError", "Invalid key type"));
        }
        Ok(())
    };

    let (modulus_length, public_exponent) = match format {
        KeyFormatData::Jwk(object) => {
            let invalid = || super::dom_error(ctx, "DataError", "Invalid keyData");
            let kty = object.get_optional::<_, String>("kty")?;
            if kty.as_deref() != Some("RSA") {
                return Err(invalid());
            }
            if let Some(usage) = object.get_optional::<_, String>("use")? {
                let expected = if algorithm_name == "RSA-OAEP" {
                    "enc"
                } else {
                    "sig"
                };
                if usage != expected {
                    return Err(super::dom_error(
                        ctx,
                        "DataError",
                        "Invalid JWK \"use\" Parameter",
                    ));
                }
            }
            if let Some(alg) = object.get_optional::<_, String>("alg")? {
                if alg != rsa_jwk_algorithm(ctx, algorithm_name, hash)? {
                    return Err(super::dom_error(
                        ctx,
                        "DataError",
                        "JWK \"alg\" does not match the requested algorithm",
                    ));
                }
            }
            let n: String = object.get_optional("n")?.ok_or_else(invalid)?;
            let e: String = object.get_optional("e")?.ok_or_else(invalid)?;
            let n_bytes = bytes_from_b64_url_safe(n.as_bytes()).or_throw(ctx)?;
            let e_bytes = bytes_from_b64_url_safe(e.as_bytes()).or_throw(ctx)?;

            let result = if let Some(d) = object.get_optional::<_, String>("d")? {
                let p: String = object.get_required("p", "keyData")?;
                let q: String = object.get_required("q", "keyData")?;
                let dp: String = object.get_required("dp", "keyData")?;
                let dq: String = object.get_required("dq", "keyData")?;
                let qi: String = object.get_required("qi", "keyData")?;

                let d_bytes = bytes_from_b64_url_safe(d.as_bytes()).or_throw(ctx)?;
                let p_bytes = bytes_from_b64_url_safe(p.as_bytes()).or_throw(ctx)?;
                let q_bytes = bytes_from_b64_url_safe(q.as_bytes()).or_throw(ctx)?;
                let dp_bytes = bytes_from_b64_url_safe(dp.as_bytes()).or_throw(ctx)?;
                let dq_bytes = bytes_from_b64_url_safe(dq.as_bytes()).or_throw(ctx)?;
                let qi_bytes = bytes_from_b64_url_safe(qi.as_bytes()).or_throw(ctx)?;

                let jwk = RsaJwkImport {
                    n: &n_bytes,
                    e: &e_bytes,
                    d: Some(&d_bytes),
                    p: Some(&p_bytes),
                    q: Some(&q_bytes),
                    dp: Some(&dp_bytes),
                    dq: Some(&dq_bytes),
                    qi: Some(&qi_bytes),
                };
                CRYPTO_PROVIDER.import_rsa_jwk(jwk).or_throw(ctx)?
            } else {
                let jwk = RsaJwkImport {
                    n: &n_bytes,
                    e: &e_bytes,
                    d: None,
                    p: None,
                    q: None,
                    dp: None,
                    dq: None,
                    qi: None,
                };
                CRYPTO_PROVIDER.import_rsa_jwk(jwk).or_throw(ctx)?
            };

            *data = result.key_data;
            *kind = if result.is_private {
                KeyKind::Private
            } else {
                KeyKind::Public
            };
            (result.modulus_length as usize, result.public_exponent)
        },
        KeyFormatData::Raw(object_bytes) => {
            let result = CRYPTO_PROVIDER
                .import_rsa_public_key_pkcs1(object_bytes.as_bytes(ctx)?)
                .or_throw(ctx)?;
            *data = result.key_data;
            *kind = KeyKind::Public;
            (result.modulus_length as usize, result.public_exponent)
        },
        KeyFormatData::Pkcs8(object_bytes) => {
            let pk_info = PrivateKeyInfoRef::from_der(object_bytes.as_bytes(ctx)?).or_throw(ctx)?;
            validate_oid(pk_info.algorithm.oid)?;
            let result = CRYPTO_PROVIDER
                .import_rsa_private_key_pkcs8(object_bytes.as_bytes(ctx)?)
                .or_throw(ctx)?;
            *data = result.key_data;
            *kind = KeyKind::Private;
            (result.modulus_length as usize, result.public_exponent)
        },
        KeyFormatData::Spki(object_bytes) => {
            let pk_info = spki::SubjectPublicKeyInfoRef::try_from(object_bytes.as_bytes(ctx)?)
                .or_throw(ctx)?;
            validate_oid(pk_info.algorithm.oid)?;
            let result = CRYPTO_PROVIDER
                .import_rsa_public_key_spki(object_bytes.as_bytes(ctx)?)
                .or_throw(ctx)?;
            *data = result.key_data;
            *kind = KeyKind::Public;
            (result.modulus_length as usize, result.public_exponent)
        },
    };

    let public_exponent = public_exponent.into_boxed_slice();
    Ok((modulus_length as u32, public_exponent))
}

#[cfg(feature = "_subtle-full")]
fn import_symmetric_key<'js>(
    ctx: &Ctx<'js>,
    format: KeyFormatData<'js>,
    kind: &mut KeyKind,
    data: &mut Vec<u8>,
    algorithm_name: &str,
    hash: Option<&HashAlgorithm>,
) -> Result<usize> {
    *kind = KeyKind::Secret;

    match format {
        KeyFormatData::Jwk(object) => {
            let kty: String = object.get_required("kty", "keyData")?;
            if kty == "oct" {
                let k: String = object.get_required("k", "keyData")?;
                *data = bytes_from_b64_url_safe(k.as_bytes()).or_throw(ctx)?;
                if let Some(alg) = object.get_optional::<_, String>("alg")? {
                    if let Some(hash) = hash {
                        if alg.strip_prefix("HS") != Some(hash.as_numeric_str()) {
                            return hash_mismatch_error(ctx, hash);
                        }
                    } else if let Some(variant) = algorithm_name.strip_prefix("AES-") {
                        if alg != format!("A{}{variant}", data.len() * 8) {
                            return algorithm_mismatch_error(ctx, algorithm_name);
                        }
                    } else {
                        return algorithm_mismatch_error(ctx, algorithm_name);
                    }
                }
                return Ok(data.len() * 8);
            }
        },
        KeyFormatData::Raw(object_bytes) => {
            let bytes = object_bytes.into_bytes(ctx)?;

            *data = bytes;
            return Ok(data.len() * 8);
        },
        _ => {},
    }
    algorithm_mismatch_error(ctx, algorithm_name)
}

// EC algorithm OID for validation
#[cfg(feature = "_subtle-full")]
const EC_ALGORITHM_OID: const_oid::ObjectIdentifier =
    const_oid::ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");

#[cfg(feature = "_subtle-full")]
fn import_ec_key<'js>(
    ctx: &Ctx<'js>,
    format: KeyFormatData<'js>,
    kind: &mut KeyKind,
    data: &mut Vec<u8>,
    algorithm_name: &str,
    curve: &EllipticCurve,
    curve_name: &str,
) -> Result<()> {
    use crate::{
        provider::{CryptoProvider, EcJwkImport},
        CRYPTO_PROVIDER,
    };

    let invalid = || super::dom_error(ctx, "DataError", "Invalid keyData");
    let validate = |algorithm: &spki::AlgorithmIdentifierRef<'_>| -> Result<()> {
        if algorithm.oid != EC_ALGORITHM_OID {
            return Err(super::dom_error(ctx, "DataError", "Invalid key type"));
        }
        let oid = match curve {
            EllipticCurve::P256 => ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7"),
            EllipticCurve::P384 => ObjectIdentifier::new_unwrap("1.3.132.0.34"),
            EllipticCurve::P521 => ObjectIdentifier::new_unwrap("1.3.132.0.35"),
        };
        if algorithm.parameters_oid().ok() != Some(oid) {
            return Err(invalid());
        }
        Ok(())
    };

    // Get expected coordinate length for the curve
    let coord_len = match curve {
        EllipticCurve::P256 => 32,
        EllipticCurve::P384 => 48,
        EllipticCurve::P521 => 66,
    };

    match format {
        KeyFormatData::Jwk(object) => {
            if object.get_optional::<_, String>("kty")?.as_deref() != Some("EC") {
                return Err(invalid());
            }
            let expected_use = if algorithm_name == "ECDH" {
                "enc"
            } else {
                "sig"
            };
            if object
                .get_optional::<_, String>("use")?
                .is_some_and(|u| u != expected_use)
            {
                return Err(super::dom_error(
                    ctx,
                    "DataError",
                    "Invalid JWK \"use\" Parameter",
                ));
            }
            if object.get_optional::<_, String>("crv")?.as_deref() != Some(curve_name) {
                return Err(super::dom_error(
                    ctx,
                    "DataError",
                    "JWK \"crv\" does not match the requested algorithm",
                ));
            }
            if algorithm_name == "ECDSA" {
                let expected_alg = match curve {
                    EllipticCurve::P256 => "ES256",
                    EllipticCurve::P384 => "ES384",
                    EllipticCurve::P521 => "ES512",
                };
                if object
                    .get_optional::<_, String>("alg")?
                    .is_some_and(|alg| alg != expected_alg)
                {
                    return Err(super::dom_error(
                        ctx,
                        "DataError",
                        "JWK \"alg\" does not match the requested algorithm",
                    ));
                }
            }
            let x: String = object.get_optional("x")?.ok_or_else(invalid)?;
            let y: String = object.get_optional("y")?.ok_or_else(invalid)?;
            let mut x_bytes = bytes_from_b64_url_safe(x.as_bytes()).map_err(|_| invalid())?;
            let mut y_bytes = bytes_from_b64_url_safe(y.as_bytes()).map_err(|_| invalid())?;

            // Pad to coordinate length if needed
            if x_bytes.len() < coord_len {
                let mut padded = vec![0u8; coord_len - x_bytes.len()];
                padded.extend_from_slice(&x_bytes);
                x_bytes = padded;
            }
            if y_bytes.len() < coord_len {
                let mut padded = vec![0u8; coord_len - y_bytes.len()];
                padded.extend_from_slice(&y_bytes);
                y_bytes = padded;
            }

            let d_bytes = if let Some(d) = object.get_optional::<_, String>("d")? {
                let mut d_bytes = bytes_from_b64_url_safe(d.as_bytes()).map_err(|_| invalid())?;
                if d_bytes.len() < coord_len {
                    let mut padded = vec![0u8; coord_len - d_bytes.len()];
                    padded.extend_from_slice(&d_bytes);
                    d_bytes = padded;
                }
                Some(d_bytes)
            } else {
                None
            };

            let jwk = EcJwkImport {
                x: &x_bytes,
                y: &y_bytes,
                d: d_bytes.as_deref(),
            };

            let result = CRYPTO_PROVIDER
                .import_ec_jwk(jwk, *curve)
                .map_err(|_| invalid())?;
            *data = result.key_data;
            *kind = if result.is_private {
                KeyKind::Private
            } else {
                KeyKind::Public
            };
        },
        KeyFormatData::Raw(object_bytes) => {
            let bytes = object_bytes.as_bytes(ctx)?;
            let result = CRYPTO_PROVIDER
                .import_ec_public_key_sec1(bytes, *curve)
                .map_err(|_| invalid())?;
            *data = result.key_data;
            *kind = KeyKind::Public;
        },
        KeyFormatData::Spki(object_bytes) => {
            let spki = spki::SubjectPublicKeyInfoRef::try_from(object_bytes.as_bytes(ctx)?)
                .map_err(|_| invalid())?;
            validate(&spki.algorithm)?;
            let result = CRYPTO_PROVIDER
                .import_ec_public_key_sec1(
                    spki.subject_public_key.as_bytes().ok_or_else(invalid)?,
                    *curve,
                )
                .map_err(|_| invalid())?;
            *data = result.key_data;
            *kind = KeyKind::Public;
        },
        KeyFormatData::Pkcs8(object_bytes) => {
            let pkcs8 =
                PrivateKeyInfoRef::try_from(object_bytes.as_bytes(ctx)?).map_err(|_| invalid())?;
            validate(&pkcs8.algorithm)?;
            let result = CRYPTO_PROVIDER
                .import_ec_private_key_pkcs8(object_bytes.as_bytes(ctx)?)
                .map_err(|_| invalid())?;
            // Decode through the provider before retaining a private key.
            CRYPTO_PROVIDER
                .export_ec_public_key_sec1(&result.key_data, *curve, true)
                .map_err(|_| invalid())?;
            *data = result.key_data;
            *kind = KeyKind::Private;
        },
    };
    Ok(())
}

#[cfg(feature = "_subtle-full")]
fn import_okp_key<'js>(
    ctx: &Ctx<'js>,
    format: KeyFormatData<'js>,
    kind: &mut KeyKind,
    data: &mut Vec<u8>,
    oid: ObjectIdentifier,
    algorithm_name: &str,
) -> Result<()> {
    let validate_oid = |other_oid: const_oid::ObjectIdentifier| -> Result<()> {
        if other_oid != oid {
            return Err(super::dom_error(ctx, "DataError", "Invalid key type"));
        }
        Ok(())
    };

    let expected_len = match algorithm_name {
        "Ed448" => 57,
        "X448" => 56,
        _ => 32,
    };
    let invalid = || super::dom_error(ctx, "DataError", "Invalid keyData");
    match format {
        KeyFormatData::Jwk(object) => {
            if object.get_optional::<_, String>("kty")?.as_deref() != Some("OKP") {
                return Err(invalid());
            }
            let signature = algorithm_name.starts_with("Ed");
            let expected_use = if signature { "sig" } else { "enc" };
            if object
                .get_optional::<_, String>("use")?
                .is_some_and(|u| u != expected_use)
            {
                return Err(super::dom_error(
                    ctx,
                    "DataError",
                    "Invalid JWK \"use\" Parameter",
                ));
            }
            if object.get_optional::<_, String>("crv")?.as_deref() != Some(algorithm_name) {
                return Err(super::dom_error(
                    ctx,
                    "DataError",
                    "JWK \"crv\" Parameter and algorithm name mismatch",
                ));
            }
            if signature
                && object
                    .get_optional::<_, String>("alg")?
                    .is_some_and(|v| v != "EdDSA" && v != algorithm_name)
            {
                return Err(super::dom_error(
                    ctx,
                    "DataError",
                    "JWK \"alg\" does not match the requested algorithm",
                ));
            }
            let x: String = object.get_optional("x")?.ok_or_else(invalid)?;
            let public_key = bytes_from_b64_url_safe(x.as_bytes()).map_err(|_| invalid())?;
            if public_key.len() != expected_len {
                return Err(invalid());
            }

            if let Some(d) = object.get_optional::<_, String>("d")? {
                let private_key = bytes_from_b64_url_safe(d.as_bytes()).or_throw(ctx)?;

                *data = encode_okp(ctx, oid, &private_key)?;
                *kind = KeyKind::Private;
            } else {
                *data = public_key;
                *kind = KeyKind::Public;
            }
        },
        KeyFormatData::Raw(object_bytes) => {
            let bytes = object_bytes.into_bytes(ctx)?;
            *data = bytes;
            *kind = KeyKind::Public;
        },
        KeyFormatData::Spki(object_bytes) => {
            let spki = spki::SubjectPublicKeyInfoRef::try_from(object_bytes.as_bytes(ctx)?)
                .or_throw(ctx)?;
            validate_oid(spki.algorithm.oid)?;
            *data = spki.subject_public_key.raw_bytes().into();
            *kind = KeyKind::Public;
        },
        KeyFormatData::Pkcs8(object_bytes) => {
            let pkcs8 = PrivateKeyInfoRef::try_from(object_bytes.as_bytes(ctx)?).or_throw(ctx)?;
            validate_oid(pkcs8.algorithm.oid)?;
            *data = object_bytes.into_bytes(ctx)?;
            *kind = KeyKind::Private;
        },
    };
    if *kind == KeyKind::Public {
        if data.len() != expected_len {
            return Err(invalid());
        }
    } else {
        let pkcs8 = PrivateKeyInfoRef::try_from(data.as_slice()).map_err(|_| invalid())?;
        let seed = <&OctetStringRef>::from_der(pkcs8.private_key.as_bytes())
            .map_err(|_| invalid())?
            .as_bytes();
        if seed.len() != expected_len {
            return Err(invalid());
        }
        // Both providers operate on raw X25519 private keys.
        if oid == const_oid::db::rfc8410::ID_X_25519 {
            *data = seed.to_vec();
        }
    }
    Ok(())
}

#[cfg(feature = "_subtle-full")]
pub(super) fn encode_okp(ctx: &Ctx<'_>, oid: ObjectIdentifier, seed: &[u8]) -> Result<Vec<u8>> {
    let inner = OctetStringRef::new(seed)
        .or_throw(ctx)?
        .to_der()
        .or_throw(ctx)?;
    PrivateKeyInfoRef::new(
        AlgorithmIdentifier {
            oid,
            parameters: None,
        },
        OctetStringRef::new(&inner).or_throw(ctx)?,
    )
    .to_der()
    .or_throw(ctx)
}

pub fn extract_sha_hash<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Result<HashAlgorithm> {
    let hash: Value = super::required_option(obj, "hash")?;
    let hash = if let Some(string) = hash.as_string() {
        string.to_string()
    } else if let Some(obj) = hash.into_object() {
        obj.get_required("name", "hash")
    } else {
        return Err(Exception::throw_message(
            ctx,
            "hash must be a string or an object",
        ));
    }?;
    super::digest::parse_hash(ctx, &hash)
}

fn create_hash_object<'js>(ctx: &Ctx<'js>, hash: &HashAlgorithm) -> Result<Object<'js>> {
    let hash_obj = Object::new(ctx.clone())?;
    hash_obj.set(PredefinedAtom::Name, hash.as_str())?;
    Ok(hash_obj)
}

#[cfg(feature = "_subtle-full")]
pub fn hash_mismatch_error<T>(ctx: &Ctx<'_>, hash: &HashAlgorithm) -> Result<T> {
    Err(Exception::throw_message(
        ctx,
        &["Algorithm hash expected to be ", hash.as_str()].concat(),
    ))
}
