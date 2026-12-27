// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_buffer::Buffer;
use lexe_encoding::NodeEncoding;
use lexe_utils::{bytes::ObjectBytes, iterable_enum};
use rquickjs::{
    class::Trace, function::Opt, prelude::This, Class, Ctx, IntoJs, JsLifetime, Result, Value,
};

use super::encoded_bytes;
use crate::provider::{CryptoProvider, HmacProvider, SimpleDigest};
use crate::CRYPTO_PROVIDER;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashAlgorithm {
    Md5,
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

iterable_enum!(HashAlgorithm, Md5, Sha1, Sha256, Sha384, Sha512);

impl TryFrom<&str> for HashAlgorithm {
    type Error = String;
    fn try_from(s: &str) -> std::result::Result<Self, Self::Error> {
        Ok(match s.to_ascii_uppercase().as_str() {
            "MD5" => HashAlgorithm::Md5,
            "MD-5" => HashAlgorithm::Md5,
            "SHA1" => HashAlgorithm::Sha1,
            "SHA-1" => HashAlgorithm::Sha1,
            "SHA256" => HashAlgorithm::Sha256,
            "SHA-256" => HashAlgorithm::Sha256,
            "SHA384" => HashAlgorithm::Sha384,
            "SHA-384" => HashAlgorithm::Sha384,
            "SHA512" => HashAlgorithm::Sha512,
            "SHA-512" => HashAlgorithm::Sha512,
            _ => return Err(["'", s, "' not available"].concat()),
        })
    }
}

impl HashAlgorithm {
    pub fn class_name(&self) -> &'static str {
        match self {
            HashAlgorithm::Md5 => "Md5",
            HashAlgorithm::Sha1 => "Sha1",
            HashAlgorithm::Sha256 => "Sha256",
            HashAlgorithm::Sha384 => "Sha384",
            HashAlgorithm::Sha512 => "Sha512",
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            HashAlgorithm::Md5 => "MD5",
            HashAlgorithm::Sha1 => "SHA-1",
            HashAlgorithm::Sha256 => "SHA-256",
            HashAlgorithm::Sha384 => "SHA-384",
            HashAlgorithm::Sha512 => "SHA-512",
        }
    }

    pub fn as_numeric_str(&self) -> &'static str {
        match self {
            HashAlgorithm::Md5 => "md5",
            HashAlgorithm::Sha1 => "1",
            HashAlgorithm::Sha256 => "256",
            HashAlgorithm::Sha384 => "384",
            HashAlgorithm::Sha512 => "512",
        }
    }

    pub fn digest_len(&self) -> usize {
        match self {
            HashAlgorithm::Md5 => 16,
            HashAlgorithm::Sha1 => 20,
            HashAlgorithm::Sha256 => 32,
            HashAlgorithm::Sha384 => 48,
            HashAlgorithm::Sha512 => 64,
        }
    }

    pub fn block_len(&self) -> usize {
        match self {
            HashAlgorithm::Md5 => 64,
            HashAlgorithm::Sha1 => 64,
            HashAlgorithm::Sha256 => 64,
            HashAlgorithm::Sha384 => 128,
            HashAlgorithm::Sha512 => 128,
        }
    }
}

type ProviderDigest = <crate::provider::DefaultProvider as CryptoProvider>::Digest;
type ProviderHmac = <crate::provider::DefaultProvider as CryptoProvider>::Hmac;

#[derive(Default, Trace, JsLifetime)]
#[rquickjs::class]
pub struct Hash {
    #[qjs(skip_trace)]
    digest: Option<ProviderDigest>,
    #[qjs(skip_trace)]
    hmac: Option<ProviderHmac>,
    #[cfg(feature = "_rustcrypto")]
    #[qjs(skip_trace)]
    extended: Option<Box<crate::extra_hash::ExtraHash>>,
    #[cfg(feature = "_rustcrypto")]
    #[qjs(skip_trace)]
    extended_mac: Option<Box<crate::extra_hash::ExtraHmac>>,
}

