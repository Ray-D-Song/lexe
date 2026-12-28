// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Node-compatible `KeyObject`, `createSecretKey`, `createPrivateKey`, and `createPublicKey`.

mod bridge;
mod legacy;
mod pss;
use bridge::OpaqueKey;
pub(crate) use pss::RsaKind;

use const_oid::db::{rfc5912, rfc8410};
use der::{
    asn1::{BitStringRef, ObjectIdentifier, OctetStringRef, UintRef},
    Decode, Encode,
};
use lexe_buffer::Buffer;
use lexe_encoding::{
    bytes_from_b64_url_safe, bytes_to_b64_string, bytes_to_b64_url_safe_string,
    bytes_to_hex_string, Encoder,
};
use lexe_utils::{bytes::ObjectBytes, object::ObjectExt, result::ResultExt};
use pkcs8::{EncryptedPrivateKeyInfoRef, PrivateKeyInfoRef};
use rquickjs::{
    atom::PredefinedAtom, class::Trace, function::Opt, BigInt, Class, Ctx, Exception, FromJs,
    IntoJs, JsLifetime, Object, Result, Value,
};
use rsa::{
    pkcs1::{DecodeRsaPrivateKey, DecodeRsaPublicKey, EncodeRsaPublicKey},
    pkcs8::{DecodePrivateKey, EncodePrivateKey},
    RsaPrivateKey, RsaPublicKey,
};
use sec1::EcPrivateKey;
use spki::{
    AlgorithmIdentifierRef, DecodePublicKey, EncodePublicKey, SubjectPublicKeyInfo,
    SubjectPublicKeyInfoRef,
};

// Classic crypto supports secp256k1 in addition to WebCrypto's NIST curves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCurve {
    P256,
    P384,
    P521,
    K256,
}

impl KeyCurve {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::P256 => "P-256",
            Self::P384 => "P-384",
            Self::P521 => "P-521",
            Self::K256 => "secp256k1",
        }
    }
}

const OID_SECP256K1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.10");

const EC_PUBLIC_KEY_OID: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
const OID_PRIME256V1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7");
const OID_SECP384R1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.34");
const OID_SECP521R1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.35");
const OID_RSA_PSS: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.10");

#[derive(Clone, Debug, PartialEq)]
pub enum KeyMaterial {
    Opaque(OpaqueKey),
    DhPrivate(crate::dh::key::Key),
    DhPublic(crate::dh::key::Key),
    DsaPrivate(Box<dsa::SigningKey>),
    DsaPublic(Box<dsa::VerifyingKey>),
    Secret(crate::secure_heap::SecretBytes),
    RsaPrivate { pkcs1_der: Vec<u8>, kind: RsaKind },
    RsaPublic { pkcs1_der: Vec<u8>, kind: RsaKind },
    EcPrivate { curve: KeyCurve, pkcs8_der: Vec<u8> },
    EcPublic { curve: KeyCurve, sec1: Vec<u8> },
    Ed25519Private(Vec<u8>),
    Ed25519Public(Vec<u8>),
    Ed448Private(Vec<u8>),
    Ed448Public(Vec<u8>),
    X25519Private(Vec<u8>),
    X25519Public(Vec<u8>),
    X448Private(Vec<u8>),
    X448Public(Vec<u8>),
}

#[rquickjs::class]
#[derive(Clone, Trace, JsLifetime)]
pub struct KeyObject {
    #[qjs(skip_trace)]
    pub(crate) material: KeyMaterial,
}

#[derive(JsLifetime)]
struct KeyPrototypes<'js>(Object<'js>);

// Deserializing a message may create the first key in a realm before
// the receiving worker has imported node:crypto.
pub(crate) fn key_prototypes<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    if let Some(types) = ctx.userdata::<KeyPrototypes>() {
        return Ok(types.0.clone());
    }
    let base = Class::<KeyObject>::prototype(ctx)?
        .ok_or_else(|| Exception::throw_message(ctx, "Missing KeyObject prototype"))?;
    let build: rquickjs::Function = ctx.eval(include_str!("key_types.js"))?;
    let types: Object = build.call((base,))?;
    ctx.store_userdata(KeyPrototypes(types.clone()))
        .map_err(|_| Exception::throw_message(ctx, "Cannot initialize key prototypes"))?;
    Ok(types)
}

impl KeyObject {
    pub(crate) fn into_instance<'js>(self, ctx: Ctx<'js>) -> Result<Class<'js, Self>> {
        let proto = key_prototypes(&ctx)?.get(self.key_type())?;
        Class::instance_proto(self, proto)
    }

    pub(crate) fn from_material(material: KeyMaterial) -> Self {
        Self { material }
    }

    pub(crate) fn export_pkcs8_der(&self) -> std::result::Result<Vec<u8>, String> {
        match &self.material {
            KeyMaterial::RsaPrivate { pkcs1_der, kind } => kind.encode(pkcs1_der, true),
            KeyMaterial::DhPrivate(key) => key.encode(true),
            KeyMaterial::DsaPrivate(key) => key
                .to_pkcs8_der()
                .map(|doc| doc.as_bytes().to_vec())
                .map_err(|e| e.to_string()),
            KeyMaterial::EcPrivate { pkcs8_der, .. } => Ok(pkcs8_der.clone()),
            KeyMaterial::Ed25519Private(seed32) => encode_okp_pkcs8(rfc8410::ID_ED_25519, seed32),
            KeyMaterial::Ed448Private(seed57) => encode_okp_pkcs8(rfc8410::ID_ED_448, seed57),
            KeyMaterial::X25519Private(raw32) => encode_okp_pkcs8(rfc8410::ID_X_25519, raw32),
            KeyMaterial::X448Private(raw56) => encode_okp_pkcs8(rfc8410::ID_X_448, raw56),
            _ => Err("Key is not a private key".into()),
        }
    }

    pub(crate) fn export_spki_der(&self) -> std::result::Result<Vec<u8>, String> {
        match &self.material {
            KeyMaterial::RsaPublic { pkcs1_der, kind } => kind.encode(pkcs1_der, false),
            KeyMaterial::DhPublic(key) => key.encode(false),
            KeyMaterial::DsaPublic(key) => key
                .to_public_key_der()
                .map(|doc| doc.as_bytes().to_vec())
                .map_err(|e| e.to_string()),
            KeyMaterial::EcPublic { curve, sec1 } => {
                let spki = SubjectPublicKeyInfo {
                    algorithm: spki::AlgorithmIdentifier::<ObjectIdentifier> {
                        oid: EC_PUBLIC_KEY_OID,
                        parameters: Some(curve_oid(*curve)),
                    },
                    subject_public_key: spki::der::asn1::BitString::from_bytes(sec1)
                        .map_err(|e| format!("Invalid EC public key: {e}"))?,
                };
                spki.to_der()
                    .map_err(|e| format!("Failed to encode SPKI: {e}"))
            },
            KeyMaterial::Ed25519Public(raw32) => encode_okp_spki(rfc8410::ID_ED_25519, raw32),
            KeyMaterial::Ed448Public(raw57) => encode_okp_spki(rfc8410::ID_ED_448, raw57),
            KeyMaterial::X25519Public(raw32) => encode_okp_spki(rfc8410::ID_X_25519, raw32),
            KeyMaterial::X448Public(raw56) => encode_okp_spki(rfc8410::ID_X_448, raw56),
            _ => Err("Key is not a public key".into()),
        }
    }

    pub(crate) fn derive_public_material(&self) -> std::result::Result<KeyMaterial, String> {
        match &self.material {
            KeyMaterial::RsaPublic { .. }
            | KeyMaterial::DhPublic(_)
            | KeyMaterial::DsaPublic(_)
            | KeyMaterial::EcPublic { .. }
            | KeyMaterial::Ed25519Public(_)
            | KeyMaterial::Ed448Public(_)
            | KeyMaterial::X25519Public(_)
            | KeyMaterial::X448Public(_) => Ok(self.material.clone()),
            KeyMaterial::RsaPrivate { pkcs1_der, kind } => {
                let priv_key = RsaPrivateKey::from_pkcs1_der(pkcs1_der)
                    .map_err(|e| format!("Invalid RSA private key: {e}"))?;
                let pub_der = priv_key
                    .to_public_key()
                    .to_pkcs1_der()
                    .map_err(|e| format!("Failed to extract RSA public key: {e}"))?;
                Ok(KeyMaterial::RsaPublic {
                    pkcs1_der: pub_der.as_bytes().to_vec(),
                    kind: *kind,
                })
            },
            KeyMaterial::DhPrivate(key) => Ok(KeyMaterial::DhPublic(key.public()?)),
            KeyMaterial::DsaPrivate(key) => Ok(KeyMaterial::DsaPublic(Box::new(
                key.verifying_key().clone(),
            ))),
            KeyMaterial::EcPrivate { curve, pkcs8_der } => {
                let sec1 = ec_public_sec1_from_pkcs8(*curve, pkcs8_der)?;
                Ok(KeyMaterial::EcPublic {
                    curve: *curve,
                    sec1,
                })
            },
            KeyMaterial::Ed25519Private(seed32) => {
                let arr: [u8; 32] = seed32
                    .as_slice()
                    .try_into()
                    .map_err(|_| "Invalid Ed25519 private key length".to_string())?;
                let signing = ed25519_dalek::SigningKey::from_bytes(&arr);
                Ok(KeyMaterial::Ed25519Public(
                    signing.verifying_key().to_bytes().to_vec(),
                ))
            },
            KeyMaterial::Ed448Private(seed57) => {
                let arr: [u8; 57] = seed57
                    .as_slice()
                    .try_into()
                    .map_err(|_| "Invalid Ed448 private key length".to_string())?;
                let signing =
                    ed448_goldilocks::SigningKey::from(ed448_goldilocks::SecretKey::from(arr));
                Ok(KeyMaterial::Ed448Public(
                    signing.verifying_key().to_bytes().to_vec(),
                ))
            },
            KeyMaterial::X25519Private(raw32) => {
                let arr: [u8; 32] = raw32
                    .as_slice()
                    .try_into()
                    .map_err(|_| "Invalid X25519 private key length".to_string())?;
                let secret = x25519_dalek::StaticSecret::from(arr);
                let pub_key = x25519_dalek::PublicKey::from(&secret);
                Ok(KeyMaterial::X25519Public(pub_key.as_bytes().to_vec()))
            },
            KeyMaterial::X448Private(raw56) => {
                let arr: [u8; 56] = raw56
                    .as_slice()
                    .try_into()
                    .map_err(|_| "Invalid X448 private key length".to_string())?;
                let secret = x448::StaticSecret::from(arr);
                let pub_key = x448::PublicKey::from(&secret);
                Ok(KeyMaterial::X448Public(pub_key.as_bytes().to_vec()))
            },
            KeyMaterial::Opaque(_) => Err("key is not extractable".into()),
            KeyMaterial::Secret(_) => Err("Secret keys cannot derive a public key".into()),
        }
    }
}

