// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
mod crypto_key;
mod derive;
mod derive_algorithm;
mod digest;
mod encryption;
mod encryption_algorithm;
#[cfg(feature = "_subtle-full")]
mod export_key;
mod generate_key;
#[cfg(feature = "_subtle-full")]
mod import_key;
#[cfg(feature = "_subtle-full")]
pub(crate) mod key_algorithm;
mod sign;
mod sign_algorithm;
mod verify;
#[cfg(feature = "_subtle-full")]
mod wrapping;

pub use crypto_key::{CryptoKey, KeyKind};
pub use derive::subtle_derive_bits;
pub use derive::subtle_derive_key;
pub use digest::subtle_digest;
pub use encryption::subtle_decrypt;
pub use encryption::subtle_encrypt;
#[cfg(feature = "_subtle-full")]
pub use export_key::subtle_export_key;
pub use generate_key::subtle_generate_key;
#[cfg(feature = "_subtle-full")]
pub use import_key::subtle_import_key;
#[cfg(feature = "_subtle-full")]
use key_algorithm::KeyAlgorithm;
pub use sign::subtle_sign;
pub use verify::subtle_verify;
#[cfg(feature = "_subtle-full")]
pub use wrapping::subtle_unwrap_key;
#[cfg(feature = "_subtle-full")]
pub use wrapping::subtle_wrap_key;
#[cfg(feature = "_rustcrypto")]
pub(crate) use {
    export_key::{export_key, ExportOutput},
    import_key::import_key,
};

// Stub implementations for limited crypto providers (no _subtle-full)
#[cfg(not(feature = "_subtle-full"))]
pub(crate) mod key_algorithm;
#[cfg(not(feature = "_subtle-full"))]
use key_algorithm::KeyAlgorithm;

use lexe_utils::{object::ObjectExt, str_enum};
use rquickjs::{atom::PredefinedAtom, Ctx, Exception, Object, Result, Value};

// Async native functions are polled later. Copy the caller's exact view
// while converting arguments, before JS can reuse or detach its backing store.
pub struct InputBytes(Vec<u8>);

impl<'js> rquickjs::FromJs<'js> for InputBytes {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let invalid = || {
            lexe_utils::error::invalid_arg(
                ctx,
                "data",
                "ArrayBuffer, Buffer, TypedArray, or DataView",
                Some(&value),
            )
        };
        let obj = value.as_object().ok_or_else(invalid)?;
        let bytes = lexe_utils::bytes::ObjectBytes::from_array_buffer(obj)?.ok_or_else(invalid)?;
        Ok(Self(copy_input(ctx, bytes)?))
    }
}

fn copy_input(ctx: &Ctx<'_>, bytes: lexe_utils::bytes::ObjectBytes<'_>) -> Result<Vec<u8>> {
    if let Some((buffer, _, _)) = bytes.get_array_buffer()? {
        if unsafe { rquickjs::qjs::JS_IsSharedArrayBuffer(buffer.as_value().as_raw()) } {
            return Err(Exception::throw_type(
                ctx,
                "SharedArrayBuffer is not allowed in Web Crypto",
            ));
        }
    }
    bytes.into_bytes(ctx)
}

fn canonical_name(name: String) -> String {
    // Algorithm identifiers use ASCII case folding only.
    let upper = name.to_ascii_uppercase();
    match upper.as_str() {
        "ED25519" => "Ed25519".into(),
        "ED448" => "Ed448".into(),
        "RSASSA-PKCS1-V1_5" => "RSASSA-PKCS1-v1_5".into(),
        "CHACHA20-POLY1305" => "ChaCha20-Poly1305".into(),
        "ARGON2D" => "Argon2d".into(),
        "ARGON2I" => "Argon2i".into(),
        "ARGON2ID" => "Argon2id".into(),
        _ => upper,
    }
}

use crate::provider::{CryptoProvider, SimpleDigest};

use crate::hash::HashAlgorithm;

#[rquickjs::class]
#[derive(rquickjs::JsLifetime, rquickjs::class::Trace)]
pub struct SubtleCrypto {}

#[rquickjs::methods]
impl SubtleCrypto {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'_>) -> Result<Self> {
        Err(lexe_utils::error::with_code(
            &ctx,
            Exception::throw_type(&ctx, "Illegal constructor"),
            "ERR_ILLEGAL_CONSTRUCTOR",
        ))
    }

    #[qjs(prop, configurable, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag() -> &'static str {
        stringify!(SubtleCrypto)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EllipticCurve {
    P256,
    P384,
    P521,
}

