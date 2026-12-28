// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_utils::{object::ObjectExt, result::ResultExt};
use rquickjs::{ArrayBuffer, Ctx, FromJs, Promise, Result, Value};

use crate::{
    hash::HashAlgorithm,
    provider::{CryptoProvider, SimpleDigest},
    CRYPTO_PROVIDER,
};

pub fn subtle_digest<'js>(
    ctx: Ctx<'js>,
    algorithm: Value<'js>,
    data: Value<'js>,
) -> Result<Promise<'js>> {
    let algorithm = if let Some(algorithm) = algorithm.as_string() {
        algorithm.to_string().or_throw(&ctx)?
    } else if algorithm.is_object() {
        algorithm.get_required::<_, String>("name", "algorithm")?
    } else {
        return super::algorithm_not_supported_error(&ctx);
    };

    let hash_algorithm = parse_hash(&ctx, &algorithm)?;
    // Algorithm conversion can run getters that modify or transfer data.
    // Snapshot afterwards, still before returning control to the caller.
    let bytes = if unsafe { rquickjs::qjs::JS_IsDetachedBufferSource(data.as_raw()) } {
        Vec::new()
    } else {
        super::InputBytes::from_js(&ctx, data)?.0
    };
    let realm = ctx.clone();
    Promise::wrap_future(&ctx, async move {
        ArrayBuffer::new(realm, digest(&hash_algorithm, &bytes))
    })
}

pub(super) fn parse_hash(ctx: &Ctx<'_>, algorithm: &str) -> Result<HashAlgorithm> {
    match algorithm.to_ascii_uppercase().as_str() {
        "SHA-1" => Ok(HashAlgorithm::Sha1),
        "SHA-256" => Ok(HashAlgorithm::Sha256),
        "SHA-384" => Ok(HashAlgorithm::Sha384),
        "SHA-512" => Ok(HashAlgorithm::Sha512),
        _ => super::algorithm_not_supported_error(ctx),
    }
}

pub fn digest(hash_algorithm: &HashAlgorithm, data: &[u8]) -> Vec<u8> {
    let mut hasher = CRYPTO_PROVIDER.digest(*hash_algorithm);
    hasher.update(data);
    hasher.finalize()
}