#[rquickjs::methods]
impl KeyObject {
    #[qjs(constructor)]
    pub fn constructor(ctx: Ctx<'_>) -> Result<Self> {
        Err(Exception::throw_type(&ctx, "Illegal constructor"))
    }

    #[qjs(prop, configurable, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag() -> &'static str {
        "KeyObject"
    }

    #[qjs(get, configurable, rename = "type")]
    pub fn key_type(&self) -> &'static str {
        match &self.material {
            KeyMaterial::Opaque(key) => key.0.kind.as_str(),
            KeyMaterial::Secret(_) => "secret",
            KeyMaterial::RsaPrivate { .. }
            | KeyMaterial::DhPrivate(_)
            | KeyMaterial::DsaPrivate(_)
            | KeyMaterial::EcPrivate { .. }
            | KeyMaterial::Ed25519Private(_)
            | KeyMaterial::Ed448Private(_)
            | KeyMaterial::X25519Private(_)
            | KeyMaterial::X448Private(_) => "private",
            KeyMaterial::RsaPublic { .. }
            | KeyMaterial::DhPublic(_)
            | KeyMaterial::DsaPublic(_)
            | KeyMaterial::EcPublic { .. }
            | KeyMaterial::Ed25519Public(_)
            | KeyMaterial::Ed448Public(_)
            | KeyMaterial::X25519Public(_)
            | KeyMaterial::X448Public(_) => "public",
        }
    }

    #[qjs(get, configurable, rename = "symmetricKeySize")]
    pub fn symmetric_key_size<'js>(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        match &self.material {
            KeyMaterial::Opaque(key) if key.0.kind == crate::subtle::KeyKind::Secret => {
                Ok(Value::new_number(ctx, key.0.handle.len() as f64))
            },
            KeyMaterial::Secret(bytes) => Ok(Value::new_number(ctx, bytes.len() as f64)),
            _ => Ok(Value::new_undefined(ctx)),
        }
    }

    #[qjs(get, configurable, rename = "asymmetricKeyType")]
    pub fn asymmetric_key_type<'js>(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let name = match &self.material {
            KeyMaterial::Opaque(key) => return key.asymmetric_type().into_js(&ctx),
            KeyMaterial::Secret(_) => return Ok(Value::new_undefined(ctx)),
            KeyMaterial::RsaPrivate { kind, .. } | KeyMaterial::RsaPublic { kind, .. } => {
                if kind.is_pss() {
                    "rsa-pss"
                } else {
                    "rsa"
                }
            },
            KeyMaterial::DhPrivate(_) | KeyMaterial::DhPublic(_) => "dh",
            KeyMaterial::DsaPrivate(_) | KeyMaterial::DsaPublic(_) => "dsa",
            KeyMaterial::EcPrivate { .. } | KeyMaterial::EcPublic { .. } => "ec",
            KeyMaterial::Ed25519Private(_) | KeyMaterial::Ed25519Public(_) => "ed25519",
            KeyMaterial::Ed448Private(_) | KeyMaterial::Ed448Public(_) => "ed448",
            KeyMaterial::X25519Private(_) | KeyMaterial::X25519Public(_) => "x25519",
            KeyMaterial::X448Private(_) | KeyMaterial::X448Public(_) => "x448",
        };
        name.into_js(&ctx)
    }

    #[qjs(get, configurable, rename = "asymmetricKeyDetails")]
    pub fn asymmetric_key_details<'js>(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let obj = Object::new(ctx.clone())?;
        match &self.material {
            KeyMaterial::Opaque(_) | KeyMaterial::Secret(_) => {
                return Ok(Value::new_undefined(ctx))
            },
            KeyMaterial::RsaPrivate { pkcs1_der, kind } => {
                kind.details(&obj)?;
                let parsed = rsa::pkcs1::RsaPrivateKey::from_der(pkcs1_der).or_throw(&ctx)?;
                let mod_bits = rsa::BoxedUint::from_be_slice_vartime(parsed.modulus.as_bytes())
                    .bit_width_vartime();
                let exp_u64 = be_bytes_to_u64(parsed.public_exponent.as_bytes()).unwrap_or(65537);
                obj.set("modulusLength", mod_bits)?;
                obj.set("publicExponent", BigInt::from_u64(ctx.clone(), exp_u64)?)?;
            },
            KeyMaterial::RsaPublic { pkcs1_der, kind } => {
                kind.details(&obj)?;
                let parsed = rsa::pkcs1::RsaPublicKey::from_der(pkcs1_der).or_throw(&ctx)?;
                let mod_bits = rsa::BoxedUint::from_be_slice_vartime(parsed.modulus.as_bytes())
                    .bit_width_vartime();
                let exp_u64 = be_bytes_to_u64(parsed.public_exponent.as_bytes()).unwrap_or(65537);
                obj.set("modulusLength", mod_bits)?;
                obj.set("publicExponent", BigInt::from_u64(ctx.clone(), exp_u64)?)?;
            },
            KeyMaterial::DhPrivate(_) | KeyMaterial::DhPublic(_) => {},
            KeyMaterial::DsaPrivate(key) => dsa_details(&obj, key.verifying_key())?,
            KeyMaterial::DsaPublic(key) => dsa_details(&obj, key)?,
            KeyMaterial::EcPrivate { curve, .. } | KeyMaterial::EcPublic { curve, .. } => {
                obj.set("namedCurve", openssl_curve_name(*curve))?;
            },
            KeyMaterial::Ed25519Private(_)
            | KeyMaterial::Ed25519Public(_)
            | KeyMaterial::Ed448Private(_)
            | KeyMaterial::Ed448Public(_)
            | KeyMaterial::X25519Private(_)
            | KeyMaterial::X25519Public(_)
            | KeyMaterial::X448Private(_)
            | KeyMaterial::X448Public(_) => {},
        }
        Ok(obj.into_value())
    }

    pub fn equals<'js>(&self, ctx: Ctx<'js>, other: Value<'js>) -> Result<bool> {
        let other_cls = Class::<KeyObject>::from_js(&ctx, other).map_err(|_| {
            Exception::throw_type(
                &ctx,
                "The \"otherKeyObject\" argument must be an instance of KeyObject",
            )
        })?;
        let other = other_cls.borrow();
        self.same_material(&ctx, &other)
    }

    #[qjs(static, rename = "from")]
    pub fn from_web_key<'js>(
        ctx: Ctx<'js>,
        key: Class<'js, crate::subtle::CryptoKey<'js>>,
    ) -> Result<Class<'js, Self>> {
        let mat = bridge::material_from_crypto(&ctx, &key.borrow())?;
        Self::from_material(mat).into_instance(ctx)
    }

    #[qjs(rename = "toCryptoKey")]
    pub fn to_crypto_key<'js>(
        &self,
        ctx: Ctx<'js>,
        algorithm: Value<'js>,
        extractable: bool,
        usages: rquickjs::Array<'js>,
    ) -> Result<Class<'js, crate::subtle::CryptoKey<'js>>> {
        self.import_crypto(ctx, algorithm, extractable, usages)
    }

    pub fn export<'js>(&self, ctx: Ctx<'js>, options: Opt<Value<'js>>) -> Result<Value<'js>> {
        let mut format: Option<String> = None;
        let mut key_type: Option<String> = None;
        let mut cipher: Option<String> = None;
        let mut passphrase: Option<Vec<u8>> = None;
        if let Some(opt_val) = options.0 {
            if !opt_val.is_undefined() && !opt_val.is_null() {
                let obj = opt_val.into_object().ok_or_else(|| {
                    Exception::throw_type(&ctx, "The \"options\" argument must be of type object")
                })?;
                format = obj.get_optional::<_, String>("format")?;
                key_type = obj.get_optional::<_, String>("type")?;
                cipher = obj.get_optional::<_, String>("cipher")?;
                let pass_val: Value = obj.get("passphrase")?;
                if !pass_val.is_undefined() && !pass_val.is_null() {
                    passphrase = Some(value_to_bytes_with_encoding(
                        &ctx,
                        &pass_val,
                        Some("utf8"),
                        "options.passphrase",
                    )?);
                }
            }
        }
        self.export_with_spec(
            &ctx,
            format.as_deref(),
            key_type.as_deref(),
            cipher.as_deref(),
            passphrase.as_deref(),
        )
    }
}

