// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Classic Node `node:crypto` primitives:
//! `timingSafeEqual`, `hkdf`, `hkdfSync`, `ECDH` / `createECDH`, `diffieHellman`, `sign`, `verify`.

use ed25519_dalek::{Signature as EdSignature, Signer, Verifier};
use elliptic_curve::{sec1::ToSec1Point, Generate};
use k256::{
    ecdsa::{Signature as K256Sig, SigningKey as K256SignKey, VerifyingKey as K256VerifyKey},
    SecretKey as K256Secret,
};
use lexe_buffer::Buffer;
use lexe_context::CtxExtension;
use lexe_utils::{bytes::ObjectBytes, error::ErrorExtensions, result::ResultExt};
use p256::{
    ecdsa::{Signature as P256Sig, SigningKey as P256SignKey, VerifyingKey as P256VerifyKey},
    SecretKey as P256Secret,
};
use p384::{
    ecdsa::{Signature as P384Sig, SigningKey as P384SignKey, VerifyingKey as P384VerifyKey},
    SecretKey as P384Secret,
};
use p521::{
    ecdsa::{Signature as P521Sig, SigningKey as P521SignKey, VerifyingKey as P521VerifyKey},
    SecretKey as P521Secret,
};
use pkcs8::DecodePrivateKey;
use rquickjs::{
    class::Trace, function::Opt, prelude::This, ArrayBuffer, Class, Ctx, Exception, FromJs,
    Function, IntoJs, JsLifetime, Null, Object, Result, Value,
};
use rsa::{
    pkcs1::{DecodeRsaPrivateKey, DecodeRsaPublicKey},
    pss::{Pss, PssWithMgf},
    sha2::{Sha256, Sha384, Sha512},
    signature::hazmat::{PrehashSigner, PrehashVerifier},
    traits::PublicKeyParts,
    Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey,
};
use sha1::Sha1;

use crate::{
    hash::HashAlgorithm,
    key_object::KeyCurve,
    key_object::{
        ec_coord_len, encode_bytes_to_output, normalize_ec_point, optional_encoding,
        parse_ec_curve_name, parse_private_key_value, parse_public_key_value, throw_code_error,
        value_to_bytes_with_encoding, KeyMaterial, KeyObject,
    },
    provider::{CryptoProvider, SimpleDigest},
    rsa::{RSA_PKCS1_PADDING, RSA_PKCS1_PSS_PADDING, RSA_PSS_SALTLEN_DIGEST},
    CRYPTO_PROVIDER,
};

fn throw_range_with_code<T>(ctx: &Ctx<'_>, code: &str, msg: &str) -> Result<T> {
    let ctor: Function = ctx.globals().get("RangeError")?;
    let err: Object = ctor.call((msg,))?;
    err.set("code", code)?;
    Err(ctx.throw(err.into_value()))
}

pub fn timing_safe_equal<'js>(ctx: Ctx<'js>, a: Value<'js>, b: Value<'js>) -> Result<bool> {
    let input = |value: Value<'js>, name: &str| -> Result<ObjectBytes<'js>> {
        let invalid = || {
            lexe_utils::error::with_code(
                &ctx,
                Exception::throw_type(&ctx, &format!("The \"{name}\" argument must be an instance of ArrayBuffer, Buffer, TypedArray, or DataView.")),
                "ERR_INVALID_ARG_TYPE",
            )
        };
        let obj = value.as_object().ok_or_else(invalid)?;
        ObjectBytes::from_array_buffer(obj)?.ok_or_else(invalid)
    };
    let a_bytes = input(a, "buf1")?;
    let b_bytes = input(b, "buf2")?;

    let a_slice = a_bytes.as_bytes(&ctx)?;
    let b_slice = b_bytes.as_bytes(&ctx)?;
    if a_slice.len() != b_slice.len() {
        return throw_range_with_code(
            &ctx,
            "ERR_CRYPTO_TIMING_SAFE_EQUAL_LENGTH",
            "Input buffers must have the same byte length",
        );
    }
    let mut diff = 0u8;
    for (&x, &y) in a_slice.iter().zip(b_slice.iter()) {
        diff |= x ^ y;
    }
    Ok(diff == 0)
}

struct HkdfParams {
    ikm: Vec<u8>,
    salt: Vec<u8>,
    info: Vec<u8>,
    keylen: usize,
    digest: HashAlgorithm,
}

impl HkdfParams {
    fn derive(self) -> std::result::Result<Vec<u8>, crate::provider::CryptoError> {
        if self.keylen == 0 {
            return Ok(Vec::new());
        }
        CRYPTO_PROVIDER.hkdf_derive_key(&self.ikm, &self.salt, &self.info, self.keylen, self.digest)
    }
}

fn parse_hkdf<'js>(
    ctx: &Ctx<'js>,
    digest: String,
    ikm: Value<'js>,
    salt: Value<'js>,
    info: Value<'js>,
    keylen: i64,
) -> Result<HkdfParams> {
    let hash_alg = crate::kdf::kdf_digest(ctx, &digest)?;
    if keylen < 0 {
        return throw_range_with_code(
            ctx,
            "ERR_OUT_OF_RANGE",
            "The value of \"keylen\" is out of range. It must be >= 0",
        );
    }
    let keylen = keylen as usize;
    let max_len = 255 * hash_alg.digest_len();
    if keylen > max_len {
        return throw_range_with_code(
            ctx,
            "ERR_CRYPTO_INVALID_KEYLEN",
            &format!("keylen ({keylen}) exceeds maximum HKDF length ({max_len})"),
        );
    }

    let ikm_bytes = if let Ok(ko) = Class::<KeyObject>::from_js(ctx, ikm.clone()) {
        match &ko.borrow().material {
            KeyMaterial::Secret(b) => b.to_vec(),
            _ => {
                return Err(Exception::throw_type(
                    ctx,
                    "Only secret KeyObject is supported for HKDF ikm",
                ))
            },
        }
    } else {
        value_to_bytes_with_encoding(ctx, &ikm, Some("utf8"), "ikm")?
    };
    let salt_bytes = value_to_bytes_with_encoding(ctx, &salt, Some("utf8"), "salt")?;
    let info_bytes = value_to_bytes_with_encoding(ctx, &info, Some("utf8"), "info")?;

    Ok(HkdfParams {
        ikm: ikm_bytes,
        salt: salt_bytes,
        info: info_bytes,
        keylen,
        digest: hash_alg,
    })
}

pub fn hkdf_sync<'js>(
    ctx: Ctx<'js>,
    digest: String,
    ikm: Value<'js>,
    salt: Value<'js>,
    info: Value<'js>,
    keylen: i64,
) -> Result<ArrayBuffer<'js>> {
    let out = parse_hkdf(&ctx, digest, ikm, salt, info, keylen)?
        .derive()
        .or_throw(&ctx)?;
    ArrayBuffer::new(ctx, out)
}

