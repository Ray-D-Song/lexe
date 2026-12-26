// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_utils::{object::ObjectExt, result::ResultExt};
use rquickjs::{Ctx, FromJs, Result, Value};

use crate::hash::HashAlgorithm;

use super::{
    algorithm_not_supported_error, key_algorithm::extract_sha_hash, to_name_and_maybe_object,
};

#[derive(Debug)]
pub enum SigningAlgorithm {
    Ecdsa { hash: HashAlgorithm },
    Ed25519,
    Ed448,
    RsaPss { salt_length: u32 },
    RsassaPkcs1v15,
    Hmac,
}

impl SigningAlgorithm {
    pub fn check_key(&self, ctx: &Ctx<'_>, key: &super::CryptoKey<'_>, usage: &str) -> Result<()> {
        let name = match self {
            Self::Ecdsa { .. } => "ECDSA",
            Self::Ed25519 => "Ed25519",
            Self::Ed448 => "Ed448",
            Self::RsaPss { .. } => "RSA-PSS",
            Self::RsassaPkcs1v15 => "RSASSA-PKCS1-v1_5",
            Self::Hmac => "HMAC",
        };
        if !key.name.eq_ignore_ascii_case(name) {
            return Err(super::dom_error(
                ctx,
                "InvalidAccessError",
                &format!("Unable to use this key to {usage}"),
            ));
        }
        key.check_validity(ctx, usage)?;
        if let (
            Self::RsaPss { salt_length },
            super::key_algorithm::KeyAlgorithm::Rsa {
                hash,
                modulus_length,
                ..
            },
        ) = (self, &key.algorithm)
        {
            let max = (modulus_length.saturating_sub(1).div_ceil(8) as usize)
                .checked_sub(hash.digest_len() + 2);
            if max.is_none_or(|limit| *salt_length as usize > limit) {
                let max = max.unwrap_or_default();
                let message = format!("The value of \"algorithm.saltLength\" is out of range. It must be >= 0 && <= {max}. Received {salt_length}");
                let _ = lexe_utils::error::out_of_range(ctx, &message);
                let cause = ctx.catch();
                let _ = super::dom_error(
                    ctx,
                    "OperationError",
                    "The operation failed for an operation-specific reason",
                );
                let error = ctx.catch();
                if let Some(obj) = error.as_object() {
                    obj.prop(
                        "cause",
                        rquickjs::object::Property::from(cause)
                            .writable()
                            .configurable(),
                    )?;
                }
                return Err(ctx.throw(error));
            }
        }
        Ok(())
    }
}

impl<'js> FromJs<'js> for SigningAlgorithm {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let (name, obj) = to_name_and_maybe_object(ctx, value)?;

        let algorithm = match name.as_str() {
            "Ed25519" => SigningAlgorithm::Ed25519,
            "Ed448" => {
                if let Ok(opts) = obj {
                    if let Some(context) = opts.get_optional::<_, super::InputBytes>("context")? {
                        if !context.0.is_empty() {
                            return Err(super::dom_error(
                                ctx,
                                "NotSupportedError",
                                "Non zero-length context is not supported",
                            ));
                        }
                    }
                }
                SigningAlgorithm::Ed448
            },
            "HMAC" => SigningAlgorithm::Hmac,
            "RSASSA-PKCS1-v1_5" => SigningAlgorithm::RsassaPkcs1v15,
            "ECDSA" => {
                let obj = obj.or_throw(ctx)?;
                let hash = extract_sha_hash(ctx, &obj)?;
                SigningAlgorithm::Ecdsa { hash }
            },
            "RSA-PSS" => {
                let salt_length = obj.or_throw(ctx)?.get_required("saltLength", "algorithm")?;

                SigningAlgorithm::RsaPss { salt_length }
            },
            _ => return algorithm_not_supported_error(ctx),
        };
        Ok(algorithm)
    }
}