impl KeyObject {
    pub(crate) fn export_with_spec<'js>(
        &self,
        ctx: &Ctx<'js>,
        format: Option<&str>,
        key_type: Option<&str>,
        cipher: Option<&str>,
        passphrase: Option<&[u8]>,
    ) -> Result<Value<'js>> {
        if matches!(&self.material,KeyMaterial::RsaPrivate{kind,..}|KeyMaterial::RsaPublic{kind,..} if kind.is_pss())
        {
            if format == Some("jwk") {
                return throw_code_error(
                    ctx,
                    "Error",
                    "ERR_CRYPTO_JWK_UNSUPPORTED_KEY_TYPE",
                    "Unsupported JWK Key Type.",
                );
            }
            if key_type == Some("pkcs1") {
                return throw_code_error(
                    ctx,
                    "Error",
                    "ERR_CRYPTO_INCOMPATIBLE_KEY_OPTIONS",
                    "The selected key encoding pkcs1 does not support RSA-PSS.",
                );
            }
        }
        if format == Some("jwk") && (passphrase.is_some() || cipher.is_some()) {
            return throw_code_error(
                ctx,
                "Error",
                "ERR_CRYPTO_INCOMPATIBLE_KEY_OPTIONS",
                "The selected key encoding jwk does not support encryption.",
            );
        }
        match &self.material {
            KeyMaterial::Opaque(_) => Err(crate::subtle::dom_error(
                ctx,
                "InvalidAccessError",
                "key is not extractable",
            )),
            KeyMaterial::Secret(bytes) => {
                if format == Some("jwk") {
                    let obj = Object::new(ctx.clone())?;
                    obj.set("kty", "oct")?;
                    obj.set("k", bytes.read(|bytes| bytes_to_b64_url_safe_string(bytes)))?;
                    return Ok(obj.into_value());
                }
                if let Some(fmt) = format {
                    if fmt != "buffer" {
                        return Err(Exception::throw_type(
                            ctx,
                            &format!("Unsupported secret key export format: {fmt}"),
                        ));
                    }
                }
                Buffer(bytes.to_vec()).into_js(ctx)
            },
            KeyMaterial::RsaPrivate { .. }
            | KeyMaterial::DhPrivate(_)
            | KeyMaterial::DsaPrivate(_)
            | KeyMaterial::EcPrivate { .. }
            | KeyMaterial::Ed25519Private(_)
            | KeyMaterial::Ed448Private(_)
            | KeyMaterial::X25519Private(_)
            | KeyMaterial::X448Private(_) => {
                let fmt = format.unwrap_or("pem");
                if fmt == "jwk" {
                    return self.export_asymmetric_jwk(ctx);
                }
                let ty = key_type.unwrap_or("pkcs8");
                if cipher.is_some() && passphrase.is_none() {
                    return Err(Exception::throw_type(
                        ctx,
                        "options.passphrase is required when options.cipher is specified",
                    ));
                }
                if passphrase.is_some() && cipher.is_none() && ty == "pkcs8" {
                    return Err(Exception::throw_type(
                        ctx,
                        "options.cipher is required when options.passphrase is specified",
                    ));
                }
                let (pem_label, der_bytes) = if let (Some(c_name), Some(pass)) =
                    (cipher, passphrase)
                {
                    if ty != "pkcs8" {
                        return Err(Exception::throw_type(
                            ctx,
                            "Encrypted key export currently requires type: 'pkcs8'",
                        ));
                    }
                    use pkcs8::pkcs5::pbes2::{EncryptionScheme, Parameters};
                    let plain_pkcs8 =
                        zeroize::Zeroizing::new(self.export_pkcs8_der().or_throw(ctx)?);
                    let info = PrivateKeyInfoRef::try_from(plain_pkcs8.as_slice())
                        .map_err(|e| format!("Invalid PKCS#8 key: {e}"))
                        .or_throw(ctx)?;
                    // Preserve the provider's recommended KDF and fresh salt/IV.
                    // Only the explicitly selected AES variant changes.
                    let mut params = Parameters::generate_scrypt(&mut rand::rng()).or_throw(ctx)?;
                    let EncryptionScheme::Aes256Cbc { iv } = params.encryption else {
                        return Err(Exception::throw_message(
                            ctx,
                            "Unsupported PBES2 provider defaults",
                        ));
                    };
                    params.encryption = match c_name.to_ascii_lowercase().as_str() {
                        "aes-128-cbc" | "aes128" => EncryptionScheme::Aes128Cbc { iv },
                        "aes-192-cbc" | "aes192" => EncryptionScheme::Aes192Cbc { iv },
                        "aes-256-cbc" | "aes256" => EncryptionScheme::Aes256Cbc { iv },
                        _ => {
                            return Err(Exception::throw_type(
                                ctx,
                                &format!("Unsupported cipher for private key encryption: {c_name}"),
                            ))
                        },
                    };
                    let encrypted = info
                        .encrypt_with_params(params, pass)
                        .map_err(|e| format!("Failed to encrypt private key: {e}"))
                        .or_throw(ctx)?;
                    ("ENCRYPTED PRIVATE KEY", encrypted.as_bytes().to_vec())
                } else {
                    match (ty, &self.material) {
                        ("pkcs8", _) => ("PRIVATE KEY", self.export_pkcs8_der().or_throw(ctx)?),
                        ("pkcs1", KeyMaterial::RsaPrivate { pkcs1_der, .. }) => {
                            ("RSA PRIVATE KEY", pkcs1_der.clone())
                        },
                        ("sec1", KeyMaterial::EcPrivate { curve, pkcs8_der }) => (
                            "EC PRIVATE KEY",
                            ec_sec1_from_pkcs8(*curve, pkcs8_der).or_throw(ctx)?,
                        ),
                        _ => {
                            return Err(Exception::throw_type(
                                ctx,
                                &format!("Invalid private key export type '{ty}'"),
                            ));
                        },
                    }
                };
                format_exported_key(ctx, fmt, pem_label, der_bytes)
            },
            KeyMaterial::RsaPublic { .. }
            | KeyMaterial::DhPublic(_)
            | KeyMaterial::DsaPublic(_)
            | KeyMaterial::EcPublic { .. }
            | KeyMaterial::Ed25519Public(_)
            | KeyMaterial::Ed448Public(_)
            | KeyMaterial::X25519Public(_)
            | KeyMaterial::X448Public(_) => {
                let fmt = format.unwrap_or("pem");
                if fmt == "jwk" {
                    return self.export_asymmetric_jwk(ctx);
                }
                let ty = key_type.unwrap_or("spki");
                let (pem_label, der_bytes) = match (ty, &self.material) {
                    ("spki", _) => ("PUBLIC KEY", self.export_spki_der().or_throw(ctx)?),
                    ("pkcs1", KeyMaterial::RsaPublic { pkcs1_der, .. }) => {
                        ("RSA PUBLIC KEY", pkcs1_der.clone())
                    },
                    _ => {
                        return Err(Exception::throw_type(
                            ctx,
                            &format!("Invalid public key export type '{ty}'"),
                        ));
                    },
                };
                format_exported_key(ctx, fmt, pem_label, der_bytes)
            },
        }
    }
}

impl KeyObject {
    fn export_asymmetric_jwk<'js>(&self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        let obj = Object::new(ctx.clone())?;
        match &self.material {
            KeyMaterial::RsaPublic { pkcs1_der, .. } => {
                let k = rsa::pkcs1::RsaPublicKey::from_der(pkcs1_der).or_throw(ctx)?;
                obj.set("kty", "RSA")?;
                obj.set("n", bytes_to_b64_url_safe_string(k.modulus.as_bytes()))?;
                obj.set(
                    "e",
                    bytes_to_b64_url_safe_string(k.public_exponent.as_bytes()),
                )?;
            },
            KeyMaterial::RsaPrivate { pkcs1_der, .. } => {
                let k = rsa::pkcs1::RsaPrivateKey::from_der(pkcs1_der).or_throw(ctx)?;
                obj.set("kty", "RSA")?;
                obj.set("n", bytes_to_b64_url_safe_string(k.modulus.as_bytes()))?;
                obj.set(
                    "e",
                    bytes_to_b64_url_safe_string(k.public_exponent.as_bytes()),
                )?;
                obj.set(
                    "d",
                    bytes_to_b64_url_safe_string(k.private_exponent.as_bytes()),
                )?;
                obj.set("p", bytes_to_b64_url_safe_string(k.prime1.as_bytes()))?;
                obj.set("q", bytes_to_b64_url_safe_string(k.prime2.as_bytes()))?;
                obj.set("dp", bytes_to_b64_url_safe_string(k.exponent1.as_bytes()))?;
                obj.set("dq", bytes_to_b64_url_safe_string(k.exponent2.as_bytes()))?;
                obj.set("qi", bytes_to_b64_url_safe_string(k.coefficient.as_bytes()))?;
            },
            KeyMaterial::EcPublic { curve, sec1 } => {
                let (x, y) = ec_xy_from_sec1(*curve, sec1).or_throw(ctx)?;
                obj.set("kty", "EC")?;
                obj.set("crv", curve.as_str())?;
                obj.set("x", bytes_to_b64_url_safe_string(&x))?;
                obj.set("y", bytes_to_b64_url_safe_string(&y))?;
            },
            KeyMaterial::EcPrivate { curve, pkcs8_der } => {
                let (x, y, d) = ec_xyd_from_pkcs8(*curve, pkcs8_der).or_throw(ctx)?;
                obj.set("kty", "EC")?;
                obj.set("crv", curve.as_str())?;
                obj.set("x", bytes_to_b64_url_safe_string(&x))?;
                obj.set("y", bytes_to_b64_url_safe_string(&y))?;
                obj.set("d", bytes_to_b64_url_safe_string(&d))?;
            },
            KeyMaterial::Ed25519Public(raw32) => {
                obj.set("kty", "OKP")?;
                obj.set("crv", "Ed25519")?;
                obj.set("x", bytes_to_b64_url_safe_string(raw32))?;
            },
            KeyMaterial::Ed25519Private(seed32) => {
                let KeyMaterial::Ed25519Public(pub32) =
                    self.derive_public_material().or_throw(ctx)?
                else {
                    unreachable!();
                };
                obj.set("kty", "OKP")?;
                obj.set("crv", "Ed25519")?;
                obj.set("x", bytes_to_b64_url_safe_string(&pub32))?;
                obj.set("d", bytes_to_b64_url_safe_string(seed32))?;
            },
            KeyMaterial::X25519Public(raw32) => {
                obj.set("kty", "OKP")?;
                obj.set("crv", "X25519")?;
                obj.set("x", bytes_to_b64_url_safe_string(raw32))?;
            },
            KeyMaterial::X25519Private(raw32) => {
                let KeyMaterial::X25519Public(pub32) =
                    self.derive_public_material().or_throw(ctx)?
                else {
                    unreachable!();
                };
                obj.set("kty", "OKP")?;
                obj.set("crv", "X25519")?;
                obj.set("x", bytes_to_b64_url_safe_string(&pub32))?;
                obj.set("d", bytes_to_b64_url_safe_string(raw32))?;
            },
            KeyMaterial::Ed448Public(raw57) => {
                obj.set("kty", "OKP")?;
                obj.set("crv", "Ed448")?;
                obj.set("x", bytes_to_b64_url_safe_string(raw57))?;
            },
            KeyMaterial::Ed448Private(seed57) => {
                let KeyMaterial::Ed448Public(pub57) =
                    self.derive_public_material().or_throw(ctx)?
                else {
                    unreachable!();
                };
                obj.set("kty", "OKP")?;
                obj.set("crv", "Ed448")?;
                obj.set("x", bytes_to_b64_url_safe_string(&pub57))?;
                obj.set("d", bytes_to_b64_url_safe_string(seed57))?;
            },
            KeyMaterial::X448Public(raw56) => {
                obj.set("kty", "OKP")?;
                obj.set("crv", "X448")?;
                obj.set("x", bytes_to_b64_url_safe_string(raw56))?;
            },
            KeyMaterial::X448Private(raw56) => {
                let KeyMaterial::X448Public(pub56) = self.derive_public_material().or_throw(ctx)?
                else {
                    unreachable!();
                };
                obj.set("kty", "OKP")?;
                obj.set("crv", "X448")?;
                obj.set("x", bytes_to_b64_url_safe_string(&pub56))?;
                obj.set("d", bytes_to_b64_url_safe_string(raw56))?;
            },
            KeyMaterial::DhPrivate(_)
            | KeyMaterial::DhPublic(_)
            | KeyMaterial::DsaPrivate(_)
            | KeyMaterial::DsaPublic(_) => {
                return throw_code_error(
                    ctx,
                    "Error",
                    "ERR_CRYPTO_JWK_UNSUPPORTED_KEY_TYPE",
                    "Unsupported JWK Key Type.",
                )
            },
            KeyMaterial::Opaque(_) | KeyMaterial::Secret(_) => unreachable!(),
        }
        Ok(obj.into_value())
    }
}