pub fn hkdf<'js>(
    ctx: Ctx<'js>,
    digest: String,
    ikm: Value<'js>,
    salt: Value<'js>,
    info: Value<'js>,
    keylen: i64,
    callback: Function<'js>,
) -> Result<()> {
    let params = parse_hkdf(&ctx, digest, ikm, salt, info, keylen)?;
    let request = lexe_async_hooks::NativeRequest::new(&ctx, "HKDFREQUEST")?;
    ctx.clone().spawn_exit(async move {
        let derived = lexe_utils::trace_events::spawn_blocking("crypto", move || params.derive())
            .await
            .map_err(|e| e.to_string())
            .and_then(|v| v.map_err(|e| e.to_string()));
        let _scope = request.enter()?;
        match derived {
            Ok(bytes) => {
                let ab = ArrayBuffer::new(ctx.clone(), bytes)?;
                let _: () = callback.call((Null.into_js(&ctx), ab))?;
            },
            Err(err) => {
                let js_err = Exception::throw_message(&ctx, &err).into_value(&ctx)?;
                let _: () = callback.call((js_err,))?;
            },
        }
        Ok::<_, rquickjs::Error>(())
    })?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EcPointFormat {
    Uncompressed,
    Compressed,
    Hybrid,
}

impl EcPointFormat {
    fn from_opt<'js>(ctx: &Ctx<'js>, val: Option<Value<'js>>) -> Result<Self> {
        let Some(v) = val else {
            return Ok(Self::Uncompressed);
        };
        if v.is_undefined() || v.is_null() {
            return Ok(Self::Uncompressed);
        }
        let text: String = ctx
            .globals()
            .get::<_, Function>("String")?
            .call((v.clone(),))?;
        match (v.is_string(), text.as_str()) {
            (true, "uncompressed") => Ok(Self::Uncompressed),
            (true, "compressed") => Ok(Self::Compressed),
            (true, "hybrid") => Ok(Self::Hybrid),
            _ => throw_code_error(
                ctx,
                "TypeError",
                "ERR_CRYPTO_ECDH_INVALID_FORMAT",
                &format!("Invalid ECDH format: {text}"),
            ),
        }
    }
}

#[rquickjs::class]
#[derive(Trace, JsLifetime)]
pub struct ECDH {
    #[qjs(skip_trace)]
    curve: KeyCurve,
    private_scalar: Option<Vec<u8>>,
    public_uncompressed: Option<Vec<u8>>,
    matching_pair: bool,
}

impl ECDH {
    fn derive_pub_from_scalar(
        curve: KeyCurve,
        scalar: &[u8],
    ) -> std::result::Result<(Vec<u8>, Vec<u8>), String> {
        let coord_len = ec_coord_len(curve);
        if scalar.len() > coord_len {
            return Err("Invalid ECDH private key length".into());
        }
        let mut padded = vec![0u8; coord_len - scalar.len()];
        padded.extend_from_slice(scalar);
        let pub_bytes = match curve {
            KeyCurve::P256 => {
                let sk = P256Secret::from_slice(&padded)
                    .map_err(|_| "Invalid P-256 private key".to_string())?;
                sk.public_key().to_sec1_point(false).as_bytes().to_vec()
            },
            KeyCurve::K256 => {
                let sk = K256Secret::from_slice(&padded)
                    .map_err(|_| "Invalid secp256k1 private key".to_string())?;
                sk.public_key().to_sec1_point(false).as_bytes().to_vec()
            },
            KeyCurve::P384 => {
                let sk = P384Secret::from_slice(&padded)
                    .map_err(|_| "Invalid P-384 private key".to_string())?;
                sk.public_key().to_sec1_point(false).as_bytes().to_vec()
            },
            KeyCurve::P521 => {
                let sk = P521Secret::from_slice(&padded)
                    .map_err(|_| "Invalid P-521 private key".to_string())?;
                sk.public_key().to_sec1_point(false).as_bytes().to_vec()
            },
        };
        Ok((padded, pub_bytes))
    }

    fn format_point(
        curve: KeyCurve,
        uncompressed: &[u8],
        fmt: EcPointFormat,
    ) -> std::result::Result<Vec<u8>, String> {
        match fmt {
            EcPointFormat::Uncompressed => Ok(uncompressed.to_vec()),
            EcPointFormat::Compressed => match curve {
                KeyCurve::P256 => Ok(p256::PublicKey::from_sec1_bytes(uncompressed)
                    .map_err(|_| "Invalid P-256 point".to_string())?
                    .to_sec1_point(true)
                    .as_bytes()
                    .to_vec()),
                KeyCurve::K256 => Ok(k256::PublicKey::from_sec1_bytes(uncompressed)
                    .map_err(|_| "Invalid secp256k1 point".to_string())?
                    .to_sec1_point(true)
                    .as_bytes()
                    .to_vec()),
                KeyCurve::P384 => Ok(p384::PublicKey::from_sec1_bytes(uncompressed)
                    .map_err(|_| "Invalid P-384 point".to_string())?
                    .to_sec1_point(true)
                    .as_bytes()
                    .to_vec()),
                KeyCurve::P521 => Ok(p521::PublicKey::from_sec1_bytes(uncompressed)
                    .map_err(|_| "Invalid P-521 point".to_string())?
                    .to_sec1_point(true)
                    .as_bytes()
                    .to_vec()),
            },
            EcPointFormat::Hybrid => {
                let mut out = uncompressed.to_vec();
                let is_odd = (out[out.len() - 1] & 1) != 0;
                out[0] = if is_odd { 0x07 } else { 0x06 };
                Ok(out)
            },
        }
    }
}

#[rquickjs::methods]
impl ECDH {
    #[qjs(constructor)]
    pub fn constructor(ctx: Ctx<'_>) -> Result<Self> {
        Err(Exception::throw_type(&ctx, "Illegal constructor"))
    }

