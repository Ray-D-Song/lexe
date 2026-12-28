// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

// Compile-time checks for conflicting crypto features
#[cfg(all(feature = "crypto-rust", feature = "crypto-openssl"))]
compile_error!("Features `crypto-rust` and `crypto-openssl` are mutually exclusive");

#[cfg(all(feature = "crypto-rust", feature = "crypto-ring"))]
compile_error!("Features `crypto-rust` and `crypto-ring` are mutually exclusive");

#[cfg(all(feature = "crypto-rust", feature = "crypto-graviola"))]
compile_error!("Features `crypto-rust` and `crypto-graviola` are mutually exclusive");

#[cfg(all(feature = "crypto-openssl", feature = "crypto-ring"))]
compile_error!("Features `crypto-openssl` and `crypto-ring` are mutually exclusive");

#[cfg(all(feature = "crypto-openssl", feature = "crypto-graviola"))]
compile_error!("Features `crypto-openssl` and `crypto-graviola` are mutually exclusive");

#[cfg(all(feature = "crypto-ring", feature = "crypto-graviola"))]
compile_error!("Features `crypto-ring` and `crypto-graviola` are mutually exclusive");

#[cfg(feature = "_rustcrypto")]
mod cipher;
#[cfg(feature = "_rustcrypto")]
mod classic;
mod crc32;
#[cfg(feature = "_rustcrypto")]
mod dh;
#[cfg(feature = "_rustcrypto")]
mod extra_hash;
mod hash;
#[cfg(feature = "_rustcrypto")]
mod kdf;
#[cfg(feature = "_rustcrypto")]
mod key_object;
#[cfg(feature = "_rustcrypto")]
mod keygen;
#[cfg(feature = "_rustcrypto")]
mod secure_heap;
#[cfg(feature = "_rustcrypto")]
pub use secure_heap::configure as configure_secure_heap;
mod rsa;
#[cfg(feature = "_rustcrypto")]
mod sign_verify;
#[cfg(feature = "_rustcrypto")]
mod spkac;
mod subtle;
#[cfg(feature = "_rustcrypto")]
mod x509;

mod provider;

use std::ops::Range;

use lexe_buffer::{ArrayBufferView, Buffer};
use lexe_context::CtxExtension;
use lexe_encoding::{bytes_to_b64_string, bytes_to_hex_string};
use lexe_utils::{
    bytes::ObjectBytes,
    error::{invalid_arg, out_of_range, ErrorExtensions},
    error_messages::ERROR_MSG_ARRAY_BUFFER_DETACHED,
    module::{export_default, ModuleInfo},
    result::ResultExt,
};
use once_cell::sync::Lazy;
use rand::RngExt;
use rquickjs::prelude::Async;
use rquickjs::{
    atom::PredefinedAtom,
    function::{Constructor, Opt},
    module::{Declarations, Exports, ModuleDef},
    object::Property,
    prelude::{Func, Rest},
    Array, Class, Ctx, Exception, FromJs, IntoJs, Null, Object, Result, Value,
};
use subtle::{
    subtle_decrypt, subtle_derive_bits, subtle_derive_key, subtle_digest, subtle_encrypt,
    subtle_export_key, subtle_generate_key, subtle_import_key, subtle_sign, subtle_unwrap_key,
    subtle_verify, subtle_wrap_key, CryptoKey, SubtleCrypto,
};

#[cfg(feature = "_rustcrypto")]
use self::{
    cipher::{create_cipheriv, create_decipheriv, Cipheriv, Decipheriv},
    classic::{
        create_ecdh, diffie_hellman, hkdf, hkdf_sync, sign, timing_safe_equal, verify, ECDH,
    },
    key_object::{create_private_key, create_public_key, create_secret_key, KeyObject},
    x509::X509Certificate,
};
use self::{
    crc32::{Crc32, Crc32c},
    hash::{Hash, HashAlgorithm, Hmac},
};

pub(crate) static CRYPTO_PROVIDER: Lazy<provider::DefaultProvider> =
    Lazy::new(|| provider::DefaultProvider {});

fn encoded_bytes<'js>(ctx: &Ctx<'js>, bytes: &[u8], encoding: &str) -> Result<Option<Value<'js>>> {
    match encoding {
        "hex" => {
            let hex = bytes_to_hex_string(bytes);
            let hex = rquickjs::String::from_str(ctx.clone(), &hex)?;
            Ok(Some(Value::from_string(hex)))
        },
        "base64" => {
            let b64 = bytes_to_b64_string(bytes);
            let b64 = rquickjs::String::from_str(ctx.clone(), &b64)?;
            Ok(Some(Value::from_string(b64)))
        },
        _ => Ok(None),
    }
}