pub fn create_secret_key<'js>(
    ctx: Ctx<'js>,
    key: Value<'js>,
    encoding: Opt<Value<'js>>,
) -> Result<Class<'js, KeyObject>> {
    let enc = optional_encoding(&ctx, encoding.0)?;
    let bytes = value_to_bytes_with_encoding(&ctx, &key, enc.as_deref(), "key")?;
    secret_instance(ctx, bytes)
}

pub(crate) fn secret_instance<'js>(ctx: Ctx<'js>, bytes: Vec<u8>) -> Result<Class<'js, KeyObject>> {
    let secret = crate::secure_heap::SecretBytes::new(&ctx, bytes)?;
    KeyObject::from_material(KeyMaterial::Secret(secret)).into_instance(ctx)
}

pub fn create_private_key<'js>(ctx: Ctx<'js>, key: Value<'js>) -> Result<Class<'js, KeyObject>> {
    let ko = parse_private_key_value(&ctx, key)?;
    ko.into_instance(ctx)
}

pub fn create_public_key<'js>(ctx: Ctx<'js>, key: Value<'js>) -> Result<Class<'js, KeyObject>> {
    let ko = parse_public_key_value(&ctx, key)?;
    ko.into_instance(ctx)
}

pub(crate) fn parse_private_key_value<'js>(ctx: &Ctx<'js>, key: Value<'js>) -> Result<KeyObject> {
    if let Ok(ko) = Class::<KeyObject>::from_js(ctx, key.clone()) {
        let borrowed = ko.borrow().clone();
        return match borrowed.material {
            KeyMaterial::RsaPrivate { .. }
            | KeyMaterial::DhPrivate(_)
            | KeyMaterial::DsaPrivate(_)
            | KeyMaterial::EcPrivate { .. }
            | KeyMaterial::Ed25519Private(_)
            | KeyMaterial::Ed448Private(_)
            | KeyMaterial::X25519Private(_)
            | KeyMaterial::X448Private(_) => Ok(borrowed),
            _ => Err(Exception::throw_type(
                ctx,
                "Invalid key type: expected a private KeyObject",
            )),
        };
    }

    let spec = parse_key_input_spec(ctx, key, true)?;
    match spec {
        KeyInputSpec::Handle(key) => parse_private_key_value(ctx, key.into_value()),
        KeyInputSpec::Jwk(obj) => {
            let mat = parse_jwk_key(ctx, &obj, true)?;
            Ok(KeyObject::from_material(mat))
        },
        KeyInputSpec::Bytes {
            bytes,
            format,
            ty,
            passphrase,
        } => {
            let mat = match format.as_deref() {
                Some("der") => {
                    if passphrase.is_none() && EncryptedPrivateKeyInfoRef::from_der(&bytes).is_ok()
                    {
                        return throw_code_error(
                            ctx,
                            "TypeError",
                            "ERR_MISSING_PASSPHRASE",
                            "Passphrase required for encrypted key",
                        );
                    }
                    parse_private_der(&bytes, ty.as_deref(), passphrase.as_deref())
                        .map_err(|e| key_import_error(ctx, e))?
                },
                Some("pem") | None => {
                    parse_private_pem_or_der(&bytes, ty.as_deref(), passphrase.as_deref())
                        .map_err(|e| key_import_error(ctx, e))?
                },
                Some(other) => {
                    return Err(Exception::throw_type(
                        ctx,
                        &format!("Unsupported key format: {other}"),
                    ))
                },
            };
            Ok(KeyObject::from_material(mat))
        },
    }
}

pub(crate) fn parse_public_key_value<'js>(ctx: &Ctx<'js>, key: Value<'js>) -> Result<KeyObject> {
    if let Ok(ko) = Class::<KeyObject>::from_js(ctx, key.clone()) {
        let mat = ko.borrow().derive_public_material().or_throw(ctx)?;
        return Ok(KeyObject::from_material(mat));
    }

    let spec = parse_key_input_spec(ctx, key, false)?;
    match spec {
        KeyInputSpec::Handle(key) => parse_public_key_value(ctx, key.into_value()),
        KeyInputSpec::Jwk(obj) => {
            let mat = parse_jwk_key(ctx, &obj, false)?;
            let ko = KeyObject::from_material(mat);
            let derived = ko.derive_public_material().or_throw(ctx)?;
            Ok(KeyObject::from_material(derived))
        },
        KeyInputSpec::Bytes {
            bytes,
            format,
            ty,
            passphrase,
        } => {
            let mat = match format.as_deref() {
                Some("der") => parse_public_der(&bytes, ty.as_deref(), passphrase.as_deref())
                    .map_err(|e| key_import_error(ctx, e))?,
                Some("pem") | None => {
                    parse_public_pem_or_der(&bytes, ty.as_deref(), passphrase.as_deref())
                        .map_err(|e| key_import_error(ctx, e))?
                },
                Some(other) => {
                    return Err(Exception::throw_type(
                        ctx,
                        &format!("Unsupported key format: {other}"),
                    ))
                },
            };
            Ok(KeyObject::from_material(mat))
        },
    }
}

enum KeyInputSpec<'js> {
    Handle(Class<'js, KeyObject>),
    Jwk(Object<'js>),
    Bytes {
        bytes: Vec<u8>,
        format: Option<String>,
        ty: Option<String>,
        passphrase: Option<Vec<u8>>,
    },
}

fn parse_key_input_spec<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
    _is_private: bool,
) -> Result<KeyInputSpec<'js>> {
    if let Some(s) = value.as_string() {
        return Ok(KeyInputSpec::Bytes {
            bytes: s.to_string()?.into_bytes(),
            format: Some("pem".to_string()),
            ty: None,
            passphrase: None,
        });
    }
    if let Some(obj) = value.as_object() {
        if let Some(buf_bytes) = ObjectBytes::from_array_buffer(obj)? {
            return Ok(KeyInputSpec::Bytes {
                bytes: buf_bytes.as_bytes(ctx)?.to_vec(),
                format: None,
                ty: None,
                passphrase: None,
            });
        }
        let format = obj.get_optional::<_, String>("format")?;
        let ty = obj.get_optional::<_, String>("type")?;
        let enc = obj.get_optional::<_, String>("encoding")?;
        let pass_val: Value = obj.get("passphrase")?;
        let passphrase = if !pass_val.is_undefined() && !pass_val.is_null() {
            Some(value_to_bytes_with_encoding(
                ctx,
                &pass_val,
                Some("utf8"),
                "options.passphrase",
            )?)
        } else {
            None
        };
        let inner: Value = obj.get("key")?;
        if let Ok(ko) = Class::<KeyObject>::from_js(ctx, inner.clone()) {
            return Ok(KeyInputSpec::Handle(ko));
        }
        if format.as_deref() == Some("jwk") {
            if inner.is_function() || inner.is_array() || !inner.is_object() {
                return throw_code_error(
                    ctx,
                    "TypeError",
                    "ERR_INVALID_ARG_TYPE",
                    "The \"key.key\" property must be of type object",
                );
            }
            return Ok(KeyInputSpec::Jwk(inner.into_object().unwrap()));
        }
        if inner.is_undefined() || inner.is_null() {
            return throw_code_error(
                ctx, "TypeError", "ERR_INVALID_ARG_TYPE",
                "The \"key.key\" property must be of type string or an instance of ArrayBuffer, Buffer, TypedArray, DataView, KeyObject, or CryptoKey",
            );
        }
        let bytes = value_to_bytes_with_encoding(ctx, &inner, enc.as_deref(), "options.key")?;
        return Ok(KeyInputSpec::Bytes {
            bytes,
            format,
            ty,
            passphrase,
        });
    }
    Err(Exception::throw_type(
        ctx,
        "The \"key\" argument must be of type string or an instance of Buffer, TypedArray, DataView, KeyObject, or an options object",
    ))
}

fn decrypt_pkcs8_der(
    der: &[u8],
    passphrase: Option<&[u8]>,
) -> std::result::Result<KeyMaterial, String> {
    let pass =
        passphrase.ok_or_else(|| "Missing passphrase for encrypted private key".to_string())?;
    let info = EncryptedPrivateKeyInfoRef::try_from(der)
        .map_err(|e| format!("Invalid encrypted PKCS#8 key: {e}"))?;
    let doc = info
        .decrypt(pass)
        .map_err(|_| "bad decrypt: invalid passphrase or unsupported cipher".to_string())?;
    parse_pkcs8_private_der(doc.as_bytes())
}