    #[qjs(rename = "generateKeys")]
    pub fn generate_keys<'js>(
        &mut self,
        ctx: Ctx<'js>,
        encoding: Opt<Value<'js>>,
        format: Opt<Value<'js>>,
    ) -> Result<Value<'js>> {
        let enc = optional_encoding(&ctx, encoding.0)?;
        let fmt = EcPointFormat::from_opt(&ctx, format.0)?;
        let mut rng = rand::rng();
        let (priv_bytes, pub_uncompressed) = match self.curve {
            KeyCurve::P256 => {
                let sk = P256Secret::try_generate_from_rng(&mut rng)
                    .map_err(|_| Exception::throw_message(&ctx, "Key generation failed"))?;
                (
                    sk.to_bytes().to_vec(),
                    sk.public_key().to_sec1_point(false).as_bytes().to_vec(),
                )
            },
            KeyCurve::K256 => {
                let sk = K256Secret::try_generate_from_rng(&mut rng)
                    .map_err(|_| Exception::throw_message(&ctx, "Key generation failed"))?;
                (
                    sk.to_bytes().to_vec(),
                    sk.public_key().to_sec1_point(false).as_bytes().to_vec(),
                )
            },
            KeyCurve::P384 => {
                let sk = P384Secret::try_generate_from_rng(&mut rng)
                    .map_err(|_| Exception::throw_message(&ctx, "Key generation failed"))?;
                (
                    sk.to_bytes().to_vec(),
                    sk.public_key().to_sec1_point(false).as_bytes().to_vec(),
                )
            },
            KeyCurve::P521 => {
                let sk = P521Secret::try_generate_from_rng(&mut rng)
                    .map_err(|_| Exception::throw_message(&ctx, "Key generation failed"))?;
                (
                    sk.to_bytes().to_vec(),
                    sk.public_key().to_sec1_point(false).as_bytes().to_vec(),
                )
            },
        };
        let formatted = Self::format_point(self.curve, &pub_uncompressed, fmt).or_throw(&ctx)?;
        self.private_scalar = Some(priv_bytes);
        self.public_uncompressed = Some(pub_uncompressed);
        self.matching_pair = true;
        encode_bytes_to_output(&ctx, formatted, enc.as_deref())
    }

    #[qjs(rename = "getPublicKey")]
    pub fn get_public_key<'js>(
        &self,
        ctx: Ctx<'js>,
        encoding: Opt<Value<'js>>,
        format: Opt<Value<'js>>,
    ) -> Result<Value<'js>> {
        let enc = optional_encoding(&ctx, encoding.0)?;
        let fmt = EcPointFormat::from_opt(&ctx, format.0)?;
        let Some(ref pub_uncompressed) = self.public_uncompressed else {
            return throw_code_error(
                &ctx,
                "Error",
                "ERR_CRYPTO_OPERATION_FAILED",
                "Failed to get ECDH public key",
            );
        };
        let formatted = Self::format_point(self.curve, pub_uncompressed, fmt).or_throw(&ctx)?;
        encode_bytes_to_output(&ctx, formatted, enc.as_deref())
    }

    #[qjs(rename = "getPrivateKey")]
    pub fn get_private_key<'js>(
        &self,
        ctx: Ctx<'js>,
        encoding: Opt<Value<'js>>,
    ) -> Result<Value<'js>> {
        let enc = optional_encoding(&ctx, encoding.0)?;
        let Some(ref priv_bytes) = self.private_scalar else {
            return throw_code_error(
                &ctx,
                "Error",
                "ERR_CRYPTO_OPERATION_FAILED",
                "Failed to get ECDH private key",
            );
        };
        encode_bytes_to_output(&ctx, priv_bytes.clone(), enc.as_deref())
    }

    #[qjs(rename = "setPrivateKey")]
    pub fn set_private_key<'js>(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        private_key: Value<'js>,
        encoding: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let enc = optional_encoding(&ctx, encoding.0)?;
        let raw = value_to_bytes_with_encoding(&ctx, &private_key, enc.as_deref(), "privateKey")?;
        {
            let mut inner = this.0.borrow_mut();
            let Ok((scalar, pub_bytes)) = Self::derive_pub_from_scalar(inner.curve, &raw) else {
                return throw_code_error(
                    &ctx,
                    "RangeError",
                    "ERR_CRYPTO_INVALID_KEYTYPE",
                    "Private key is not valid for specified curve.",
                );
            };
            inner.private_scalar = Some(scalar);
            inner.public_uncompressed = Some(pub_bytes);
            inner.matching_pair = true;
        }
        Ok(this.0)
    }

    #[qjs(rename = "setPublicKey")]
    pub fn set_public_key<'js>(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        public_key: Value<'js>,
        encoding: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let enc = optional_encoding(&ctx, encoding.0)?;
        let raw = value_to_bytes_with_encoding(&ctx, &public_key, enc.as_deref(), "publicKey")?;
        let curve = this.0.try_borrow()?.curve;
        // Validate before modifying either half of the existing pair.
        let Ok(point) = normalize_ec_point(curve, &raw) else {
            return throw_code_error(
                &ctx,
                "Error",
                "ERR_CRYPTO_OPERATION_FAILED",
                "Failed to convert Buffer to EC_POINT",
            );
        };
        {
            let mut inner = this.0.try_borrow_mut()?;
            inner.matching_pair = inner.private_scalar.as_deref().is_some_and(|secret| {
                Self::derive_pub_from_scalar(curve, secret).is_ok_and(|(_, public)| point == public)
            });
            inner.public_uncompressed = Some(point);
        }
        Ok(this.0)
    }

    #[qjs(rename = "computeSecret")]
    pub fn compute_secret<'js>(
        &self,
        ctx: Ctx<'js>,
        other_public_key: Value<'js>,
        input_encoding: Opt<Value<'js>>,
        output_encoding: Opt<Value<'js>>,
    ) -> Result<Value<'js>> {
        let in_enc = optional_encoding(&ctx, input_encoding.0)?;
        let out_enc = optional_encoding(&ctx, output_encoding.0)?;
        let Some(priv_bytes) = self.private_scalar.as_ref().filter(|_| self.matching_pair) else {
            return throw_code_error(
                &ctx,
                "RangeError",
                "ERR_CRYPTO_INVALID_KEYPAIR",
                "Invalid key pair",
            );
        };
        let peer_raw = value_to_bytes_with_encoding(
            &ctx,
            &other_public_key,
            in_enc.as_deref(),
            "otherPublicKey",
        )?;
        let Ok(peer_sec1) = normalize_ec_point(self.curve, &peer_raw) else {
            return throw_code_error(
                &ctx,
                "Error",
                "ERR_CRYPTO_ECDH_INVALID_PUBLIC_KEY",
                "Public key is not valid for specified curve",
            );
        };
        let shared = match self.curve {
            KeyCurve::P256 => {
                let sk = P256Secret::from_slice(priv_bytes).or_throw(&ctx)?;
                let pk = p256::PublicKey::from_sec1_bytes(&peer_sec1).or_throw(&ctx)?;
                p256::elliptic_curve::ecdh::diffie_hellman(sk.to_nonzero_scalar(), pk.as_affine())
                    .raw_secret_bytes()
                    .to_vec()
            },
            KeyCurve::K256 => {
                let sk = K256Secret::from_slice(priv_bytes).or_throw(&ctx)?;
                let pk = k256::PublicKey::from_sec1_bytes(&peer_sec1).or_throw(&ctx)?;
                k256::elliptic_curve::ecdh::diffie_hellman(sk.to_nonzero_scalar(), pk.as_affine())
                    .raw_secret_bytes()
                    .to_vec()
            },
            KeyCurve::P384 => {
                let sk = P384Secret::from_slice(priv_bytes).or_throw(&ctx)?;
                let pk = p384::PublicKey::from_sec1_bytes(&peer_sec1).or_throw(&ctx)?;
                p384::elliptic_curve::ecdh::diffie_hellman(sk.to_nonzero_scalar(), pk.as_affine())
                    .raw_secret_bytes()
                    .to_vec()
            },
            KeyCurve::P521 => {
                let sk = P521Secret::from_slice(priv_bytes).or_throw(&ctx)?;
                let pk = p521::PublicKey::from_sec1_bytes(&peer_sec1).or_throw(&ctx)?;
                p521::elliptic_curve::ecdh::diffie_hellman(sk.to_nonzero_scalar(), pk.as_affine())
                    .raw_secret_bytes()
                    .to_vec()
            },
        };
        encode_bytes_to_output(&ctx, shared, out_enc.as_deref())
    }

    #[qjs(static, rename = "convertKey")]
    pub fn convert_key<'js>(
        ctx: Ctx<'js>,
        key: Value<'js>,
        curve_name: String,
        input_encoding: Opt<Value<'js>>,
        output_encoding: Opt<Value<'js>>,
        format: Opt<Value<'js>>,
    ) -> Result<Value<'js>> {
        let curve = parse_ec_curve_name(&curve_name)
            .ok_or_else(|| Exception::throw_type(&ctx, "Invalid EC curve name"))?;
        let in_enc = optional_encoding(&ctx, input_encoding.0)?;
        let out_enc = optional_encoding(&ctx, output_encoding.0)?;
        let fmt = EcPointFormat::from_opt(&ctx, format.0)?;
        let raw = value_to_bytes_with_encoding(&ctx, &key, in_enc.as_deref(), "key")?;
        let uncompressed = normalize_ec_point(curve, &raw)
            .map_err(|_| Exception::throw_message(&ctx, "Failed to convert Buffer to EC_POINT"))?;
        let formatted = Self::format_point(curve, &uncompressed, fmt).or_throw(&ctx)?;
        encode_bytes_to_output(&ctx, formatted, out_enc.as_deref())
    }
}