// BufferSource input is already bytes. Keep its borrowed view on this
// synchronous path, including the original offset of a sliced Buffer.
fn update_input<'js>(
    ctx: &Ctx<'js>,
    data: &Value<'js>,
    encoding: Opt<Value<'js>>,
) -> Result<ObjectBytes<'js>> {
    if let Some(text) = data.as_string() {
        let label = encoding
            .0
            .as_ref()
            .and_then(Value::as_string)
            .map(|s| s.to_string())
            .transpose()?;
        let enc = label
            .as_deref()
            .and_then(NodeEncoding::parse)
            .unwrap_or(NodeEncoding::Utf8);
        if enc == NodeEncoding::Utf8 {
            return Ok(ObjectBytes::Vec(lexe_buffer::encode_string(text, None)?));
        }
        let units = lexe_buffer::string_units(text)?;
        if enc == NodeEncoding::Hex && units.len() % 2 == 1 {
            return Err(lexe_utils::error::with_code(
                ctx,
                rquickjs::Exception::throw_type(
                    ctx,
                    &format!(
                        "The argument 'encoding' is invalid for data of length {}",
                        units.len()
                    ),
                ),
                "ERR_INVALID_ARG_VALUE",
            ));
        }
        return Ok(ObjectBytes::Vec(enc.encode_units(&units)));
    }
    if let Some(obj) = data.as_object() {
        if let Some(view) = ObjectBytes::from_array_buffer_view(obj)? {
            return Ok(view);
        }
    }
    Err(lexe_utils::error::invalid_arg(
        ctx,
        "data",
        "string, Buffer, TypedArray, or DataView",
        Some(data),
    ))
}

impl Hash {
    pub fn new(ctx: Ctx<'_>, algorithm: String) -> Result<Self> {
        Self::new_with_size(ctx, algorithm, Opt(None))
    }

    pub fn new_with_size(ctx: Ctx<'_>, algorithm: String, _length: Opt<u32>) -> Result<Self> {
        #[cfg(feature = "_rustcrypto")]
        if let Some(d) =
            crate::extra_hash::ExtraHash::new(&algorithm.to_ascii_lowercase(), _length.0)
        {
            return Ok(Self {
                extended: Some(Box::new(d)),
                ..Self::default()
            });
        }
        let algorithm = HashAlgorithm::try_from(algorithm.as_str())
            .map_err(|_| rquickjs::Exception::throw_message(&ctx, "Digest method not supported"))?;
        Ok(Self {
            digest: Some(CRYPTO_PROVIDER.digest(algorithm)),
            ..Self::default()
        })
    }

    pub fn new_hmac<'js>(
        ctx: Ctx<'js>,
        algorithm: String,
        secret: ObjectBytes<'js>,
    ) -> Result<Self> {
        let key = secret.as_bytes(&ctx)?;
        #[cfg(feature = "_rustcrypto")]
        if let Some(h) = crate::extra_hash::ExtraHmac::new(&algorithm.to_ascii_lowercase(), key) {
            return Ok(Self {
                extended_mac: Some(Box::new(h)),
                ..Self::default()
            });
        }
        let algorithm = HashAlgorithm::try_from(algorithm.as_str()).map_err(|_| {
            lexe_utils::error::with_code(
                &ctx,
                rquickjs::Exception::throw_type(&ctx, "Invalid digest"),
                "ERR_CRYPTO_INVALID_DIGEST",
            )
        })?;
        Ok(Self {
            hmac: Some(CRYPTO_PROVIDER.hmac(algorithm, key)),
            ..Self::default()
        })
    }

    fn do_update(&mut self, data: &[u8]) {
        #[cfg(feature = "_rustcrypto")]
        if let Some(d) = self.extended.as_mut() {
            return d.update(data);
        }
        #[cfg(feature = "_rustcrypto")]
        if let Some(h) = self.extended_mac.as_mut() {
            return h.update(data);
        }
        if let Some(ref mut d) = self.digest {
            d.update(data);
        } else if let Some(ref mut h) = self.hmac {
            h.update(data);
        }
    }

    fn do_finalize(&mut self) -> Option<Vec<u8>> {
        #[cfg(feature = "_rustcrypto")]
        if let Some(d) = self.extended.take() {
            return Some(d.finish());
        }
        #[cfg(feature = "_rustcrypto")]
        if let Some(h) = self.extended_mac.take() {
            return Some(h.finish());
        }
        if let Some(d) = self.digest.take() {
            Some(d.finalize())
        } else {
            self.hmac.take().map(|h| h.finalize())
        }
    }
}