#[inline]
pub fn random_byte_array(length: usize) -> Vec<u8> {
    let mut vec = vec![0u8; length];
    rand::rng().fill(&mut vec[..]);
    vec
}

fn get_random_bytes<'js>(
    ctx: Ctx<'js>,
    size: Opt<Value<'js>>,
    callback: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let size = size
        .0
        .as_ref()
        .and_then(Value::as_number)
        .ok_or_else(|| invalid_arg(&ctx, "size", "number", size.0.as_ref()))?;
    if !(0.0..=i32::MAX as f64).contains(&size) {
        return Err(out_of_range(&ctx, &format!("The value of \"size\" is out of range. It must be >= 0 && <= 2147483647. Received {size}")));
    }
    let length = size as usize;
    let Some(value) = callback.0.filter(|v| !v.is_undefined()) else {
        return Buffer(random_byte_array(length)).into_js(&ctx);
    };
    let callback = value
        .as_function()
        .cloned()
        .ok_or_else(|| invalid_arg(&ctx, "callback", "function", Some(&value)))?;
    if length == 0 {
        return callback.call((Null, Buffer(Vec::new())));
    }
    let request = lexe_async_hooks::NativeRequest::new(&ctx, "RANDOMBYTESREQUEST")?;
    let result = Value::new_undefined(ctx.clone());
    ctx.clone().spawn_exit_simple(async move {
        let bytes =
            lexe_utils::trace_events::spawn_blocking("crypto", move || random_byte_array(length))
                .await;
        let _scope = request.enter()?;
        let completion = match bytes {
            Ok(bytes) => callback.call::<_, ()>((Null, Buffer(bytes))),
            Err(e) => {
                callback.call::<_, ()>((Exception::from_message(ctx.clone(), &e.to_string())?,))
            },
        };
        if let Err(err) = completion {
            lexe_context::report_callback_error(&ctx, rquickjs::CaughtError::from_error(&ctx, err));
        }
        Ok(())
    });
    Ok(result)
}

fn get_random_int<'js>(ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<Value<'js>> {
    const MAX_RANGE: i64 = 0xffff_ffff_ffff;
    let first = args.0.first();
    let second = args.0.get(1);
    let implicit_min = second.is_none_or(|v| v.is_undefined() || v.is_function());
    let callback = if implicit_min { second } else { args.0.get(2) }
        .filter(|v| !v.is_undefined())
        .map(|v| {
            v.as_function()
                .ok_or_else(|| invalid_arg(&ctx, "callback", "function", Some(v)))
        })
        .transpose()?;
    let integer = |name, arg: Option<&Value<'js>>| {
        arg.and_then(Value::as_number)
            .filter(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0)
            .map(|n| n as i64)
            .ok_or_else(|| {
                lexe_utils::error::invalid_arg_with_expectation(&ctx, name, "a safe integer", arg)
            })
    };
    let (min, max) = if implicit_min {
        (0, integer("max", first)?)
    } else {
        (integer("min", first)?, integer("max", second)?)
    };
    if max <= min {
        return Err(out_of_range(&ctx, &format!("The value of \"max\" is out of range. It must be greater than the value of \"min\" ({min}). Received {max}")));
    }
    if max - min > MAX_RANGE {
        let name = if implicit_min { "max" } else { "max - min" };
        let mut range = (max - min).to_string();
        for pos in (1..=range.len() - 3).rev().step_by(3) {
            range.insert(pos, '_');
        }
        return Err(out_of_range(&ctx, &format!("The value of \"{name}\" is out of range. It must be <= {MAX_RANGE}. Received {range}")));
    }
    let result = rand::rng().random_range(min..max);
    if let Some(callback) = callback {
        if let Some(process) = ctx.globals().get::<_, Option<Object>>("process")? {
            let tick: rquickjs::Function = process.get("nextTick")?;
            tick.call::<_, ()>((callback.clone(), Null, result))?;
        } else {
            callback.defer((Null, result))?;
        }
        return Ok(Value::new_undefined(ctx));
    }
    result.into_js(&ctx)
}

struct RandomFill<'js> {
    view: ArrayBufferView<'js>,
    range: Range<usize>,
}