pub fn create_ecdh<'js>(ctx: Ctx<'js>, curve_name: String) -> Result<Class<'js, ECDH>> {
    let curve = parse_ec_curve_name(&curve_name)
        .ok_or_else(|| Exception::throw_type(&ctx, "Invalid EC curve name"))?;
    Class::instance(
        ctx,
        ECDH {
            curve,
            private_scalar: None,
            public_uncompressed: None,
            matching_pair: false,
        },
    )
}

pub fn diffie_hellman<'js>(
    ctx: Ctx<'js>,
    options: Object<'js>,
    callback: Opt<Function<'js>>,
) -> Result<Value<'js>> {
    let priv_key = parse_private_key_value(&ctx, options.get("privateKey")?)?.material;
    let pub_key = parse_public_key_value(&ctx, options.get("publicKey")?)?.material;
    let derive = move || derive_secret(&priv_key, &pub_key);
    let Some(callback) = callback.0 else {
        return Buffer(derive().or_throw(&ctx)?).into_js(&ctx);
    };
    let request = lexe_async_hooks::NativeRequest::new(&ctx, "DERIVEBITSREQUEST")?;
    ctx.clone().spawn_exit(async move {
        let result = lexe_utils::trace_events::spawn_blocking("crypto", derive)
            .await
            .map_err(|e| e.to_string())
            .and_then(|v| v);
        let _scope = request.enter()?;
        match result {
            Ok(bytes) => callback.call::<_, ()>((Null, Buffer(bytes)))?,
            Err(msg) => {
                let err = Exception::throw_message(&ctx, &msg).into_value(&ctx)?;
                callback.call::<_, ()>((err,))?;
            },
        }
        Ok::<_, rquickjs::Error>(())
    })?;
    Ok(Value::new_undefined(options.ctx().clone()))
}