#[rquickjs::methods]
impl Hash {
    #[qjs(constructor)]
    pub fn constructor(ctx: Ctx<'_>, algorithm: String) -> Result<Self> {
        Self::new(ctx, algorithm)
    }

    #[qjs(rename = "digest")]
    fn hash_digest<'js>(&mut self, ctx: Ctx<'js>, encoding: Opt<String>) -> Result<Value<'js>> {
        let result = self
            .do_finalize()
            .ok_or_else(|| rquickjs::Exception::throw_message(&ctx, "Digest already called"))?;

        let Some(encoding) = encoding.0 else {
            return Buffer(result).into_js(&ctx);
        };

        match encoded_bytes(&ctx, &result, &encoding)? {
            Some(encoded) => Ok(encoded),
            None => Buffer(result).into_js(&ctx),
        }
    }

    #[qjs(rename = "update")]
    fn hash_update<'js>(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        data: Value<'js>,
        encoding: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let input = update_input(&ctx, &data, encoding)?;
        let bytes = input.as_bytes(&ctx)?;
        this.0.borrow_mut().do_update(bytes);
        Ok(this.0)
    }

    #[qjs(rename = "copy")]
    fn hash_copy<'js>(&self, ctx: Ctx<'js>, _length: Opt<u32>) -> Result<Self> {
        #[cfg(feature = "_rustcrypto")]
        if let Some(d) = &self.extended {
            return Ok(Self {
                extended: Some(Box::new(d.copy(_length.0))),
                ..Self::default()
            });
        }
        let Some(ref digest) = self.digest else {
            return Err(rquickjs::Exception::throw_message(
                &ctx,
                "Digest already called",
            ));
        };
        Ok(Self {
            digest: Some(digest.clone()),
            ..Self::default()
        })
    }
}

#[derive(Trace, JsLifetime)]
#[rquickjs::class]
pub struct Hmac {
    #[qjs(skip_trace)]
    hash: Hash,
}

impl Hmac {
    pub fn new<'js>(ctx: Ctx<'js>, algorithm: String, key_value: ObjectBytes<'js>) -> Result<Self> {
        Ok(Self {
            hash: Hash::new_hmac(ctx, algorithm, key_value)?,
        })
    }
}

#[rquickjs::methods]
impl Hmac {
    #[qjs(constructor)]
    pub fn constructor<'js>(
        ctx: Ctx<'js>,
        algorithm: String,
        key_value: ObjectBytes<'js>,
    ) -> Result<Self> {
        Self::new(ctx, algorithm, key_value)
    }

    fn digest<'js>(&mut self, ctx: Ctx<'js>, encoding: Opt<String>) -> Result<Value<'js>> {
        self.hash.hash_digest(ctx, encoding)
    }

    fn update<'js>(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        data: Value<'js>,
        encoding: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let input = update_input(&ctx, &data, encoding)?;
        let bytes = input.as_bytes(&ctx)?;
        this.0.borrow_mut().hash.do_update(bytes);
        Ok(this.0)
    }
}

/// One-shot `crypto.hash(algorithm, data[, outputEncoding])`.
pub fn hash_oneshot<'js>(
    ctx: Ctx<'js>,
    algorithm: String,
    data: ObjectBytes<'js>,
    output_encoding: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let mut hasher = Hash::new(ctx.clone(), algorithm)?;
    hasher.do_update(data.as_bytes(&ctx)?);
    let digest = hasher.do_finalize().expect("newly initialized digest");

    let enc = match output_encoding.0 {
        None => Some("hex".to_string()),
        Some(v) if v.is_undefined() => Some("hex".to_string()),
        Some(v) => {
            let s = v
                .as_string()
                .ok_or_else(|| {
                    rquickjs::Exception::throw_type(&ctx, "outputEncoding must be a string")
                })?
                .to_string()?;
            if s == "buffer" {
                None
            } else {
                Some(s)
            }
        },
    };

    match enc {
        None => Buffer(digest).into_js(&ctx),
        Some(encoding) => {
            #[cfg(feature = "_rustcrypto")]
            {
                crate::key_object::encode_bytes_to_output(&ctx, digest, Some(&encoding))
            }
            #[cfg(not(feature = "_rustcrypto"))]
            {
                match encoded_bytes(&ctx, &digest, &encoding)? {
                    Some(encoded) => Ok(encoded),
                    None => Buffer(digest).into_js(&ctx),
                }
            }
        },
    }
}