// OpenSSL can export an EC PARAMETERS block before a SEC1 key. Select
// the key block for both imports. The key must still identify its curve.
fn skip_ec_parameters(bytes: &[u8]) -> &[u8] {
    const END: &str = "-----END EC PARAMETERS-----";
    if bytes.starts_with(b"-----BEGIN EC PARAMETERS-----") {
        if let Ok(pem) = std::str::from_utf8(bytes) {
            if let Some((_, key)) = pem.split_once(END) {
                let key = key.trim_start();
                if key.starts_with("-----BEGIN EC PRIVATE KEY-----") {
                    return key.as_bytes();
                }
            }
        }
    }
    bytes
}

fn parse_private_pem_or_der(
    bytes: &[u8],
    ty: Option<&str>,
    passphrase: Option<&[u8]>,
) -> std::result::Result<KeyMaterial, String> {
    let bytes = skip_ec_parameters(bytes);
    if looks_like_pem(bytes) {
        if passphrase.is_some_and(|p| p.len() > 1024) {
            return Err("bad password read".into());
        }
        let (label, der) = legacy::decode_pem(bytes, passphrase)?;
        return match label {
            "PRIVATE KEY" => parse_pkcs8_private_der(&der),
            "RSA PRIVATE KEY" => parse_rsa_pkcs1_private_der(&der),
            "EC PRIVATE KEY" => parse_ec_sec1_private_der(&der),
            "DSA PRIVATE KEY" => legacy::parse_dsa(&der),
            "ENCRYPTED PRIVATE KEY" => decrypt_pkcs8_der(&der, passphrase),
            other => Err(format!("Unsupported PEM private key label: {other}")),
        };
    }
    if let Some(ty) = ty {
        return parse_private_der(bytes, Some(ty), passphrase);
    }
    parse_private_der(bytes, None, passphrase)
}

fn parse_private_der(
    der: &[u8],
    ty: Option<&str>,
    passphrase: Option<&[u8]>,
) -> std::result::Result<KeyMaterial, String> {
    match ty {
        Some("pkcs8") => {
            if passphrase.is_some() {
                parse_pkcs8_private_der(der).or_else(|_| decrypt_pkcs8_der(der, passphrase))
            } else {
                parse_pkcs8_private_der(der)
            }
        },
        Some("pkcs1") => parse_rsa_pkcs1_private_der(der),
        Some("sec1") => parse_ec_sec1_private_der(der),
        Some(other) => Err(format!("Unsupported private DER key type: {other}")),
        None => {
            let res = parse_pkcs8_private_der(der)
                .or_else(|_| parse_rsa_pkcs1_private_der(der))
                .or_else(|_| parse_ec_sec1_private_der(der));
            if res.is_err() && passphrase.is_some() {
                decrypt_pkcs8_der(der, passphrase)
            } else {
                res
            }
        },
    }
}

fn dsa_details(obj: &Object<'_>, key: &dsa::VerifyingKey) -> Result<()> {
    obj.set("modulusLength", key.components().p().bit_width())?;
    obj.set("divisorLength", key.components().q().bit_width())
}

// These public error fields use ordinary property assignment in Node.
pub(crate) fn openssl_error(
    ctx: &Ctx<'_>,
    number: &str,
    library: &str,
    reason: &str,
    code: &str,
) -> rquickjs::Error {
    let error =
        Exception::from_message(ctx.clone(), &format!("error:{number}:{library}::{reason}"))
            .and_then(|error| {
                let obj = error.as_object();
                obj.set("library", library)?;
                obj.set("reason", reason)?;
                obj.set("code", code)?;
                Ok(error)
            });
    match error {
        Ok(error) => error.throw(),
        Err(thrown) => thrown,
    }
}

fn key_import_error(ctx: &Ctx<'_>, message: String) -> rquickjs::Error {
    if message.starts_with("Invalid PEM private key:")
        || message.starts_with("Invalid PKCS#1 RSA private key:")
        || message.starts_with("Invalid RSA private key:")
        || message.starts_with("Invalid SEC1 EC private key:")
    {
        return openssl_error(
            ctx,
            "1E08010C",
            "DECODER routines",
            "unsupported",
            "ERR_OSSL_UNSUPPORTED",
        );
    }
    if message == "Missing passphrase for encrypted private key" {
        let err = Exception::throw_message(
            ctx,
            "error:07880109:common libcrypto routines::interrupted or cancelled",
        );
        return lexe_utils::error::with_code(ctx, err, "ERR_OSSL_CRYPTO_INTERRUPTED_OR_CANCELLED");
    }
    let err = Exception::throw_message(ctx, &message);
    if message == "bad password read" {
        return lexe_utils::error::with_code(ctx, err, "ERR_OSSL_PEM_BAD_PASSWORD_READ");
    }
    if message == legacy::BAD_DECRYPT {
        lexe_utils::error::with_code(ctx, err, "ERR_OSSL_BAD_DECRYPT")
    } else {
        err
    }
}

fn parse_public_pem_or_der(
    bytes: &[u8],
    ty: Option<&str>,
    passphrase: Option<&[u8]>,
) -> std::result::Result<KeyMaterial, String> {
    let bytes = skip_ec_parameters(bytes);
    if looks_like_pem(bytes) {
        if der::pem::decode_label(bytes).is_ok_and(|label| label.ends_with("PRIVATE KEY")) {
            let private = parse_private_pem_or_der(bytes, ty, passphrase)?;
            return KeyObject::from_material(private).derive_public_material();
        }
        let (label, der) =
            der::pem::decode_vec(bytes).map_err(|e| format!("Invalid PEM public key: {e}"))?;
        return match label {
            "PUBLIC KEY" => parse_public_key_from_spki_der(&der),
            "RSA PUBLIC KEY" => parse_rsa_pkcs1_public_der(&der),
            "CERTIFICATE" => {
                let cert = x509_cert::Certificate::from_der(&der)
                    .map_err(|e| format!("Invalid X.509 certificate: {e}"))?;
                let spki_der = cert
                    .tbs_certificate()
                    .subject_public_key_info()
                    .to_der()
                    .map_err(|e| format!("Invalid certificate SPKI: {e}"))?;
                parse_public_key_from_spki_der(&spki_der)
            },
            other => Err(format!("Unsupported PEM public key label: {other}")),
        };
    }
    parse_public_der(bytes, ty, passphrase)
}

fn parse_public_der(
    der: &[u8],
    ty: Option<&str>,
    passphrase: Option<&[u8]>,
) -> std::result::Result<KeyMaterial, String> {
    match ty {
        Some("spki") => parse_public_key_from_spki_der(der),
        Some("pkcs8" | "sec1") => KeyObject::from_material(parse_private_der(der, ty, passphrase)?)
            .derive_public_material(),
        Some("pkcs1") => parse_rsa_pkcs1_public_der(der).or_else(|_| {
            KeyObject::from_material(parse_rsa_pkcs1_private_der(der)?).derive_public_material()
        }),
        Some(other) => Err(format!("Unsupported public DER key type: {other}")),
        None => parse_public_key_from_spki_der(der).or_else(|_| parse_rsa_pkcs1_public_der(der)),
    }
}

fn parse_rsa_pkcs1_private_der(der: &[u8]) -> std::result::Result<KeyMaterial, String> {
    RsaPrivateKey::from_pkcs1_der(der)
        .map_err(|e| format!("Invalid PKCS#1 RSA private key: {e}"))?;
    Ok(KeyMaterial::RsaPrivate {
        pkcs1_der: der.to_vec(),
        kind: RsaKind::Rsa,
    })
}

fn parse_rsa_pkcs1_public_der(der: &[u8]) -> std::result::Result<KeyMaterial, String> {
    RsaPublicKey::from_pkcs1_der(der).map_err(|e| format!("Invalid PKCS#1 RSA public key: {e}"))?;
    Ok(KeyMaterial::RsaPublic {
        pkcs1_der: der.to_vec(),
        kind: RsaKind::Rsa,
    })
}

fn parse_ec_sec1_private_der(der: &[u8]) -> std::result::Result<KeyMaterial, String> {
    let sec1 =
        EcPrivateKey::try_from(der).map_err(|e| format!("Invalid SEC1 EC private key: {e}"))?;
    let curve = ec_curve_from_sec1_params(sec1.parameters)
        .ok_or_else(|| "EC private key is missing supported named curve parameters".to_string())?;
    let pkcs8_der = match curve {
        KeyCurve::P256 => p256::SecretKey::from_sec1_der(der)
            .map_err(|_| "Invalid P-256 SEC1 private key".to_string())?
            .to_pkcs8_der()
            .map_err(|_| "Failed to encode P-256 PKCS#8".to_string())?
            .as_bytes()
            .to_vec(),
        KeyCurve::K256 => k256::SecretKey::from_sec1_der(der)
            .map_err(|_| "Invalid secp256k1 SEC1 private key".to_string())?
            .to_pkcs8_der()
            .map_err(|_| "Failed to encode secp256k1 PKCS#8".to_string())?
            .as_bytes()
            .to_vec(),
        KeyCurve::P384 => p384::SecretKey::from_sec1_der(der)
            .map_err(|_| "Invalid P-384 SEC1 private key".to_string())?
            .to_pkcs8_der()
            .map_err(|_| "Failed to encode P-384 PKCS#8".to_string())?
            .as_bytes()
            .to_vec(),
        KeyCurve::P521 => p521::SecretKey::from_sec1_der(der)
            .map_err(|_| "Invalid P-521 SEC1 private key".to_string())?
            .to_pkcs8_der()
            .map_err(|_| "Failed to encode P-521 PKCS#8".to_string())?
            .as_bytes()
            .to_vec(),
    };
    Ok(KeyMaterial::EcPrivate { curve, pkcs8_der })
}