fn derive_secret(
    private: &KeyMaterial,
    public: &KeyMaterial,
) -> std::result::Result<Vec<u8>, String> {
    match (private, public) {
        (KeyMaterial::DhPrivate(key), KeyMaterial::DhPublic(peer)) => key.secret(peer),
        (KeyMaterial::X25519Private(priv32), KeyMaterial::X25519Public(pub32)) => CRYPTO_PROVIDER
            .x25519_derive_bits(priv32, pub32)
            .map_err(|_| "failed during derivation".to_owned()),
        (KeyMaterial::X448Private(priv56), KeyMaterial::X448Public(pub56)) => {
            let priv_arr: [u8; 56] = priv56
                .as_slice()
                .try_into()
                .map_err(|_| "Invalid X448 private key")?;
            let pub_key = x448::PublicKey::from_bytes(pub56).ok_or("Invalid X448 public key")?;
            let secret = x448::StaticSecret::from(priv_arr);
            Ok(secret.diffie_hellman(&pub_key).as_bytes().to_vec())
        },
        (
            KeyMaterial::EcPrivate {
                curve: c1,
                pkcs8_der,
            },
            KeyMaterial::EcPublic { curve: c2, sec1 },
        ) => {
            if c1 != c2 {
                return Err("mismatching domain parameters".into());
            }
            let curve = match c1 {
                KeyCurve::P256 => crate::subtle::EllipticCurve::P256,
                KeyCurve::P384 => crate::subtle::EllipticCurve::P384,
                KeyCurve::P521 => crate::subtle::EllipticCurve::P521,
                KeyCurve::K256 => {
                    let sk = K256Secret::from_pkcs8_der(pkcs8_der).map_err(|_| "Invalid EC key")?;
                    let pk = k256::PublicKey::from_sec1_bytes(sec1)
                        .map_err(|_| "Invalid EC public key")?;
                    return Ok(
                        k256::ecdh::diffie_hellman(sk.to_nonzero_scalar(), pk.as_affine())
                            .raw_secret_bytes()
                            .to_vec(),
                    );
                },
            };
            CRYPTO_PROVIDER
                .ecdh_derive_bits(curve, pkcs8_der, sec1)
                .map_err(|e| e.to_string())
        },
        _ => Err("Keys must be compatible DH, EC, X25519, or X448 keys for diffieHellman".into()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DsaEncoding {
    Der,
    IeeeP1363,
}

pub(crate) struct SignVerifyKeyAndOpts {
    pub(crate) key: KeyObject,
    pub(crate) padding: Option<i32>,
    pub(crate) salt_length: Option<i32>,
    pub(crate) dsa_encoding: DsaEncoding,
}

fn invalid_sign_option<'js, T>(ctx: &Ctx<'js>, key: &str, value: Value<'js>) -> Result<T> {
    let inspect: Function = ctx.eval("require('node:util').inspect")?;
    let received: String = inspect.call((value,))?;
    throw_code_error(
        ctx,
        "TypeError",
        "ERR_INVALID_ARG_VALUE",
        &format!("The property 'options.{key}' is invalid. Received {received}"),
    )
}

fn sign_integer(obj: &Object<'_>, name: &str) -> Result<Option<i32>> {
    let value: Value = obj.get(name)?;
    if value.is_undefined() {
        return Ok(None);
    }
    if let Some(n) = value.as_number() {
        if f64::from(n as i32) == n {
            return Ok(Some(n as i32));
        }
    }
    invalid_sign_option(obj.ctx(), name, value)
}

pub(crate) fn sign_error(ctx: &Ctx<'_>, message: String) -> rquickjs::Error {
    use crate::key_object::openssl_error;
    match message.as_str() {
        "illegal or unsupported padding mode" => openssl_error(
            ctx,
            "1C8000A5",
            "Provider routines",
            &message,
            "ERR_OSSL_ILLEGAL_OR_UNSUPPORTED_PADDING_MODE",
        ),
        "digest too big for rsa key" => openssl_error(
            ctx,
            "02000070",
            "rsa routines",
            &message,
            "ERR_OSSL_RSA_DIGEST_TOO_BIG_FOR_RSA_KEY",
        ),
        "operation not supported for this keytype" => openssl_error(
            ctx,
            "03000096",
            "digital envelope routines",
            &message,
            "ERR_OSSL_EVP_OPERATION_NOT_SUPPORTED_FOR_THIS_KEYTYPE",
        ),
        _ => Exception::throw_message(ctx, &message),
    }
}

pub(crate) fn parse_sign_verify_key<'js>(
    ctx: &Ctx<'js>,
    val: Value<'js>,
    is_private: bool,
) -> Result<SignVerifyKeyAndOpts> {
    if Class::<KeyObject>::from_js(ctx, val.clone()).is_ok()
        || val.as_string().is_some()
        || val
            .as_object()
            .and_then(|o| ObjectBytes::from_array_buffer(o).ok().flatten())
            .is_some()
    {
        let ko = if is_private {
            parse_private_key_value(ctx, val)?
        } else {
            parse_public_key_value(ctx, val)?
        };
        return Ok(SignVerifyKeyAndOpts {
            key: ko,
            padding: None,
            salt_length: None,
            dsa_encoding: DsaEncoding::Der,
        });
    }

    if is_private && (val.is_null() || val.is_undefined()) {
        return throw_code_error(
            ctx,
            "Error",
            "ERR_CRYPTO_SIGN_KEY_REQUIRED",
            "No key provided to sign",
        );
    }
    let Some(obj) = val.as_object() else {
        return throw_code_error(ctx, "TypeError", "ERR_INVALID_ARG_TYPE",
            "The \"key\" argument must be of type string or an instance of ArrayBuffer, Buffer, TypedArray, DataView, KeyObject, or CryptoKey");
    };
    let padding = sign_integer(obj, "padding")?;
    let salt_length = sign_integer(obj, "saltLength")?;
    let encoding: Value = obj.get("dsaEncoding")?;
    let dsa_encoding = match encoding
        .as_string()
        .map(|s| s.to_string())
        .transpose()?
        .as_deref()
    {
        None if encoding.is_undefined() => DsaEncoding::Der,
        Some("der") => DsaEncoding::Der,
        Some("ieee-p1363") => DsaEncoding::IeeeP1363,
        _ => return invalid_sign_option(ctx, "dsaEncoding", encoding),
    };

    let target = val;
    let ko = if is_private {
        parse_private_key_value(ctx, target)?
    } else {
        parse_public_key_value(ctx, target)?
    };
    Ok(SignVerifyKeyAndOpts {
        key: ko,
        padding,
        salt_length,
        dsa_encoding,
    })
}

pub(crate) fn parse_sign_digest_algorithm(
    ctx: &Ctx<'_>,
    alg: &Value<'_>,
) -> Result<Option<HashAlgorithm>> {
    if alg.is_null() || alg.is_undefined() {
        return Ok(None);
    }
    let raw = alg
        .as_string()
        .ok_or_else(|| {
            Exception::throw_type(ctx, "algorithm must be a string, null, or undefined")
        })?
        .to_string()?;
    let upper = raw.to_ascii_uppercase();
    let norm = upper
        .strip_prefix("RSA-")
        .or_else(|| upper.strip_prefix("ECDSA-WITH-"))
        .unwrap_or(upper.as_str());
    let norm = match norm {
        "SHA256WITHRSAENCRYPTION" => "SHA256",
        "SHA384WITHRSAENCRYPTION" => "SHA384",
        "SHA512WITHRSAENCRYPTION" => "SHA512",
        "SHA1WITHRSAENCRYPTION" | "DSS1" => "SHA1",
        other => other,
    };
    match HashAlgorithm::try_from(norm) {
        Ok(hash) => Ok(Some(hash)),
        Err(_) => throw_code_error(
            ctx,
            "TypeError",
            "ERR_CRYPTO_INVALID_DIGEST",
            "Invalid digest",
        ),
    }
}

fn digest_bytes(alg: HashAlgorithm, data: &[u8]) -> Vec<u8> {
    let mut h = CRYPTO_PROVIDER.digest(alg);
    h.update(data);
    h.finalize()
}

fn pss<D: rsa::sha2::Digest>(
    mask: HashAlgorithm,
    salt_len: Option<usize>,
) -> std::result::Result<PssWithMgf<D>, String> {
    let scheme = Pss {
        blinded: true,
        digest: D::new(),
        salt_len,
    };
    Ok(match mask {
        HashAlgorithm::Sha1 => scheme.with_mgf_digest::<Sha1>(),
        HashAlgorithm::Sha256 => scheme.with_mgf_digest::<Sha256>(),
        HashAlgorithm::Sha384 => scheme.with_mgf_digest::<Sha384>(),
        HashAlgorithm::Sha512 => scheme.with_mgf_digest::<Sha512>(),
        HashAlgorithm::Md5 => return Err("Invalid PSS mask digest".into()),
    })
}

pub(crate) fn sign_material_bytes(
    material: &KeyMaterial,
    hash_opt: Option<HashAlgorithm>,
    data: &[u8],
    padding: Option<i32>,
    salt_length: Option<i32>,
    dsa_encoding: DsaEncoding,
) -> std::result::Result<Vec<u8>, String> {
    match material {
        KeyMaterial::DsaPrivate(key) => {
            use dsa::signature::{hazmat::PrehashSigner, SignatureEncoding};
            let digest = digest_bytes(hash_opt.ok_or("DSA signing requires a digest")?, data);
            let signature: dsa::Signature = key
                .sign_prehash(&digest)
                .map_err(|_| "DSA signing failed")?;
            if dsa_encoding == DsaEncoding::Der {
                return Ok(signature.to_vec());
            }
            let size = key.verifying_key().components().q().bit_width().div_ceil(8) as usize;
            let mut encoded = vec![0; 2 * size];
            for (out, n) in encoded
                .chunks_exact_mut(size)
                .zip([signature.r(), signature.s()])
            {
                let bytes = n.to_be_bytes_trimmed_vartime();
                out[size - bytes.len()..].copy_from_slice(&bytes);
            }
            Ok(encoded)
        },
        KeyMaterial::Ed25519Private(seed32) => {
            if hash_opt.is_some() {
                return Err("Ed25519 sign requires algorithm to be null or undefined".into());
            }
            let arr: [u8; 32] = seed32
                .as_slice()
                .try_into()
                .map_err(|_| "Invalid Ed25519 private key".to_string())?;
            let sk = ed25519_dalek::SigningKey::from_bytes(&arr);
            let sig = sk
                .try_sign(data)
                .map_err(|_| "Ed25519 signing failed".to_string())?;
            Ok(sig.to_bytes().to_vec())
        },
        KeyMaterial::Ed448Private(seed57) => {
            if hash_opt.is_some() {
                return Err("Ed448 sign requires algorithm to be null or undefined".into());
            }
            let arr: [u8; 57] = seed57
                .as_slice()
                .try_into()
                .map_err(|_| "Invalid Ed448 private key".to_string())?;
            let sk = ed448_goldilocks::SigningKey::from(ed448_goldilocks::SecretKey::from(arr));
            let sig = sk.sign_raw(data);
            Ok(sig.to_bytes().to_vec())
        },
        KeyMaterial::EcPrivate { curve, pkcs8_der } => {
            let hash =
                hash_opt.ok_or_else(|| "ECDSA sign requires a digest algorithm".to_string())?;
            let digest = digest_bytes(hash, data);
            match curve {
                KeyCurve::P256 => {
                    let sk = P256Secret::from_pkcs8_der(pkcs8_der)
                        .map_err(|_| "Invalid P-256 private key".to_string())?;
                    let sig: P256Sig = P256SignKey::from(sk)
                        .sign_prehash(&digest)
                        .map_err(|_| "ECDSA signing failed".to_string())?;
                    Ok(match dsa_encoding {
                        DsaEncoding::IeeeP1363 => sig.to_bytes().to_vec(),
                        DsaEncoding::Der => sig.to_der().as_bytes().to_vec(),
                    })
                },
                KeyCurve::K256 => {
                    let sk = K256Secret::from_pkcs8_der(pkcs8_der)
                        .map_err(|_| "Invalid secp256k1 private key".to_string())?;
                    let sig: K256Sig = K256SignKey::from(sk)
                        .sign_prehash(&digest)
                        .map_err(|_| "ECDSA signing failed".to_string())?;
                    Ok(match dsa_encoding {
                        DsaEncoding::IeeeP1363 => sig.to_bytes().to_vec(),
                        DsaEncoding::Der => sig.to_der().as_bytes().to_vec(),
                    })
                },
                KeyCurve::P384 => {
                    let sk = P384Secret::from_pkcs8_der(pkcs8_der)
                        .map_err(|_| "Invalid P-384 private key".to_string())?;
                    let sig: P384Sig = P384SignKey::from(sk)
                        .sign_prehash(&digest)
                        .map_err(|_| "ECDSA signing failed".to_string())?;
                    Ok(match dsa_encoding {
                        DsaEncoding::IeeeP1363 => sig.to_bytes().to_vec(),
                        DsaEncoding::Der => sig.to_der().as_bytes().to_vec(),
                    })
                },
                KeyCurve::P521 => {
                    let sk = P521Secret::from_pkcs8_der(pkcs8_der)
                        .map_err(|_| "Invalid P-521 private key".to_string())?;
                    let sig: P521Sig = P521SignKey::from(sk)
                        .sign_prehash(&digest)
                        .map_err(|_| "ECDSA signing failed".to_string())?;
                    Ok(match dsa_encoding {
                        DsaEncoding::IeeeP1363 => sig.to_bytes().to_vec(),
                        DsaEncoding::Der => sig.to_der().as_bytes().to_vec(),
                    })
                },
            }
        },
        KeyMaterial::RsaPrivate { pkcs1_der, kind } => {
            let hash =
                hash_opt.ok_or_else(|| "RSA sign requires a digest algorithm".to_string())?;
            let digest = digest_bytes(hash, data);
            let sk = RsaPrivateKey::from_pkcs1_der(pkcs1_der)
                .map_err(|_| "Invalid RSA private key".to_string())?;
            let mut rng = rand::rng();
            let default_pad = if kind.is_pss() {
                RSA_PKCS1_PSS_PADDING
            } else {
                RSA_PKCS1_PADDING
            };
            let pad = padding.unwrap_or(default_pad);
            kind.validate(hash, pad, salt_length)?;
            match pad {
                RSA_PKCS1_PADDING => match hash {
                    HashAlgorithm::Sha1 => {
                        sk.sign_with_rng(&mut rng, Pkcs1v15Sign::new::<Sha1>(), &digest)
                    },
                    HashAlgorithm::Sha256 => {
                        sk.sign_with_rng(&mut rng, Pkcs1v15Sign::new::<Sha256>(), &digest)
                    },
                    HashAlgorithm::Sha384 => {
                        sk.sign_with_rng(&mut rng, Pkcs1v15Sign::new::<Sha384>(), &digest)
                    },
                    HashAlgorithm::Sha512 => {
                        sk.sign_with_rng(&mut rng, Pkcs1v15Sign::new::<Sha512>(), &digest)
                    },
                    HashAlgorithm::Md5 => return Err("MD5 RSA signing is not supported".into()),
                }
                .map_err(|err| match err {
                    rsa::Error::MessageTooLong => "digest too big for rsa key".to_string(),
                    _ => "RSA signing failed".to_string(),
                }),
                RSA_PKCS1_PSS_PADDING => {
                    let hlen = hash.digest_len();
                    let mod_bits = sk.n().bit_width_vartime();
                    let em_len = (mod_bits as usize - 1).div_ceil(8);
                    let slen = match salt_length {
                        Some(v) if v == RSA_PSS_SALTLEN_DIGEST => hlen,
                        Some(v) if v < 0 => em_len.saturating_sub(hlen + 2),
                        Some(v) => v as usize,
                        None => em_len.saturating_sub(hlen + 2),
                    };
                    kind.check_salt(slen, em_len.saturating_sub(hlen + 2))?;
                    let mask = kind.mask_digest(hash);
                    match hash {
                        HashAlgorithm::Sha1 => {
                            sk.sign_with_rng(&mut rng, pss::<Sha1>(mask, Some(slen))?, &digest)
                        },
                        HashAlgorithm::Sha256 => {
                            sk.sign_with_rng(&mut rng, pss::<Sha256>(mask, Some(slen))?, &digest)
                        },
                        HashAlgorithm::Sha384 => {
                            sk.sign_with_rng(&mut rng, pss::<Sha384>(mask, Some(slen))?, &digest)
                        },
                        HashAlgorithm::Sha512 => {
                            sk.sign_with_rng(&mut rng, pss::<Sha512>(mask, Some(slen))?, &digest)
                        },
                        HashAlgorithm::Md5 => {
                            return Err("MD5 RSA-PSS signing is not supported".into())
                        },
                    }
                    .map_err(|_| "RSA-PSS signing failed".to_string())
                },
                _ => Err("illegal or unsupported padding mode".into()),
            }
        },
        _ => Err("operation not supported for this keytype".into()),
    }
}

pub(crate) fn verify_material_bytes(
    material: &KeyMaterial,
    hash_opt: Option<HashAlgorithm>,
    data: &[u8],
    sig_bytes: &[u8],
    padding: Option<i32>,
    salt_length: Option<i32>,
    dsa_encoding: DsaEncoding,
) -> std::result::Result<bool, String> {
    match material {
        KeyMaterial::DsaPublic(key) => {
            use dsa::signature::hazmat::PrehashVerifier;
            let signature = match dsa_encoding {
                DsaEncoding::Der => dsa::Signature::try_from(sig_bytes).ok(),
                DsaEncoding::IeeeP1363 => {
                    let size = key.components().q().bit_width().div_ceil(8) as usize;
                    if sig_bytes.len() != size * 2 {
                        return Ok(false);
                    }
                    let (r, s) = sig_bytes.split_at(size);
                    dsa::Signature::from_components(
                        dsa::BoxedUint::from_be_slice_vartime(r),
                        dsa::BoxedUint::from_be_slice_vartime(s),
                    )
                },
            };
            let digest = digest_bytes(hash_opt.ok_or("DSA verification requires a digest")?, data);
            Ok(signature.is_some_and(|s| key.verify_prehash(&digest, &s).is_ok()))
        },
        KeyMaterial::Ed25519Public(pub32) => {
            if hash_opt.is_some() {
                return Err("Ed25519 verify requires algorithm to be null or undefined".into());
            }
            let arr: [u8; 32] = pub32
                .as_slice()
                .try_into()
                .map_err(|_| "Invalid Ed25519 public key".to_string())?;
            let vk = ed25519_dalek::VerifyingKey::from_bytes(&arr)
                .map_err(|_| "Invalid Ed25519 public key".to_string())?;
            let Ok(sig_arr) = <[u8; 64]>::try_from(sig_bytes) else {
                return Ok(false);
            };
            let sig = EdSignature::from_bytes(&sig_arr);
            Ok(vk.verify(data, &sig).is_ok())
        },
        KeyMaterial::Ed448Public(pub57) => {
            if hash_opt.is_some() {
                return Err("Ed448 verify requires algorithm to be null or undefined".into());
            }
            let arr: [u8; 57] = pub57
                .as_slice()
                .try_into()
                .map_err(|_| "Invalid Ed448 public key".to_string())?;
            let vk = ed448_goldilocks::VerifyingKey::from_bytes(&arr)
                .map_err(|_| "Invalid Ed448 public key".to_string())?;
            let Ok(sig_arr) = <[u8; 114]>::try_from(sig_bytes) else {
                return Ok(false);
            };
            let sig = ed448_goldilocks::Signature::from_bytes(&sig_arr);
            Ok(vk.verify_raw(&sig, data).is_ok())
        },
        KeyMaterial::EcPublic { curve, sec1 } => {
            let hash =
                hash_opt.ok_or_else(|| "ECDSA verify requires a digest algorithm".to_string())?;
            let digest = digest_bytes(hash, data);
            match curve {
                KeyCurve::P256 => {
                    let vk = P256VerifyKey::from_sec1_bytes(sec1)
                        .map_err(|_| "Invalid P-256 public key".to_string())?;
                    let sig = match dsa_encoding {
                        DsaEncoding::IeeeP1363 => P256Sig::from_slice(sig_bytes),
                        DsaEncoding::Der => P256Sig::from_der(sig_bytes),
                    };
                    let Ok(sig) = sig else {
                        return Ok(false);
                    };
                    Ok(vk.verify_prehash(&digest, &sig).is_ok())
                },
                KeyCurve::K256 => {
                    let vk = K256VerifyKey::from_sec1_bytes(sec1)
                        .map_err(|_| "Invalid secp256k1 public key".to_string())?;
                    let sig = match dsa_encoding {
                        DsaEncoding::IeeeP1363 => K256Sig::from_slice(sig_bytes),
                        DsaEncoding::Der => K256Sig::from_der(sig_bytes),
                    };
                    let Ok(sig) = sig else {
                        return Ok(false);
                    };
                    Ok(vk.verify_prehash(&digest, &sig).is_ok())
                },
                KeyCurve::P384 => {
                    let vk = P384VerifyKey::from_sec1_bytes(sec1)
                        .map_err(|_| "Invalid P-384 public key".to_string())?;
                    let sig = match dsa_encoding {
                        DsaEncoding::IeeeP1363 => P384Sig::from_slice(sig_bytes),
                        DsaEncoding::Der => P384Sig::from_der(sig_bytes),
                    };
                    let Ok(sig) = sig else {
                        return Ok(false);
                    };
                    Ok(vk.verify_prehash(&digest, &sig).is_ok())
                },
                KeyCurve::P521 => {
                    let vk = P521VerifyKey::from_sec1_bytes(sec1)
                        .map_err(|_| "Invalid P-521 public key".to_string())?;
                    let sig = match dsa_encoding {
                        DsaEncoding::IeeeP1363 => P521Sig::from_slice(sig_bytes),
                        DsaEncoding::Der => P521Sig::from_der(sig_bytes),
                    };
                    let Ok(sig) = sig else {
                        return Ok(false);
                    };
                    Ok(vk.verify_prehash(&digest, &sig).is_ok())
                },
            }
        },
        KeyMaterial::RsaPublic { pkcs1_der, kind } => {
            let hash =
                hash_opt.ok_or_else(|| "RSA verify requires a digest algorithm".to_string())?;
            let digest = digest_bytes(hash, data);
            let pk = RsaPublicKey::from_pkcs1_der(pkcs1_der)
                .map_err(|_| "Invalid RSA public key".to_string())?;
            let default_pad = if kind.is_pss() {
                RSA_PKCS1_PSS_PADDING
            } else {
                RSA_PKCS1_PADDING
            };
            let pad = padding.unwrap_or(default_pad);
            kind.validate(hash, pad, salt_length)?;
            match pad {
                RSA_PKCS1_PADDING => Ok(match hash {
                    HashAlgorithm::Sha1 => pk
                        .verify(Pkcs1v15Sign::new::<Sha1>(), &digest, sig_bytes)
                        .is_ok(),
                    HashAlgorithm::Sha256 => pk
                        .verify(Pkcs1v15Sign::new::<Sha256>(), &digest, sig_bytes)
                        .is_ok(),
                    HashAlgorithm::Sha384 => pk
                        .verify(Pkcs1v15Sign::new::<Sha384>(), &digest, sig_bytes)
                        .is_ok(),
                    HashAlgorithm::Sha512 => pk
                        .verify(Pkcs1v15Sign::new::<Sha512>(), &digest, sig_bytes)
                        .is_ok(),
                    HashAlgorithm::Md5 => {
                        return Err("MD5 RSA verification is not supported".into())
                    },
                }),
                RSA_PKCS1_PSS_PADDING => {
                    let max_len = (pk.n().bit_width_vartime() as usize - 1)
                        .div_ceil(8)
                        .saturating_sub(hash.digest_len() + 2);
                    let explicit_slen = match salt_length {
                        Some(v) if v == RSA_PSS_SALTLEN_DIGEST => Some(hash.digest_len()),
                        Some(v) if v >= 0 => Some(v as usize),
                        _ if matches!(kind, crate::key_object::RsaKind::Restricted { .. }) => {
                            Some(max_len)
                        },
                        _ => None,
                    };
                    if let Some(len) = explicit_slen {
                        if len > max_len {
                            return Ok(false);
                        }
                        kind.check_salt(len, max_len)?;
                    }
                    let mask = kind.mask_digest(hash);
                    Ok(match hash {
                        HashAlgorithm::Sha1 => pk
                            .verify(pss::<Sha1>(mask, explicit_slen)?, &digest, sig_bytes)
                            .is_ok(),
                        HashAlgorithm::Sha256 => pk
                            .verify(pss::<Sha256>(mask, explicit_slen)?, &digest, sig_bytes)
                            .is_ok(),
                        HashAlgorithm::Sha384 => pk
                            .verify(pss::<Sha384>(mask, explicit_slen)?, &digest, sig_bytes)
                            .is_ok(),
                        HashAlgorithm::Sha512 => pk
                            .verify(pss::<Sha512>(mask, explicit_slen)?, &digest, sig_bytes)
                            .is_ok(),
                        HashAlgorithm::Md5 => {
                            return Err("MD5 RSA-PSS verification is not supported".into())
                        },
                    })
                },
                _ => Err("illegal or unsupported padding mode".into()),
            }
        },
        _ => Err("operation not supported for this keytype".into()),
    }
}

pub fn sign<'js>(
    ctx: Ctx<'js>,
    algorithm: Value<'js>,
    data: Value<'js>,
    key: Value<'js>,
    callback: Opt<Function<'js>>,
) -> Result<Value<'js>> {
    let hash_opt = parse_sign_digest_algorithm(&ctx, &algorithm)?;
    let data_bytes = value_to_bytes_with_encoding(&ctx, &data, Some("utf8"), "data")?;
    let parsed = parse_sign_verify_key(&ctx, key, true)?;

    let res = sign_material_bytes(
        &parsed.key.material,
        hash_opt,
        &data_bytes,
        parsed.padding,
        parsed.salt_length,
        parsed.dsa_encoding,
    );

    if let Some(cb) = callback.0 {
        let cb_ctx = ctx.clone();
        ctx.clone().spawn_exit(async move {
            match res {
                Ok(sig) => {
                    let buf = Buffer(sig).into_js(&cb_ctx)?;
                    let _: () = cb.call((Null.into_js(&cb_ctx), buf))?;
                },
                Err(msg) => {
                    let err = sign_error(&cb_ctx, msg).into_value(&cb_ctx)?;
                    let _: () = cb.call((err,))?;
                },
            }
            Ok::<_, rquickjs::Error>(())
        })?;
        return Ok(Value::new_undefined(ctx));
    }

    let sig = res.map_err(|e| sign_error(&ctx, e))?;
    Buffer(sig).into_js(&ctx)
}

