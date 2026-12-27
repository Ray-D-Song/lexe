// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use super::InputBytes;
use lexe_utils::object::ObjectExt;
use rquickjs::{Ctx, Exception, FromJs, Result, Value};

use super::algorithm_not_supported_error;

#[derive(Debug)]
pub enum EncryptionAlgorithm {
    AesCbc {
        iv: Box<[u8]>,
    },
    AesCtr {
        counter: Box<[u8]>,
        length: u32,
    },
    AesGcm {
        iv: Box<[u8]>,
        tag_length: u8,
        additional_data: Option<Box<[u8]>>,
    },
    ChaCha20Poly1305 {
        iv: [u8; 12],
        tag_length: u8,
        additional_data: Option<Box<[u8]>>,
    },
    RsaOaep {
        label: Option<Box<[u8]>>,
    },
    AesKw,
}

impl<'js> FromJs<'js> for EncryptionAlgorithm {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let obj = if let Some(name) = value.as_string() {
            let dict = rquickjs::Object::new(ctx.clone())?;
            dict.set("name", name.clone())?;
            dict
        } else {
            value.into_object_or_throw(ctx, "algorithm")?
        };

        let name = super::canonical_name(obj.get_required("name", "algorithm")?);

        match name.as_str() {
            "AES-CBC" => {
                let iv = obj
                    .get_required::<_, InputBytes>("iv", "algorithm")?
                    .0
                    .into_boxed_slice();

                if iv.len() != 16 {
                    return Err(super::dom_error(
                        ctx,
                        "OperationError",
                        "algorithm.iv must contain exactly 16 bytes",
                    ));
                }

                Ok(EncryptionAlgorithm::AesCbc { iv })
            },
            "AES-CTR" => {
                let counter = obj
                    .get_required::<_, InputBytes>("counter", "algorithm")?
                    .0
                    .into_boxed_slice();

                let length = obj.get_required::<_, u32>("length", "algorithm")?;

                if counter.len() != 16 || !matches!(length, 32 | 64 | 128) {
                    return Err(Exception::throw_message(
                        ctx,
                        "invalid counter length. Currently supported 32/64/128 bits",
                    ));
                }

                Ok(EncryptionAlgorithm::AesCtr { counter, length })
            },
            "AES-GCM" => {
                let iv = obj
                    .get_required::<_, InputBytes>("iv", "algorithm")?
                    .0
                    .into_boxed_slice();

                if !(12..=128).contains(&iv.len()) {
                    return Err(super::dom_error(
                        ctx,
                        "OperationError",
                        "Invalid initialization vector",
                    ));
                }

                let additional_data = obj
                    .get_optional::<_, InputBytes>("additionalData")?
                    .map(|v| v.0)
                    .map(|vec| vec.into_boxed_slice());

                let tag_length = obj.get_optional::<_, u8>("tagLength")?.unwrap_or(128);

                if !matches!(tag_length, 32 | 64 | 96 | 104 | 112 | 120 | 128) {
                    return Err(super::dom_error(
                        ctx,
                        "OperationError",
                        &format!("{tag_length} is not a valid AES-GCM tag length"),
                    ));
                }

                Ok(EncryptionAlgorithm::AesGcm {
                    iv,
                    additional_data,
                    tag_length,
                })
            },
            "ChaCha20-Poly1305" => {
                let iv_bytes = obj.get_required::<_, InputBytes>("iv", "algorithm")?.0;
                let iv: [u8; 12] = iv_bytes.try_into().map_err(|_| {
                    Exception::throw_type(ctx, "ChaCha20-Poly1305 iv must be 12 bytes (96 bits)")
                })?;
                let additional_data = obj
                    .get_optional::<_, InputBytes>("additionalData")?
                    .map(|v| v.0)
                    .map(|vec| vec.into_boxed_slice());
                let tag_length = obj.get_optional::<_, u8>("tagLength")?.unwrap_or(128);
                if tag_length != 128 {
                    return Err(Exception::throw_message(
                        ctx,
                        "Invalid tagLength for ChaCha20-Poly1305 (must be 128)",
                    ));
                }
                Ok(EncryptionAlgorithm::ChaCha20Poly1305 {
                    iv,
                    tag_length,
                    additional_data,
                })
            },
            "RSA-OAEP" => {
                let label = obj
                    .get_optional::<_, InputBytes>("label")?
                    .map(|bytes| bytes.0)
                    .map(|vec| vec.into_boxed_slice());

                Ok(EncryptionAlgorithm::RsaOaep { label })
            },
            "AES-KW" => Ok(EncryptionAlgorithm::AesKw),
            _ => algorithm_not_supported_error(ctx),
        }
    }
}