impl<'js> RandomFill<'js> {
    fn prepare(
        ctx: &Ctx<'js>,
        buf: &Value<'js>,
        offset: Option<&Value<'js>>,
        size: Option<&Value<'js>>,
    ) -> Result<Self> {
        let view = ArrayBufferView::from_js(ctx, buf.clone())
            .map_err(|_| invalid_arg(ctx, "buf", "ArrayBuffer or ArrayBufferView", Some(buf)))?;
        // Node takes element counts for TypedArrays and byte counts for
        // DataView and ArrayBuffer. The view already accounts for byteOffset.
        let width = buf
            .as_object()
            .map(|o| o.get::<_, Option<f64>>("BYTES_PER_ELEMENT"))
            .transpose()?
            .flatten()
            .filter(|n| *n > 0.0)
            .unwrap_or(1.0);
        let length = view.len();
        let count = |name, arg: &Value, limit: usize| {
            let n = arg
                .as_number()
                .ok_or_else(|| invalid_arg(ctx, name, "number", Some(arg)))?
                * width;
            let max = limit.min(i32::MAX as usize);
            if !(0.0..=max as f64).contains(&n) {
                return Err(out_of_range(ctx, &format!("The value of \"{name}\" is out of range. It must be >= 0 && <= {max}. Received {n}")));
            }
            Ok(n)
        };
        let start = match offset.filter(|v| !v.is_undefined()) {
            Some(v) => count("offset", v, length)? as usize,
            None => 0,
        };
        let end = match size.filter(|v| !v.is_undefined()) {
            Some(v) => {
                let n = count("size", v, i32::MAX as usize)?;
                let end = start as f64 + n;
                if end > length as f64 {
                    return Err(out_of_range(ctx, &format!("The value of \"size + offset\" is out of range. It must be <= {length}. Received {end}")));
                }
                start + n as usize
            },
            None => length,
        };
        Ok(Self {
            view,
            range: start..end,
        })
    }

    fn fill(mut self, ctx: &Ctx<'js>) -> Result<()> {
        if !self.range.is_empty() {
            // Reacquire and recheck after yielding. A transfer or resize
            // between scheduling and execution can invalidate an earlier view.
            let bytes = self
                .view
                .as_bytes_mut()
                .and_then(|b| b.get_mut(self.range))
                .ok_or_else(|| Exception::throw_type(ctx, ERROR_MSG_ARRAY_BUFFER_DETACHED))?;
            rand::rng().fill(bytes);
        }
        Ok(())
    }
}

fn random_fill<'js>(ctx: Ctx<'js>, buf: Value<'js>, mut args: Rest<Value<'js>>) -> Result<()> {
    let last = args.0.pop();
    let callback = last
        .as_ref()
        .and_then(|v| v.as_function())
        .cloned()
        .ok_or_else(|| invalid_arg(&ctx, "callback", "function", last.as_ref()))?;
    let job = RandomFill::prepare(&ctx, &buf, args.0.first(), args.0.get(1))?;
    if job.range.is_empty() {
        return callback.call((Null, buf));
    }
    let request = lexe_async_hooks::NativeRequest::new(&ctx, "RANDOMBYTESREQUEST")?;
    ctx.clone().spawn_exit(async move {
        let result = job.fill(&ctx);
        let _scope = request.enter()?;
        match result {
            Ok(()) => callback.call::<_, ()>((Null, buf)),
            Err(err) => callback.call::<_, ()>((err.into_value(&ctx)?,)),
        }
    })?;
    Ok(())
}

fn random_fill_sync<'js>(
    ctx: Ctx<'js>,
    buf: Value<'js>,
    offset: Opt<Value<'js>>,
    size: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    RandomFill::prepare(&ctx, &buf, offset.0.as_ref(), size.0.as_ref())?.fill(&ctx)?;
    Ok(buf)
}

fn get_random_values<'js>(ctx: Ctx<'js>, input: Opt<Value<'js>>) -> Result<Object<'js>> {
    let mismatch = || {
        subtle::dom_error(
            &ctx,
            "TypeMismatchError",
            "The data argument must be an integer-type TypedArray",
        )
    };
    let obj = input.0.and_then(Value::into_object).ok_or_else(mismatch)?;
    let view = ObjectBytes::from_array_buffer_view(&obj)?.ok_or_else(mismatch)?;
    if matches!(
        view,
        ObjectBytes::F64Array(_) | ObjectBytes::F32Array(_) | ObjectBytes::DataView(_)
    ) {
        return Err(mismatch());
    }
    let (buffer, len, offset) = view.get_array_buffer()?.ok_or_else(mismatch)?;
    if len > 65536 {
        return Err(subtle::dom_error(
            &ctx,
            "QuotaExceededError",
            "The requested length exceeds 65,536 bytes",
        ));
    }
    if len != 0 {
        let raw = buffer
            .as_raw()
            .ok_or(ERROR_MSG_ARRAY_BUFFER_DETACHED)
            .or_throw(&ctx)?;
        if offset > raw.len || len > raw.len - offset {
            return Err(mismatch());
        }
        let bytes = unsafe { std::slice::from_raw_parts_mut(raw.ptr.as_ptr().add(offset), len) };
        rand::rng().fill(bytes);
    }
    Ok(obj)
}