pub fn verify<'js>(
    ctx: Ctx<'js>,
    algorithm: Value<'js>,
    data: Value<'js>,
    key: Value<'js>,
    signature: Value<'js>,
    callback: Opt<Function<'js>>,
) -> Result<Value<'js>> {
    let hash_opt = parse_sign_digest_algorithm(&ctx, &algorithm)?;
    let data_bytes = value_to_bytes_with_encoding(&ctx, &data, Some("utf8"), "data")?;
    let parsed = parse_sign_verify_key(&ctx, key, false)?;
    let sig_bytes = value_to_bytes_with_encoding(&ctx, &signature, Some("utf8"), "signature")?;

    let res = verify_material_bytes(
        &parsed.key.material,
        hash_opt,
        &data_bytes,
        &sig_bytes,
        parsed.padding,
        parsed.salt_length,
        parsed.dsa_encoding,
    );

    if let Some(cb) = callback.0 {
        let cb_ctx = ctx.clone();
        ctx.clone().spawn_exit(async move {
            match res {
                Ok(valid) => {
                    let _: () = cb.call((Null.into_js(&cb_ctx), valid))?;
                },
                Err(msg) => {
                    let err = sign_error(&cb_ctx, msg).into_value(&cb_ctx)?;
                    let _: () = cb.call((err,))?;
                },
            }
            Ok::<_, rquickjs::Error>(())
        })?;
        return Ok(Value::new_undefined(ctx));
    }

    let valid = res.map_err(|e| sign_error(&ctx, e))?;
    Ok(Value::new_bool(ctx, valid))
}