fn parse_pkcs8_private_der(der: &[u8]) -> std::result::Result<KeyMaterial, String> {
    let pk_info =
        PrivateKeyInfoRef::from_der(der).map_err(|e| format!("Invalid PKCS#8 private key: {e}"))?;
    let oid = pk_info.algorithm.oid;
    if oid == crate::dh::key::OID {
        return crate::dh::key::Key::decode(
            pk_info.algorithm.parameters,
            pk_info.private_key.as_bytes(),
        )
        .map(KeyMaterial::DhPrivate);
    }
    if oid == dsa::OID {
        return dsa::SigningKey::from_pkcs8_der(der)
            .map(|k| KeyMaterial::DsaPrivate(Box::new(k)))
            .map_err(|e| e.to_string());
    }
    if oid == rfc5912::RSA_ENCRYPTION || oid == OID_RSA_PSS {
        let inner = pk_info.private_key.as_bytes();
        RsaPrivateKey::from_pkcs1_der(inner)
            .map_err(|e| format!("Invalid RSA PKCS#8 private key: {e}"))?;
        return Ok(KeyMaterial::RsaPrivate {
            pkcs1_der: inner.to_vec(),
            kind: RsaKind::parse(pk_info.algorithm)?,
        });
    }
    if oid == EC_PUBLIC_KEY_OID {
        let curve = pk_info
            .algorithm
            .parameters
            .and_then(|any| ObjectIdentifier::try_from(any).ok())
            .and_then(curve_from_oid)
            .or_else(|| {
                EcPrivateKey::try_from(pk_info.private_key.as_bytes())
                    .ok()
                    .and_then(|ec| ec_curve_from_sec1_params(ec.parameters))
            })
            .ok_or_else(|| "Unsupported EC curve in PKCS#8 key".to_string())?;
        // Normalize via PKCS#8 first, or fall back to re-encoding inner SEC1 key with outer curve
        let normalized_der = if ec_public_sec1_from_pkcs8(curve, der).is_ok() {
            der.to_vec()
        } else {
            let inner = pk_info.private_key.as_bytes();
            match curve {
                KeyCurve::P256 => p256::SecretKey::from_sec1_der(inner)
                    .map_err(|_| "Invalid P-256 PKCS#8 key".to_string())?
                    .to_pkcs8_der()
                    .map_err(|_| "Failed to encode P-256 PKCS#8".to_string())?
                    .as_bytes()
                    .to_vec(),
                KeyCurve::K256 => k256::SecretKey::from_sec1_der(inner)
                    .map_err(|_| "Invalid secp256k1 PKCS#8 key".to_string())?
                    .to_pkcs8_der()
                    .map_err(|_| "Failed to encode secp256k1 PKCS#8".to_string())?
                    .as_bytes()
                    .to_vec(),
                KeyCurve::P384 => p384::SecretKey::from_sec1_der(inner)
                    .map_err(|_| "Invalid P-384 PKCS#8 key".to_string())?
                    .to_pkcs8_der()
                    .map_err(|_| "Failed to encode P-384 PKCS#8".to_string())?
                    .as_bytes()
                    .to_vec(),
                KeyCurve::P521 => p521::SecretKey::from_sec1_der(inner)
                    .map_err(|_| "Invalid P-521 PKCS#8 key".to_string())?
                    .to_pkcs8_der()
                    .map_err(|_| "Failed to encode P-521 PKCS#8".to_string())?
                    .as_bytes()
                    .to_vec(),
            }
        };
        return Ok(KeyMaterial::EcPrivate {
            curve,
            pkcs8_der: normalized_der,
        });
    }
    if oid == rfc8410::ID_ED_25519 {
        let seed32 = unwrap_okp_private_key(pk_info.private_key.as_bytes(), 32)?;
        return Ok(KeyMaterial::Ed25519Private(seed32));
    }
    if oid == rfc8410::ID_ED_448 {
        let seed57 = unwrap_okp_private_key(pk_info.private_key.as_bytes(), 57)?;
        return Ok(KeyMaterial::Ed448Private(seed57));
    }
    if oid == rfc8410::ID_X_25519 {
        let raw32 = unwrap_okp_private_key(pk_info.private_key.as_bytes(), 32)?;
        return Ok(KeyMaterial::X25519Private(raw32));
    }
    if oid == rfc8410::ID_X_448 {
        let raw56 = unwrap_okp_private_key(pk_info.private_key.as_bytes(), 56)?;
        return Ok(KeyMaterial::X448Private(raw56));
    }
    Err(format!("Unsupported PKCS#8 key algorithm OID: {oid}"))
}

pub(crate) fn parse_public_key_from_spki_der(
    der: &[u8],
) -> std::result::Result<KeyMaterial, String> {
    let spki =
        SubjectPublicKeyInfoRef::try_from(der).map_err(|e| format!("Invalid SPKI key: {e}"))?;
    let oid = spki.algorithm.oid;
    if oid == crate::dh::key::OID {
        let raw = spki
            .subject_public_key
            .as_bytes()
            .ok_or("Invalid DH public key encoding")?;
        return crate::dh::key::Key::decode(spki.algorithm.parameters, raw)
            .map(KeyMaterial::DhPublic);
    }
    if oid == dsa::OID {
        return dsa::VerifyingKey::from_public_key_der(der)
            .map(|k| KeyMaterial::DsaPublic(Box::new(k)))
            .map_err(|e| e.to_string());
    }
    let key_bytes = spki.subject_public_key.raw_bytes();
    if oid == rfc5912::RSA_ENCRYPTION || oid == OID_RSA_PSS {
        RsaPublicKey::from_pkcs1_der(key_bytes)
            .map_err(|e| format!("Invalid RSA SPKI key: {e}"))?;
        return Ok(KeyMaterial::RsaPublic {
            pkcs1_der: key_bytes.to_vec(),
            kind: RsaKind::parse(spki.algorithm)?,
        });
    }
    if oid == EC_PUBLIC_KEY_OID {
        let curve = spki
            .algorithm
            .parameters
            .and_then(|any| ObjectIdentifier::try_from(any).ok())
            .and_then(curve_from_oid)
            .ok_or_else(|| "Unsupported EC curve in SPKI key".to_string())?;
        // Normalize compressed/hybrid/uncompressed SEC1 point to canonical uncompressed SEC1
        let sec1 = normalize_ec_point(curve, key_bytes)?;
        return Ok(KeyMaterial::EcPublic { curve, sec1 });
    }
    if oid == rfc8410::ID_ED_25519 {
        let arr: [u8; 32] = key_bytes
            .try_into()
            .map_err(|_| "Invalid Ed25519 public key length".to_string())?;
        ed25519_dalek::VerifyingKey::from_bytes(&arr)
            .map_err(|e| format!("Invalid Ed25519 public key: {e}"))?;
        return Ok(KeyMaterial::Ed25519Public(arr.to_vec()));
    }
    if oid == rfc8410::ID_ED_448 {
        let arr: [u8; 57] = key_bytes
            .try_into()
            .map_err(|_| "Invalid Ed448 public key length".to_string())?;
        ed448_goldilocks::VerifyingKey::from_bytes(&arr)
            .map_err(|e| format!("Invalid Ed448 public key: {e}"))?;
        return Ok(KeyMaterial::Ed448Public(arr.to_vec()));
    }
    if oid == rfc8410::ID_X_25519 {
        if key_bytes.len() != 32 {
            return Err("Invalid X25519 public key length".to_string());
        }
        return Ok(KeyMaterial::X25519Public(key_bytes.to_vec()));
    }
    if oid == rfc8410::ID_X_448 {
        if key_bytes.len() != 56 {
            return Err("Invalid X448 public key length".to_string());
        }
        return Ok(KeyMaterial::X448Public(key_bytes.to_vec()));
    }
    Err(format!("Unsupported SPKI key algorithm OID: {oid}"))
}