str_enum!(EllipticCurve,P256 => "P-256", P384 => "P-384", P521 => "P-521");

pub enum EncryptionMode {
    Encryption,
    #[allow(dead_code)]
    Wrapping(u8), //padding byte
}

pub fn rsa_hash_digest<'a>(
    ctx: &Ctx<'_>,
    key: &'a CryptoKey,
    data: &'a [u8],
    algorithm_name: &str,
) -> Result<(&'a HashAlgorithm, Vec<u8>)> {
    let hash = match &key.algorithm {
        KeyAlgorithm::Rsa { hash, .. } => hash,
        _ => return algorithm_mismatch_error(ctx, algorithm_name),
    };
    let mut hasher = crate::CRYPTO_PROVIDER.digest(*hash);
    hasher.update(data);
    let digest = hasher.finalize();

    Ok((hash, digest))
}

pub fn validate_aes_length(
    ctx: &Ctx<'_>,
    key: &CryptoKey,
    handle: &[u8],
    expected_algorithm: &str,
) -> Result<()> {
    if key.name.as_ref() != expected_algorithm {
        return Err(dom_error(
            ctx,
            "InvalidAccessError",
            "The requested operation is not valid for the provided key",
        ));
    }
    let length = match key.algorithm {
        KeyAlgorithm::Aes { length } => length,
        _ => return algorithm_mismatch_error(ctx, expected_algorithm),
    };
    if length != handle.len() as u16 * 8 {
        return Err(Exception::throw_message(
            ctx,
            &[
                "Invalid key handle length for ",
                expected_algorithm,
                ". Expected ",
                &length.to_string(),
                " bits, found ",
                &handle.len().to_string(),
                " bits",
            ]
            .concat(),
        ));
    }
    Ok(())
}

pub fn to_name_and_maybe_object<'js, 'a>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
) -> Result<(String, std::result::Result<Object<'js>, &'a str>)> {
    let obj;
    let name = if let Some(string) = value.as_string() {
        obj = Err("Not an object");
        string.to_string()?
    } else if let Some(object) = value.into_object() {
        let name = object.get_required("name", "algorithm")?;
        obj = Ok(object);
        name
    } else {
        return Err(Exception::throw_message(
            ctx,
            "algorithm must be a string or an object",
        ));
    };
    Ok((canonical_name(name), obj))
}

fn required_option<'js, T: rquickjs::FromJs<'js>>(obj: &Object<'js>, name: &str) -> Result<T> {
    let value: Value = obj.get(name)?;
    let ctx = obj.ctx();
    if value.is_undefined() {
        return Err(lexe_utils::error::with_code(
            ctx,
            Exception::throw_type(ctx, &format!("The 'algorithm.{name}' option is required")),
            "ERR_MISSING_OPTION",
        ));
    }
    T::from_js(ctx, value)
}

pub(crate) fn dom_error(ctx: &Ctx<'_>, name: &str, message: &str) -> rquickjs::Error {
    let ctor = match ctx
        .globals()
        .get::<_, rquickjs::function::Constructor>("DOMException")
    {
        Ok(ctor) => ctor,
        Err(_) => return Exception::throw_message(ctx, message),
    };
    match ctor.construct::<_, Value>((message, name)) {
        Ok(value) => ctx.throw(value),
        Err(error) => error,
    }
}

pub fn algorithm_mismatch_error<T>(ctx: &Ctx<'_>, expected_algorithm: &str) -> Result<T> {
    Err(Exception::throw_message(
        ctx,
        &["Key algorithm must be ", expected_algorithm].concat(),
    ))
}

pub fn algorithm_not_supported_error<T>(ctx: &Ctx<'_>) -> Result<T> {
    Err(dom_error(
        ctx,
        "NotSupportedError",
        "Unrecognized algorithm name",
    ))
}

// Stub implementations for providers without _subtle-full
#[cfg(not(feature = "_subtle-full"))]
mod stubs;
#[cfg(not(feature = "_subtle-full"))]
pub use stubs::subtle_export_key;
#[cfg(not(feature = "_subtle-full"))]
pub use stubs::subtle_import_key;
#[cfg(not(feature = "_subtle-full"))]
pub use stubs::subtle_unwrap_key;
#[cfg(not(feature = "_subtle-full"))]
pub use stubs::subtle_wrap_key;
