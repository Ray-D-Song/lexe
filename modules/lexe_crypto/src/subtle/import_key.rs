// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_utils::bytes::ObjectBytes;
use rquickjs::{Array, Class, Ctx, FromJs, Result, Value};

use crate::subtle::CryptoKey;

use super::{
    crypto_key::KeyKind,
    key_algorithm::{
        KeyAlgorithm, KeyAlgorithmMode, KeyAlgorithmWithUsages, KeyFormat, KeyFormatData,
    },
};

pub enum ImportData<'js> {
    Bytes(Vec<u8>),
    Other(Value<'js>),
}

impl<'js> FromJs<'js> for ImportData<'js> {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        if let Some(obj) = value.as_object() {
            if let Some(bytes) = ObjectBytes::from_array_buffer(obj)? {
                return Ok(Self::Bytes(super::copy_input(ctx, bytes)?));
            }
        }
        Ok(Self::Other(value))
    }
}

pub async fn subtle_import_key<'js>(
    ctx: Ctx<'js>,
    format: KeyFormat,
    key_data: ImportData<'js>,
    algorithm: Value<'js>,
    extractable: bool,
    key_usages: Array<'js>,
) -> Result<Class<'js, CryptoKey<'js>>> {
    let format = match (format, key_data) {
        (KeyFormat::Jwk, ImportData::Other(data)) => KeyFormatData::Jwk(
            data.into_object()
                .ok_or_else(|| super::dom_error(&ctx, "DataError", "Invalid keyData"))?,
        ),
        (KeyFormat::Raw, ImportData::Bytes(data)) => KeyFormatData::Raw(ObjectBytes::Vec(data)),
        (KeyFormat::Pkcs8, ImportData::Bytes(data)) => KeyFormatData::Pkcs8(ObjectBytes::Vec(data)),
        (KeyFormat::Spki, ImportData::Bytes(data)) => KeyFormatData::Spki(ObjectBytes::Vec(data)),
        _ => {
            return Err(lexe_utils::error::invalid_arg(
                &ctx,
                "keyData",
                "ArrayBuffer, Buffer, TypedArray, or DataView",
                None,
            ))
        },
    };

    import_key(ctx, format, algorithm, extractable, key_usages)
}

pub fn import_key<'js>(
    ctx: Ctx<'js>,
    format: KeyFormatData<'js>,
    algorithm: Value<'js>,
    extractable: bool,
    key_usages: Array<'js>,
) -> Result<Class<'js, CryptoKey<'js>>> {
    let mut kind = KeyKind::Public;
    let mut data = Vec::new();

    let KeyAlgorithmWithUsages {
        name,
        algorithm: key_algorithm,
        public_usages,
        private_usages,
    } = KeyAlgorithm::from_js(
        &ctx,
        KeyAlgorithmMode::Import {
            kind: &mut kind,
            data: &mut data,
            format,
        },
        algorithm,
        key_usages,
    )?;

    key_algorithm.check_extractable(&ctx, &name, extractable)?;
    let usages = match kind {
        KeyKind::Public | KeyKind::Secret => public_usages,
        KeyKind::Private => private_usages,
    };

    Class::instance(
        ctx,
        CryptoKey::new(kind, name, extractable, key_algorithm, usages, data),
    )
}
