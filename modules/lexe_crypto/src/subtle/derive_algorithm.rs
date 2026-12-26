// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::rc::Rc;

use lexe_utils::object::ObjectExt;
use rquickjs::{Class, Ctx, FromJs, Result, Value};

use super::{
    crypto_key::KeyKind,
    key_algorithm::{Argon2Variant, EcAlgorithm, KeyAlgorithm, KeyDerivation},
    CryptoKey, EllipticCurve,
};

#[derive(Debug)]
pub enum DeriveAlgorithm {
    X25519 {
        public_key: Rc<[u8]>,
    },
    X448 {
        public_key: Rc<[u8]>,
    },
    Ecdh {
        curve: EllipticCurve,
        public_key: Rc<[u8]>,
    },
    Derive(KeyDerivation),
}

impl<'js> FromJs<'js> for DeriveAlgorithm {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let obj = value.into_object_or_throw(ctx, "algorithm")?;

        let name = super::canonical_name(obj.get_required("name", "algorithm")?);

        Ok(match name.as_str() {
            "X25519" | "X448" | "ECDH" => {
                let value: Value = super::required_option(&obj, "public")?;
                let class = Class::<CryptoKey>::from_value(&value).map_err(|_| {
                    lexe_utils::error::invalid_arg(
                        ctx,
                        "algorithm.public",
                        "CryptoKey",
                        Some(&value),
                    )
                })?;
                let key = class.borrow();
                if key.kind != KeyKind::Public {
                    return Err(super::dom_error(
                        ctx,
                        "InvalidAccessError",
                        "algorithm.public must be a public key",
                    ));
                }
                let public_key = key.handle.clone();
                match (name.as_str(), &key.algorithm) {
                    ("X25519", KeyAlgorithm::X25519) => Self::X25519 { public_key },
                    ("X448", KeyAlgorithm::X448) => Self::X448 { public_key },
                    (
                        "ECDH",
                        KeyAlgorithm::Ec {
                            curve,
                            algorithm: EcAlgorithm::Ecdh,
                        },
                    ) => Self::Ecdh {
                        curve: *curve,
                        public_key,
                    },
                    _ => {
                        return Err(super::dom_error(
                            ctx,
                            "InvalidAccessError",
                            &format!("algorithm.public must be an {name} key"),
                        ))
                    },
                }
            },
            "HKDF" => DeriveAlgorithm::Derive(KeyDerivation::for_hkdf_object(ctx, obj)?),
            "PBKDF2" => DeriveAlgorithm::Derive(KeyDerivation::for_pbkf2_object(&ctx, obj)?),
            "Argon2d" => DeriveAlgorithm::Derive(KeyDerivation::for_argon2_object(
                ctx,
                obj,
                Argon2Variant::Argon2d,
            )?),
            "Argon2i" => DeriveAlgorithm::Derive(KeyDerivation::for_argon2_object(
                ctx,
                obj,
                Argon2Variant::Argon2i,
            )?),
            "Argon2id" => DeriveAlgorithm::Derive(KeyDerivation::for_argon2_object(
                ctx,
                obj,
                Argon2Variant::Argon2id,
            )?),
            _ => return super::algorithm_not_supported_error(ctx),
        })
    }
}