fn uuidv4() -> String {
    let uuid = rand::random::<u128>() & 0xFFFFFFFFFFFF4FFFBFFFFFFFFFFFFFFF | 0x40008000000000000000;

    static HEX_CHARS: &[u8; 16] = b"0123456789abcdef";
    let bytes = uuid.to_be_bytes();

    let mut buf = [0u8; 36];

    // Precomputed positions for 32 hex digits (excluding hyphens)
    static HEX_POS: [usize; 32] = [
        0, 1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 14, 15, 16, 17, 19, 20, 21, 22, 24, 25, 26, 27, 28,
        29, 30, 31, 32, 33, 34, 35,
    ];

    // Map each byte to its hex representation
    let mut hex_idx = 0;
    for &byte in &bytes[..] {
        let high = HEX_CHARS[(byte >> 4) as usize];
        let low = HEX_CHARS[(byte & 0x0f) as usize];

        buf[HEX_POS[hex_idx]] = high;
        buf[HEX_POS[hex_idx + 1]] = low;
        hex_idx += 2;
    }

    // Insert hyphens at standard positions
    buf[8] = b'-';
    buf[13] = b'-';
    buf[18] = b'-';
    buf[23] = b'-';

    // SAFETY: The buffer only contains valid UTF-8 characters (hex digits and hyphens)
    // that were explicitly set from the HEX_CHARS array and hyphen literals
    unsafe { String::from_utf8_unchecked(buf.to_vec()) }
}

#[rquickjs::class]
#[derive(rquickjs::JsLifetime, rquickjs::class::Trace)]
struct Crypto {}

#[rquickjs::methods]
impl Crypto {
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
        stringify!(Crypto)
    }
}

fn is_native_class<'js, T: rquickjs::class::JsClass<'js>>(
    ctx: Ctx<'js>,
    value: Value<'js>,
) -> bool {
    Class::<T>::from_js(&ctx, value).is_ok()
}

struct ClonedCryptoKey {
    kind: subtle::KeyKind,
    extractable: bool,
    algorithm: ClonedKeyAlgorithm,
    name: String,
    usages: Vec<String>,
    handle: std::sync::Arc<[u8]>,
}

enum ClonedKeyAlgorithm {
    Aes {
        length: u16,
    },
    Ec {
        curve: subtle::EllipticCurve,
        algorithm: subtle::key_algorithm::EcAlgorithm,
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
        public_exponent: Vec<u8>,
        hash: HashAlgorithm,
    },
    Derive(subtle::key_algorithm::KeyDerivation),
    HkdfImport,
    Pbkdf2Import,
    Argon2Import(subtle::key_algorithm::Argon2Variant),
}

impl ClonedKeyAlgorithm {
    fn from_alg(alg: &subtle::key_algorithm::KeyAlgorithm) -> Self {
        use subtle::key_algorithm::KeyAlgorithm;
        match alg {
            KeyAlgorithm::Aes { length } => Self::Aes { length: *length },
            KeyAlgorithm::Ec { curve, algorithm } => Self::Ec {
                curve: *curve,
                algorithm: algorithm.clone(),
            },
            KeyAlgorithm::X25519 => Self::X25519,
            KeyAlgorithm::X448 => Self::X448,
            KeyAlgorithm::Ed25519 => Self::Ed25519,
            KeyAlgorithm::Ed448 => Self::Ed448,
            KeyAlgorithm::ChaCha20Poly1305 => Self::ChaCha20Poly1305,
            KeyAlgorithm::Hmac { hash, length } => Self::Hmac {
                hash: *hash,
                length: *length,
            },
            KeyAlgorithm::Rsa {
                modulus_length,
                public_exponent,
                hash,
            } => Self::Rsa {
                modulus_length: *modulus_length,
                public_exponent: public_exponent.to_vec(),
                hash: *hash,
            },
            KeyAlgorithm::Derive(d) => Self::Derive(d.clone()),
            KeyAlgorithm::HkdfImport => Self::HkdfImport,
            KeyAlgorithm::Pbkdf2Import => Self::Pbkdf2Import,
            KeyAlgorithm::Argon2Import(v) => Self::Argon2Import(*v),
        }
    }