fn parse_jwk_key<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    require_private: bool,
) -> Result<KeyMaterial> {
    let kty: String = obj.get_required("kty", "key")?;
    match kty.as_str() {
        "RSA" => {
            let n = jwk_b64url_field(ctx, obj, "n")?;
            let e = jwk_b64url_field(ctx, obj, "e")?;
            if let Some(d_str) = obj.get_optional::<_, String>("d")? {
                let d = decode_b64url_str(ctx, &d_str)?;
                let p = jwk_b64url_field(ctx, obj, "p")?;
                let q = jwk_b64url_field(ctx, obj, "q")?;
                let dp = jwk_b64url_field(ctx, obj, "dp")?;
                let dq = jwk_b64url_field(ctx, obj, "dq")?;
                let qi = jwk_b64url_field(ctx, obj, "qi")?;
                let pkcs1 = rsa::pkcs1::RsaPrivateKey {
                    modulus: UintRef::new(&n).or_throw(ctx)?,
                    public_exponent: UintRef::new(&e).or_throw(ctx)?,
                    private_exponent: UintRef::new(&d).or_throw(ctx)?,
                    prime1: UintRef::new(&p).or_throw(ctx)?,
                    prime2: UintRef::new(&q).or_throw(ctx)?,
                    exponent1: UintRef::new(&dp).or_throw(ctx)?,
                    exponent2: UintRef::new(&dq).or_throw(ctx)?,
                    coefficient: UintRef::new(&qi).or_throw(ctx)?,
                    other_prime_infos: None,
                };
                let der = pkcs1.to_der().or_throw(ctx)?;
                RsaPrivateKey::from_pkcs1_der(&der).or_throw(ctx)?;
                Ok(KeyMaterial::RsaPrivate {
                    pkcs1_der: der,
                    kind: RsaKind::Rsa,
                })
            } else {
                if require_private {
                    return Err(Exception::throw_type(
                        ctx,
                        "RSA JWK is missing private exponent \"d\"",
                    ));
                }
                let pkcs1 = rsa::pkcs1::RsaPublicKey {
                    modulus: UintRef::new(&n).or_throw(ctx)?,
                    public_exponent: UintRef::new(&e).or_throw(ctx)?,
                };
                let der = pkcs1.to_der().or_throw(ctx)?;
                RsaPublicKey::from_pkcs1_der(&der).or_throw(ctx)?;
                Ok(KeyMaterial::RsaPublic {
                    pkcs1_der: der,
                    kind: RsaKind::Rsa,
                })
            }
        },
        "EC" => {
            let crv: String = obj.get_required("crv", "key")?;
            let curve = parse_ec_curve_name(&crv).ok_or_else(|| {
                Exception::throw_type(ctx, &format!("Unsupported EC JWK curve: {crv}"))
            })?;
            let coord_len = ec_coord_len(curve);
            if let Some(d_str) = obj.get_optional::<_, String>("d")? {
                let d = pad_left_bytes(decode_b64url_str(ctx, &d_str)?, coord_len);
                let pkcs8_der = match curve {
                    KeyCurve::P256 => p256::SecretKey::from_slice(&d)
                        .map_err(|_| Exception::throw_type(ctx, "Invalid P-256 JWK private key"))?
                        .to_pkcs8_der()
                        .or_throw(ctx)?
                        .as_bytes()
                        .to_vec(),
                    KeyCurve::K256 => k256::SecretKey::from_slice(&d)
                        .map_err(|_| {
                            Exception::throw_type(ctx, "Invalid secp256k1 JWK private key")
                        })?
                        .to_pkcs8_der()
                        .or_throw(ctx)?
                        .as_bytes()
                        .to_vec(),
                    KeyCurve::P384 => p384::SecretKey::from_slice(&d)
                        .map_err(|_| Exception::throw_type(ctx, "Invalid P-384 JWK private key"))?
                        .to_pkcs8_der()
                        .or_throw(ctx)?
                        .as_bytes()
                        .to_vec(),
                    KeyCurve::P521 => p521::SecretKey::from_slice(&d)
                        .map_err(|_| Exception::throw_type(ctx, "Invalid P-521 JWK private key"))?
                        .to_pkcs8_der()
                        .or_throw(ctx)?
                        .as_bytes()
                        .to_vec(),
                };
                Ok(KeyMaterial::EcPrivate { curve, pkcs8_der })
            } else {
                if require_private {
                    return Err(Exception::throw_type(
                        ctx,
                        "EC JWK is missing private coordinate \"d\"",
                    ));
                }
                let x = pad_left_bytes(jwk_b64url_field(ctx, obj, "x")?, coord_len);
                let y = pad_left_bytes(jwk_b64url_field(ctx, obj, "y")?, coord_len);
                let mut sec1 = Vec::with_capacity(1 + coord_len * 2);
                sec1.push(0x04);
                sec1.extend_from_slice(&x);
                sec1.extend_from_slice(&y);
                let sec1 = normalize_ec_point(curve, &sec1).or_throw(ctx)?;
                Ok(KeyMaterial::EcPublic { curve, sec1 })
            }
        },
        "OKP" => {
            let crv: String = obj.get_required("crv", "key")?;
            match (crv.as_str(), obj.get_optional::<_, String>("d")?) {
                ("Ed25519", Some(d_str)) => {
                    let d = decode_b64url_str(ctx, &d_str)?;
                    if d.len() != 32 {
                        return Err(Exception::throw_type(ctx, "Invalid Ed25519 JWK key length"));
                    }
                    Ok(KeyMaterial::Ed25519Private(d))
                },
                ("Ed25519", None) => {
                    if require_private {
                        return Err(Exception::throw_type(ctx, "Ed25519 JWK missing \"d\""));
                    }
                    let x = jwk_b64url_field(ctx, obj, "x")?;
                    let arr: [u8; 32] = x
                        .try_into()
                        .map_err(|_| Exception::throw_type(ctx, "Invalid Ed25519 JWK \"x\""))?;
                    ed25519_dalek::VerifyingKey::from_bytes(&arr)
                        .map_err(|_| Exception::throw_type(ctx, "Invalid Ed25519 public key"))?;
                    Ok(KeyMaterial::Ed25519Public(arr.to_vec()))
                },
                ("X25519", Some(d_str)) => {
                    let d = decode_b64url_str(ctx, &d_str)?;
                    if d.len() != 32 {
                        return Err(Exception::throw_type(ctx, "Invalid X25519 JWK key length"));
                    }
                    Ok(KeyMaterial::X25519Private(d))
                },
                ("X25519", None) => {
                    if require_private {
                        return Err(Exception::throw_type(ctx, "X25519 JWK missing \"d\""));
                    }
                    let x = jwk_b64url_field(ctx, obj, "x")?;
                    if x.len() != 32 {
                        return Err(Exception::throw_type(ctx, "Invalid X25519 JWK \"x\""));
                    }
                    Ok(KeyMaterial::X25519Public(x))
                },
                ("Ed448", Some(d_str)) => {
                    let d = decode_b64url_str(ctx, &d_str)?;
                    if d.len() != 57 {
                        return Err(Exception::throw_type(ctx, "Invalid Ed448 JWK key length"));
                    }
                    Ok(KeyMaterial::Ed448Private(d))
                },
                ("Ed448", None) => {
                    if require_private {
                        return Err(Exception::throw_type(ctx, "Ed448 JWK missing \"d\""));
                    }
                    let x = jwk_b64url_field(ctx, obj, "x")?;
                    let arr: [u8; 57] = x
                        .try_into()
                        .map_err(|_| Exception::throw_type(ctx, "Invalid Ed448 JWK \"x\""))?;
                    ed448_goldilocks::VerifyingKey::from_bytes(&arr)
                        .map_err(|_| Exception::throw_type(ctx, "Invalid Ed448 public key"))?;
                    Ok(KeyMaterial::Ed448Public(arr.to_vec()))
                },
                ("X448", Some(d_str)) => {
                    let d = decode_b64url_str(ctx, &d_str)?;
                    if d.len() != 56 {
                        return Err(Exception::throw_type(ctx, "Invalid X448 JWK key length"));
                    }
                    Ok(KeyMaterial::X448Private(d))
                },
                ("X448", None) => {
                    if require_private {
                        return Err(Exception::throw_type(ctx, "X448 JWK missing \"d\""));
                    }
                    let x = jwk_b64url_field(ctx, obj, "x")?;
                    if x.len() != 56 {
                        return Err(Exception::throw_type(ctx, "Invalid X448 JWK \"x\""));
                    }
                    Ok(KeyMaterial::X448Public(x))
                },
                _ => Err(Exception::throw_type(
                    ctx,
                    &format!("Unsupported OKP JWK curve: {crv}"),
                )),
            }
        },
        other => Err(Exception::throw_type(
            ctx,
            &format!("Unsupported JWK key type: {other}"),
        )),
    }
}

pub(crate) fn throw_code_error<T>(
    ctx: &Ctx<'_>,
    error_ctor: &str,
    code: &str,
    msg: &str,
) -> Result<T> {
    let ctor: rquickjs::Function = ctx.globals().get(error_ctor)?;
    let err: Object = ctor.call((msg,))?;
    err.set("code", code)?;
    Err(ctx.throw(err.into_value()))
}

pub(crate) fn optional_encoding<'js>(
    ctx: &Ctx<'js>,
    val: Option<Value<'js>>,
) -> Result<Option<String>> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_undefined() || v.is_null() {
        return Ok(None);
    }
    if let Some(s) = v.as_string() {
        return Ok(Some(s.to_string()?));
    }
    Err(Exception::throw_type(ctx, "encoding must be a string"))
}

pub(crate) fn value_to_bytes_with_encoding<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    encoding: Option<&str>,
    arg_name: &str,
) -> Result<Vec<u8>> {
    if let Some(s) = value.as_string() {
        return lexe_buffer::encode_string(s, encoding.filter(|label| *label != "buffer"));
    }
    if let Some(obj) = value.as_object() {
        if let Some(bytes) = ObjectBytes::from_array_buffer(obj)? {
            return Ok(bytes.as_bytes(ctx)?.to_vec());
        }
    }
    Err(Exception::throw_type(
        ctx,
        &format!(
            "The \"{arg_name}\" argument must be of type string or an instance of Buffer, TypedArray, or DataView."
        ),
    ))
}

pub(crate) fn encode_bytes_to_output<'js>(
    ctx: &Ctx<'js>,
    bytes: Vec<u8>,
    encoding: Option<&str>,
) -> Result<Value<'js>> {
    let Some(enc) = encoding else {
        return Buffer(bytes).into_js(ctx);
    };
    let normalized = enc.trim().to_ascii_lowercase();
    if normalized == "buffer" {
        return Buffer(bytes).into_js(ctx);
    }
    let out = match normalized.as_str() {
        "hex" => bytes_to_hex_string(&bytes),
        "base64" => bytes_to_b64_string(&bytes),
        "base64url" => bytes_to_b64_url_safe_string(&bytes),
        "latin1" | "binary" => bytes.iter().map(|&b| b as char).collect(),
        "utf8" | "utf-8" => String::from_utf8_lossy(&bytes).into_owned(),
        _ => Encoder::from_str(enc)
            .and_then(|e| e.encode_to_string(&bytes, true))
            .or_throw(ctx)?,
    };
    out.into_js(ctx)
}

pub(crate) fn encode_pem(label: &str, der: &[u8]) -> std::result::Result<String, String> {
    der::pem::encode_string(label, der::pem::LineEnding::LF, der)
        .map_err(|e| format!("Failed to encode PEM: {e}"))
}

pub(crate) fn parse_ec_curve_name(name: &str) -> Option<KeyCurve> {
    match name {
        "secp256k1" => Some(KeyCurve::K256),
        "P-256" | "prime256v1" | "secp256r1" => Some(KeyCurve::P256),
        "P-384" | "secp384r1" => Some(KeyCurve::P384),
        "P-521" | "secp521r1" => Some(KeyCurve::P521),
        _ => None,
    }
}

pub(crate) fn openssl_curve_name(curve: KeyCurve) -> &'static str {
    match curve {
        KeyCurve::P256 => "prime256v1",
        KeyCurve::K256 => "secp256k1",
        KeyCurve::P384 => "secp384r1",
        KeyCurve::P521 => "secp521r1",
    }
}

pub(crate) fn ec_coord_len(curve: KeyCurve) -> usize {
    match curve {
        KeyCurve::P256 => 32,
        KeyCurve::K256 => 32,
        KeyCurve::P384 => 48,
        KeyCurve::P521 => 66,
    }
}