    fn to_alg(&self) -> subtle::key_algorithm::KeyAlgorithm {
        use subtle::key_algorithm::KeyAlgorithm;
        match self {
            Self::Aes { length } => KeyAlgorithm::Aes { length: *length },
            Self::Ec { curve, algorithm } => KeyAlgorithm::Ec {
                curve: *curve,
                algorithm: algorithm.clone(),
            },
            Self::X25519 => KeyAlgorithm::X25519,
            Self::X448 => KeyAlgorithm::X448,
            Self::Ed25519 => KeyAlgorithm::Ed25519,
            Self::Ed448 => KeyAlgorithm::Ed448,
            Self::ChaCha20Poly1305 => KeyAlgorithm::ChaCha20Poly1305,
            Self::Hmac { hash, length } => KeyAlgorithm::Hmac {
                hash: *hash,
                length: *length,
            },
            Self::Rsa {
                modulus_length,
                public_exponent,
                hash,
            } => KeyAlgorithm::Rsa {
                modulus_length: *modulus_length,
                public_exponent: std::rc::Rc::new(public_exponent.clone().into_boxed_slice()),
                hash: *hash,
            },
            Self::Derive(d) => KeyAlgorithm::Derive(d.clone()),
            Self::HkdfImport => KeyAlgorithm::HkdfImport,
            Self::Pbkdf2Import => KeyAlgorithm::Pbkdf2Import,
            Self::Argon2Import(v) => KeyAlgorithm::Argon2Import(*v),
        }
    }
}

fn extract_crypto_key_handle(
    _ctx: &Ctx<'_>,
    value: &Value<'_>,
    _for_wire: bool,
) -> Result<Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>> {
    let Ok(cls) = Class::<CryptoKey>::from_value(value) else {
        return Ok(None);
    };
    let key = ClonedCryptoKey::from_key(&cls.borrow());
    Ok(Some(std::sync::Arc::new(key)))
}

impl ClonedCryptoKey {
    fn from_key(borrow: &CryptoKey<'_>) -> Self {
        Self {
            kind: borrow.kind,
            extractable: borrow.extractable,
            algorithm: ClonedKeyAlgorithm::from_alg(&borrow.algorithm),
            name: borrow.name.to_string(),
            usages: borrow.usages.clone(),
            handle: std::sync::Arc::from(borrow.handle.as_ref()),
        }
    }
}

fn rebuild_crypto_key_value<'js>(
    ctx: &Ctx<'js>,
    handle: &std::sync::Arc<dyn std::any::Any + Send + Sync>,
) -> Result<Option<Value<'js>>> {
    let Some(cloned) = handle.downcast_ref::<ClonedCryptoKey>() else {
        return Ok(None);
    };
    let key = CryptoKey::new(
        cloned.kind,
        cloned.name.clone(),
        cloned.extractable,
        cloned.algorithm.to_alg(),
        cloned.usages.clone(),
        cloned.handle.to_vec(),
    );
    Ok(Some(Class::instance(ctx.clone(), key)?.into_value()))
}

pub fn init(ctx: &Ctx<'_>) -> Result<()> {
    #[cfg(feature = "_rustcrypto")]
    lexe_utils::clone_wire::register_native_codec(lexe_utils::clone_wire::NativeCloneCodec {
        name: "KeyObject",
        transfer_only: false,
        try_extract: |_, value, _| {
            Ok(Class::<KeyObject>::from_value(value).ok().map(|key| {
                std::sync::Arc::new(key.borrow().clone())
                    as std::sync::Arc<dyn std::any::Any + Send + Sync>
            }))
        },
        try_rebuild: |ctx, handle| {
            handle
                .downcast_ref::<KeyObject>()
                .map(|key| {
                    key.clone()
                        .into_instance(ctx.clone())
                        .map(|v| v.into_value())
                })
                .transpose()
        },
    });
    lexe_utils::clone_wire::register_native_codec(lexe_utils::clone_wire::NativeCloneCodec {
        name: "CryptoKey",
        transfer_only: false,
        try_extract: extract_crypto_key_handle,
        try_rebuild: rebuild_crypto_key_value,
    });

    let globals = ctx.globals();

    Class::<Crypto>::define(&globals)?;
    let crypto = Class::instance(ctx.clone(), Crypto {})?;

    crypto.set("createHash", Func::from(Hash::new))?;
    crypto.set("createHmac", Func::from(Hmac::new))?;
    crypto.set("randomBytes", Func::from(get_random_bytes))?;
    crypto.set("randomInt", Func::from(get_random_int))?;
    crypto.set("randomUUID", Func::from(uuidv4))?;
    crypto.set("randomFillSync", Func::from(random_fill_sync))?;
    crypto.set("randomFill", Func::from(random_fill))?;
    crypto.set("getRandomValues", Func::from(get_random_values))?;

    Class::<SubtleCrypto>::define(&globals)?;
    Class::<CryptoKey>::define(&globals)?;

    let subtle = Class::instance(ctx.clone(), SubtleCrypto {})?;
    subtle.set("decrypt", Func::from(Async(subtle_decrypt)))?;
    subtle.set("deriveKey", Func::from(Async(subtle_derive_key)))?;
    subtle.set("deriveBits", Func::from(Async(subtle_derive_bits)))?;
    subtle.set("digest", Func::from(Async(subtle_digest)))?;
    subtle.set("encrypt", Func::from(Async(subtle_encrypt)))?;
    subtle.set("exportKey", Func::from(Async(subtle_export_key)))?;
    subtle.set("generateKey", Func::from(Async(subtle_generate_key)))?;
    subtle.set("importKey", Func::from(Async(subtle_import_key)))?;
    subtle.set("sign", Func::from(Async(subtle_sign)))?;
    subtle.set("verify", Func::from(Async(subtle_verify)))?;
    subtle.set("wrapKey", Func::from(Async(subtle_wrap_key)))?;
    subtle.set("unwrapKey", Func::from(Async(subtle_unwrap_key)))?;
    let install: rquickjs::Function = ctx.eval(include_str!("subtle/bindings.js"))?;
    install.call::<_, ()>((crypto.clone(), subtle))?;

    globals.set("crypto", crypto)?;

    // Compare the opaque key data without exporting it to JavaScript. The
    // assert module compares the public algorithm, usages and flags separately.
    fn same_key_data<'js>(a: Class<'js, CryptoKey<'js>>, b: Class<'js, CryptoKey<'js>>) -> bool {
        use constant_time::ConstantTimeEq;
        a.borrow()
            .handle
            .as_ref()
            .ct_eq(b.borrow().handle.as_ref())
            .into()
    }
    globals.prop(
        "__lexeSameKeyData",
        Property::from(Func::from(same_key_data)).configurable(),
    )?;
    globals.prop(
        "__lexeIsCryptoKey",
        Property::from(Func::from(is_native_class::<CryptoKey>))
            .writable()
            .configurable(),
    )?;

    #[cfg(feature = "_rustcrypto")]
    {
        // Register KeyObject's runtime class ID before `require("node:crypto")`
        // so `util.types.isKeyObject(...)` works regardless of import order.
        let hidden = Object::new(ctx.clone())?;
        Class::<KeyObject>::define(&hidden)?;
        globals.prop(
            "__lexeIsKeyObject",
            Property::from(Func::from(is_native_class::<KeyObject>))
                .writable()
                .configurable(),
        )?;
    }

    Ok(())
}

fn str_list_to_array<'js>(ctx: Ctx<'js>, items: &[&str]) -> Result<Array<'js>> {
    let arr = Array::new(ctx)?;
    let mut names = items.to_vec();
    names.sort_unstable();
    names.dedup();
    for (idx, item) in names.into_iter().enumerate() {
        arr.set(idx, item)?;
    }
    Ok(arr)
}

fn get_hashes<'js>(ctx: Ctx<'js>) -> Result<Array<'js>> {
    str_list_to_array(
        ctx,
        &[
            "md5",
            "sha1",
            "sha256",
            "sha384",
            "sha512",
            #[cfg(feature = "_rustcrypto")]
            "sha224",
            #[cfg(feature = "_rustcrypto")]
            "sha512-224",
            #[cfg(feature = "_rustcrypto")]
            "sha512-256",
            #[cfg(feature = "_rustcrypto")]
            "sha3-224",
            #[cfg(feature = "_rustcrypto")]
            "sha3-256",
            #[cfg(feature = "_rustcrypto")]
            "sha3-384",
            #[cfg(feature = "_rustcrypto")]
            "sha3-512",
            #[cfg(feature = "_rustcrypto")]
            "shake128",
            #[cfg(feature = "_rustcrypto")]
            "shake256",
        ],
    )
}

fn get_ciphers<'js>(ctx: Ctx<'js>) -> Result<Array<'js>> {
    #[cfg(feature = "_rustcrypto")]
    use cipher::CIPHERS;
    #[cfg(not(feature = "_rustcrypto"))]
    const CIPHERS: &[&str] = &[];
    str_list_to_array(ctx, CIPHERS)
}

fn get_curves<'js>(ctx: Ctx<'js>) -> Result<Array<'js>> {
    #[cfg(feature = "_rustcrypto")]
    const CURVES: &[&str] = &["prime256v1", "secp384r1", "secp521r1", "secp256k1"];
    #[cfg(not(feature = "_rustcrypto"))]
    const CURVES: &[&str] = &[];
    str_list_to_array(ctx, CURVES)
}

pub struct CryptoModule;