pub(crate) fn normalize_ec_point(
    curve: KeyCurve,
    sec1: &[u8],
) -> std::result::Result<Vec<u8>, String> {
    use elliptic_curve::sec1::ToSec1Point;
    let mut normalized;
    let bytes = if matches!(sec1.first(), Some(0x06 | 0x07)) {
        // Hybrid point format (`0x06`/`0x07 || x || y`) -> validate parity then decode as `0x04`
        let expected_odd = sec1[0] == 0x07;
        let expected_len = 1 + 2 * ec_coord_len(curve);
        if sec1.len() != expected_len {
            return Err("Invalid hybrid EC public key length".into());
        }
        let actual_odd = (sec1[sec1.len() - 1] & 1) != 0;
        if actual_odd != expected_odd {
            return Err("Invalid hybrid EC public key parity bit".into());
        }
        normalized = sec1.to_vec();
        normalized[0] = 0x04;
        &normalized
    } else {
        sec1
    };

    let out = match curve {
        KeyCurve::P256 => p256::PublicKey::from_sec1_bytes(bytes)
            .map_err(|_| "Invalid P-256 public key".to_string())?
            .to_sec1_point(false)
            .as_bytes()
            .to_vec(),
        KeyCurve::K256 => k256::PublicKey::from_sec1_bytes(bytes)
            .map_err(|_| "Invalid secp256k1 public key".to_string())?
            .to_sec1_point(false)
            .as_bytes()
            .to_vec(),
        KeyCurve::P384 => p384::PublicKey::from_sec1_bytes(bytes)
            .map_err(|_| "Invalid P-384 public key".to_string())?
            .to_sec1_point(false)
            .as_bytes()
            .to_vec(),
        KeyCurve::P521 => p521::PublicKey::from_sec1_bytes(bytes)
            .map_err(|_| "Invalid P-521 public key".to_string())?
            .to_sec1_point(false)
            .as_bytes()
            .to_vec(),
    };
    Ok(out)
}

fn ec_curve_from_sec1_params(params: Option<sec1::EcParameters>) -> Option<KeyCurve> {
    match params? {
        sec1::EcParameters::NamedCurve(oid) => curve_from_oid(oid),
    }
}

fn curve_from_oid(oid: ObjectIdentifier) -> Option<KeyCurve> {
    if oid == OID_SECP256K1 {
        Some(KeyCurve::K256)
    } else if oid == OID_PRIME256V1 {
        Some(KeyCurve::P256)
    } else if oid == OID_SECP384R1 {
        Some(KeyCurve::P384)
    } else if oid == OID_SECP521R1 {
        Some(KeyCurve::P521)
    } else {
        None
    }
}

fn curve_oid(curve: KeyCurve) -> ObjectIdentifier {
    match curve {
        KeyCurve::P256 => OID_PRIME256V1,
        KeyCurve::K256 => OID_SECP256K1,
        KeyCurve::P384 => OID_SECP384R1,
        KeyCurve::P521 => OID_SECP521R1,
    }
}

fn ec_public_sec1_from_pkcs8(
    curve: KeyCurve,
    pkcs8_der: &[u8],
) -> std::result::Result<Vec<u8>, String> {
    use elliptic_curve::sec1::ToSec1Point;
    match curve {
        KeyCurve::P256 => Ok(p256::SecretKey::from_pkcs8_der(pkcs8_der)
            .map_err(|_| "Invalid P-256 private key".to_string())?
            .public_key()
            .to_sec1_point(false)
            .as_bytes()
            .to_vec()),
        KeyCurve::K256 => Ok(k256::SecretKey::from_pkcs8_der(pkcs8_der)
            .map_err(|_| "Invalid secp256k1 private key".to_string())?
            .public_key()
            .to_sec1_point(false)
            .as_bytes()
            .to_vec()),
        KeyCurve::P384 => Ok(p384::SecretKey::from_pkcs8_der(pkcs8_der)
            .map_err(|_| "Invalid P-384 private key".to_string())?
            .public_key()
            .to_sec1_point(false)
            .as_bytes()
            .to_vec()),
        KeyCurve::P521 => Ok(p521::SecretKey::from_pkcs8_der(pkcs8_der)
            .map_err(|_| "Invalid P-521 private key".to_string())?
            .public_key()
            .to_sec1_point(false)
            .as_bytes()
            .to_vec()),
    }
}

fn ec_sec1_from_pkcs8(curve: KeyCurve, pkcs8_der: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let doc = match curve {
        KeyCurve::P256 => p256::SecretKey::from_pkcs8_der(pkcs8_der)
            .map_err(|_| "Invalid P-256 private key".to_string())?
            .to_sec1_der(),
        KeyCurve::K256 => k256::SecretKey::from_pkcs8_der(pkcs8_der)
            .map_err(|_| "Invalid secp256k1 private key".to_string())?
            .to_sec1_der(),
        KeyCurve::P384 => p384::SecretKey::from_pkcs8_der(pkcs8_der)
            .map_err(|_| "Invalid P-384 private key".to_string())?
            .to_sec1_der(),
        KeyCurve::P521 => p521::SecretKey::from_pkcs8_der(pkcs8_der)
            .map_err(|_| "Invalid P-521 private key".to_string())?
            .to_sec1_der(),
    }
    .map_err(|_| "Failed to encode EC SEC1 private key".to_string())?;
    Ok(doc.to_vec())
}

fn ec_xy_from_sec1(
    curve: KeyCurve,
    sec1: &[u8],
) -> std::result::Result<(Vec<u8>, Vec<u8>), String> {
    let coord_len = ec_coord_len(curve);
    if sec1.len() != 1 + coord_len * 2 || sec1[0] != 0x04 {
        return Err("Invalid uncompressed EC point".to_string());
    }
    Ok((
        sec1[1..1 + coord_len].to_vec(),
        sec1[1 + coord_len..].to_vec(),
    ))
}

type EcXyd = (Vec<u8>, Vec<u8>, Vec<u8>);

fn ec_xyd_from_pkcs8(curve: KeyCurve, pkcs8_der: &[u8]) -> std::result::Result<EcXyd, String> {
    use elliptic_curve::sec1::ToSec1Point;
    match curve {
        KeyCurve::P256 => {
            let sk = p256::SecretKey::from_pkcs8_der(pkcs8_der)
                .map_err(|_| "Invalid P-256 private key".to_string())?;
            let pt = sk.public_key().to_sec1_point(false);
            Ok((
                pt.x().unwrap().to_vec(),
                pt.y().unwrap().to_vec(),
                sk.to_bytes().to_vec(),
            ))
        },
        KeyCurve::K256 => {
            let sk = k256::SecretKey::from_pkcs8_der(pkcs8_der)
                .map_err(|_| "Invalid secp256k1 private key".to_string())?;
            let pt = sk.public_key().to_sec1_point(false);
            Ok((
                pt.x().unwrap().to_vec(),
                pt.y().unwrap().to_vec(),
                sk.to_bytes().to_vec(),
            ))
        },
        KeyCurve::P384 => {
            let sk = p384::SecretKey::from_pkcs8_der(pkcs8_der)
                .map_err(|_| "Invalid P-384 private key".to_string())?;
            let pt = sk.public_key().to_sec1_point(false);
            Ok((
                pt.x().unwrap().to_vec(),
                pt.y().unwrap().to_vec(),
                sk.to_bytes().to_vec(),
            ))
        },
        KeyCurve::P521 => {
            let sk = p521::SecretKey::from_pkcs8_der(pkcs8_der)
                .map_err(|_| "Invalid P-521 private key".to_string())?;
            let pt = sk.public_key().to_sec1_point(false);
            Ok((
                pt.x().unwrap().to_vec(),
                pt.y().unwrap().to_vec(),
                sk.to_bytes().to_vec(),
            ))
        },
    }
}

fn unwrap_okp_private_key(raw: &[u8], expected_len: usize) -> std::result::Result<Vec<u8>, String> {
    if raw.len() == expected_len {
        return Ok(raw.to_vec());
    }
    let octet = <&OctetStringRef>::from_der(raw)
        .map_err(|_| "Invalid OKP private key OCTET STRING".to_string())?;
    if octet.as_bytes().len() != expected_len {
        return Err(format!("OKP private key must be {expected_len} bytes"));
    }
    Ok(octet.as_bytes().to_vec())
}

fn encode_okp_pkcs8(oid: ObjectIdentifier, raw32: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let inner = OctetStringRef::new(raw32)
        .and_then(|o| o.to_der())
        .map_err(|e| format!("Failed to encode OKP key: {e}"))?;
    let info = PrivateKeyInfoRef {
        algorithm: AlgorithmIdentifierRef {
            oid,
            parameters: None,
        },
        private_key: OctetStringRef::new(&inner).map_err(|e| format!("{e}"))?,
        public_key: None,
    };
    info.to_der()
        .map_err(|e| format!("Failed to encode PKCS#8: {e}"))
}

fn encode_okp_spki(oid: ObjectIdentifier, raw32: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let spki = SubjectPublicKeyInfoRef {
        algorithm: AlgorithmIdentifierRef {
            oid,
            parameters: None,
        },
        subject_public_key: BitStringRef::from_bytes(raw32)
            .map_err(|e| format!("Invalid OKP public key: {e}"))?,
    };
    spki.to_der()
        .map_err(|e| format!("Failed to encode SPKI: {e}"))
}

fn format_exported_key<'js>(
    ctx: &Ctx<'js>,
    fmt: &str,
    pem_label: &str,
    der_bytes: Vec<u8>,
) -> Result<Value<'js>> {
    match fmt {
        "der" => Buffer(der_bytes).into_js(ctx),
        "pem" => encode_pem(pem_label, &der_bytes)
            .or_throw(ctx)?
            .into_js(ctx),
        other => Err(Exception::throw_type(
            ctx,
            &format!("Unsupported key export format: {other}"),
        )),
    }
}

fn looks_like_pem(bytes: &[u8]) -> bool {
    bytes.windows(11).any(|w| w == b"-----BEGIN ")
}

fn jwk_b64url_field<'js>(ctx: &Ctx<'js>, obj: &Object<'js>, field: &str) -> Result<Vec<u8>> {
    let s: String = obj.get_required(field, "key")?;
    decode_b64url_str(ctx, &s)
}

fn decode_b64url_str(ctx: &Ctx<'_>, s: &str) -> Result<Vec<u8>> {
    bytes_from_b64_url_safe(s.trim_end_matches('=').as_bytes()).or_throw(ctx)
}

fn pad_left_bytes(bytes: Vec<u8>, target_len: usize) -> Vec<u8> {
    if bytes.len() >= target_len {
        return bytes;
    }
    let mut padded = vec![0u8; target_len - bytes.len()];
    padded.extend_from_slice(&bytes);
    padded
}

fn be_bytes_to_u64(bytes: &[u8]) -> Option<u64> {
    if bytes.len() > 8 {
        return None;
    }
    let mut buf = [0u8; 8];
    buf[8 - bytes.len()..].copy_from_slice(bytes);
    Some(u64::from_be_bytes(buf))
}