impl ModuleDef for CryptoModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("createHash")?;
        declare.declare("createHmac")?;
        declare.declare("hash")?;
        declare.declare("Hash")?;
        declare.declare("Hmac")?;
        declare.declare("Crc32")?;
        declare.declare("Crc32c")?;
        declare.declare("randomBytes")?;
        declare.declare("pseudoRandomBytes")?;
        declare.declare("prng")?;
        declare.declare("rng")?;
        declare.declare("randomUUID")?;
        declare.declare("randomInt")?;
        declare.declare("randomFillSync")?;
        declare.declare("randomFill")?;
        declare.declare("getRandomValues")?;
        declare.declare("publicEncrypt")?;
        declare.declare("getHashes")?;
        declare.declare("getCiphers")?;
        declare.declare("getCurves")?;
        declare.declare("fips")?;
        declare.declare("getFips")?;
        declare.declare("setFips")?;
        declare.declare("constants")?;
        declare.declare("subtle")?;

        #[cfg(feature = "_rustcrypto")]
        {
            declare.declare("timingSafeEqual")?;
            declare.declare("hkdf")?;
            declare.declare("hkdfSync")?;
            declare.declare("pbkdf2")?;
            declare.declare("pbkdf2Sync")?;
            declare.declare("scrypt")?;
            declare.declare("scryptSync")?;
            declare.declare("Sign")?;
            declare.declare("Verify")?;
            declare.declare("createSign")?;
            declare.declare("createVerify")?;
            declare.declare("privateDecrypt")?;
            declare.declare("privateEncrypt")?;
            declare.declare("publicDecrypt")?;
            declare.declare("secureHeapUsed")?;
            declare.declare("generateKey")?;
            declare.declare("generateKeySync")?;
            declare.declare("generateKeyPair")?;
            declare.declare("generateKeyPairSync")?;
            declare.declare("DiffieHellman")?;
            declare.declare("DiffieHellmanGroup")?;
            declare.declare("createDiffieHellman")?;
            declare.declare("createDiffieHellmanGroup")?;
            declare.declare("getDiffieHellman")?;
            declare.declare("checkPrime")?;
            declare.declare("checkPrimeSync")?;
            declare.declare("generatePrime")?;
            declare.declare("generatePrimeSync")?;
            declare.declare("getCipherInfo")?;
            declare.declare("KeyObject")?;
            declare.declare("createSecretKey")?;
            declare.declare("createPrivateKey")?;
            declare.declare("createPublicKey")?;
            declare.declare("Cipheriv")?;
            declare.declare("Decipheriv")?;
            declare.declare("createCipheriv")?;
            declare.declare("createDecipheriv")?;
            declare.declare("ECDH")?;
            declare.declare("createECDH")?;
            declare.declare("diffieHellman")?;
            declare.declare("sign")?;
            declare.declare("verify")?;
            declare.declare("X509Certificate")?;
            declare.declare("setEngine")?;
            declare.declare("Certificate")?;
        }

        for algorithm in HashAlgorithm::iter() {
            declare.declare(algorithm.class_name())?;
        }

        declare.declare("crypto")?;
        declare.declare("webcrypto")?;
        declare.declare("default")?;

        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        export_default(ctx, exports, |default| {
            for algorithm in HashAlgorithm::iter() {
                let class_name: &str = algorithm.class_name();
                let algo_name = String::from(algorithm.as_str());

                let ctor = Constructor::new_class::<Hash, _, _>(
                    ctx.clone(),
                    move |ctx: Ctx<'js>, secret: Opt<ObjectBytes<'js>>| match secret.0 {
                        Some(secret) => Hash::new_hmac(ctx, algo_name.clone(), secret),
                        None => Hash::new(ctx, algo_name.clone()),
                    },
                )?;

                default.set(class_name, ctor)?;
            }

            let crypto: Object = ctx.globals().get("crypto")?;
            let subtle: Value = crypto.get("subtle")?;
            let constants = rsa::create_constants_object(ctx)?;

            Class::<Hash>::define(default)?;
            Class::<Hmac>::define(default)?;
            Class::<Crc32>::define(default)?;
            Class::<Crc32c>::define(default)?;

            default.set("createHash", Func::from(Hash::new_with_size))?;
            default.set("createHmac", Func::from(Hmac::new))?;
            default.set("hash", Func::from(hash::hash_oneshot))?;
            default.set("randomBytes", Func::from(get_random_bytes))?;
            default.set("pseudoRandomBytes", Func::from(get_random_bytes))?;
            default.set("prng", Func::from(get_random_bytes))?;
            default.set("rng", Func::from(get_random_bytes))?;
            default.set("randomInt", Func::from(get_random_int))?;
            default.set("randomUUID", Func::from(uuidv4))?;
            default.set("randomFillSync", Func::from(random_fill_sync))?;
            default.set("randomFill", Func::from(random_fill))?;
            default.set("getRandomValues", Func::from(get_random_values))?;
            default.set("publicEncrypt", Func::from(rsa::public_encrypt))?;
            default.set("getHashes", Func::from(get_hashes))?;
            default.set("getCiphers", Func::from(get_ciphers))?;
            default.set("getCurves", Func::from(get_curves))?;
            default.set("fips", 0)?;
            default.set("getFips", Func::from(|| 0i32))?;
            default.prop("constants", Property::from(constants).enumerable())?;

            #[cfg(feature = "_rustcrypto")]
            {
                Class::<KeyObject>::define(default)?;
                Class::<Cipheriv>::define(default)?;
                Class::<Decipheriv>::define(default)?;
                Class::<ECDH>::define(default)?;
                Class::<X509Certificate>::define(default)?;
                default.set("Certificate", Func::from(spkac::inspect))?;
                Class::<sign_verify::Sign>::define(default)?;
                Class::<sign_verify::Verify>::define(default)?;
                Class::<dh::DiffieHellman>::define(default)?;
                Class::<dh::DiffieHellmanGroup>::define(default)?;

                default.set("timingSafeEqual", Func::from(timing_safe_equal))?;
                default.set("hkdf", Func::from(hkdf))?;
                default.set("hkdfSync", Func::from(hkdf_sync))?;
                default.set("pbkdf2", Func::from(kdf::pbkdf2))?;
                default.set("pbkdf2Sync", Func::from(kdf::pbkdf2_sync))?;
                default.set("scrypt", Func::from(kdf::scrypt))?;
                default.set("scryptSync", Func::from(kdf::scrypt_sync))?;
                default.set("createSign", Func::from(sign_verify::create_sign))?;
                default.set("createVerify", Func::from(sign_verify::create_verify))?;
                default.set("privateDecrypt", Func::from(rsa::private_decrypt))?;
                default.set("privateEncrypt", Func::from(rsa::private_encrypt))?;
                default.set("publicDecrypt", Func::from(rsa::public_decrypt))?;
                default.set("secureHeapUsed", Func::from(secure_heap::usage))?;
                default.set("generateKey", Func::from(keygen::generate_key))?;
                default.set("generateKeySync", Func::from(keygen::generate_key_sync))?;
                default.set("generateKeyPair", Func::from(keygen::generate_key_pair))?;
                default.set(
                    "generateKeyPairSync",
                    Func::from(keygen::generate_key_pair_sync),
                )?;
                default.set("createDiffieHellman", Func::from(dh::create_diffie_hellman))?;
                default.set(
                    "createDiffieHellmanGroup",
                    Func::from(dh::create_diffie_hellman_group),
                )?;
                default.set(
                    "getDiffieHellman",
                    Func::from(dh::create_diffie_hellman_group),
                )?;
                default.set("checkPrime", Func::from(dh::check_prime))?;
                default.set("checkPrimeSync", Func::from(dh::check_prime_sync))?;
                default.set("generatePrime", Func::from(dh::generate_prime))?;
                default.set("generatePrimeSync", Func::from(dh::generate_prime_sync))?;
                default.set("getCipherInfo", Func::from(cipher::get_cipher_info))?;
                default.set("createSecretKey", Func::from(create_secret_key))?;
                default.set("createPrivateKey", Func::from(create_private_key))?;
                default.set("createPublicKey", Func::from(create_public_key))?;
                default.set("createCipheriv", Func::from(create_cipheriv))?;
                default.set("createDecipheriv", Func::from(create_decipheriv))?;
                default.set("createECDH", Func::from(create_ecdh))?;
                default.set("diffieHellman", Func::from(diffie_hellman))?;
                default.set("sign", Func::from(sign))?;
                default.set("verify", Func::from(verify))?;
            }
            // Node exposes top-level `subtle` as an alias of `webcrypto.subtle`.
            default.set("subtle", subtle)?;
            default.set("crypto", crypto.clone())?;
            default.set("webcrypto", crypto)?;
            let install: rquickjs::Function = ctx.eval(include_str!("classic.js"))?;
            #[cfg(feature = "_rustcrypto")]
            let key_types = Some(key_object::key_prototypes(ctx)?);
            #[cfg(not(feature = "_rustcrypto"))]
            let key_types: Option<Object> = None;
            install.call::<_, ()>((
                default.clone(),
                lexe_utils::error::validators(ctx)?,
                key_types,
            ))?;
            // Retain Lexe named imports while hiding the legacy CJS properties
            // from Object.keys. Reading the alias would realize its getter.
            exports.export("fips", 0)?;
            for alias in ["prng", "rng", "pseudoRandomBytes"] {
                exports.export(alias, default.get::<_, rquickjs::Function>("randomBytes")?)?;
            }
            Ok(())
        })?;

        Ok(())
    }
}

impl From<CryptoModule> for ModuleInfo<CryptoModule> {
    fn from(val: CryptoModule) -> Self {
        ModuleInfo {
            name: "crypto",
            module: val,
        }
    }
}
