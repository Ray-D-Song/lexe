//! Synchronous Node KeyObject conversions share the WebCrypto import and
//! export checks. An opaque projection supports metadata and equality only.
use super::{parse_pkcs8_private_der, parse_public_key_from_spki_der, KeyMaterial, KeyObject};
use crate::{
    subtle::{
        self,
        key_algorithm::{KeyFormat, KeyFormatData},
        CryptoKey, KeyKind,
    },
    ClonedCryptoKey,
};
use constant_time::ConstantTimeEq;
use lexe_utils::{bytes::ObjectBytes, result::ResultExt};
use rquickjs::{Array, Class, Ctx, IntoJs, Result, Value};
use std::sync::Arc;

#[derive(Clone)]
pub struct OpaqueKey(pub(super) Arc<ClonedCryptoKey>);

impl std::fmt::Debug for OpaqueKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpaqueKey")
    }
}
impl PartialEq for OpaqueKey {
    fn eq(&self, other: &Self) -> bool {
        self.0.kind == other.0.kind
            && bool::from(self.0.handle.as_ref().ct_eq(other.0.handle.as_ref()))
    }
}

impl OpaqueKey {
    pub(super) fn asymmetric_type(&self) -> Option<&'static str> {
        match self.0.name.as_str() {
            "RSA-PSS" | "RSASSA-PKCS1-v1_5" | "RSA-OAEP" => Some("rsa"),
            "ECDH" | "ECDSA" => Some("ec"),
            "Ed25519" => Some("ed25519"),
            "Ed448" => Some("ed448"),
            "X25519" => Some("x25519"),
            "X448" => Some("x448"),
            _ => None,
        }
    }
    fn matches(&self, ctx: &Ctx<'_>, other: &KeyObject) -> Result<bool> {
        if other.key_type() != self.0.kind.as_str() {
            return Ok(false);
        }
        let alg = self
            .0
            .algorithm
            .to_alg()
            .as_object(ctx, &self.0.name)?
            .into_value();
        let usages = self
            .0
            .usages
            .clone()
            .into_js(ctx)?
            .into_array()
            .ok_or_else(|| rquickjs::Exception::throw_type(ctx, "Invalid usages"))?;
        match other.import_crypto(ctx.clone(), alg, false, usages) {
            Ok(key) => Ok(bool::from(
                self.0.handle.as_ref().ct_eq(key.borrow().handle.as_ref()),
            )),
            Err(rquickjs::Error::Exception) => {
                ctx.catch();
                Ok(false)
            },
            Err(err) => Err(err),
        }
    }
}

pub(super) fn material_from_crypto<'js>(
    ctx: &Ctx<'js>,
    key: &CryptoKey<'js>,
) -> Result<KeyMaterial> {
    if !key.extractable {
        return Ok(KeyMaterial::Opaque(OpaqueKey(Arc::new(
            ClonedCryptoKey::from_key(key),
        ))));
    }
    let format = match key.kind {
        KeyKind::Public => KeyFormat::Spki,
        KeyKind::Private => KeyFormat::Pkcs8,
        KeyKind::Secret => KeyFormat::Raw,
    };
    let subtle::ExportOutput::Bytes(bytes) = subtle::export_key(ctx, format, key)? else {
        return Err(subtle::dom_error(ctx, "DataError", "Invalid key data"));
    };
    match key.kind {
        KeyKind::Secret => Ok(KeyMaterial::Secret(crate::secure_heap::SecretBytes::new(
            ctx, bytes,
        )?)),
        KeyKind::Public => parse_public_key_from_spki_der(&bytes).or_throw(ctx),
        KeyKind::Private => parse_pkcs8_private_der(&bytes).or_throw(ctx),
    }
}

impl KeyObject {
    pub(crate) fn same_material(&self, ctx: &Ctx<'_>, other: &Self) -> Result<bool> {
        match (&self.material, &other.material) {
            (KeyMaterial::Opaque(a), KeyMaterial::Opaque(b)) => Ok(a == b),
            (KeyMaterial::Opaque(a), _) => a.matches(ctx, other),
            (_, KeyMaterial::Opaque(b)) => b.matches(ctx, self),
            _ => Ok(self.material == other.material),
        }
    }

    pub(super) fn import_crypto<'js>(
        &self,
        ctx: Ctx<'js>,
        algorithm: Value<'js>,
        extractable: bool,
        usages: Array<'js>,
    ) -> Result<Class<'js, CryptoKey<'js>>> {
        let data = match &self.material {
            KeyMaterial::Opaque(_) => {
                return Err(subtle::dom_error(
                    &ctx,
                    "InvalidAccessError",
                    "key is not extractable",
                ))
            },
            KeyMaterial::Secret(bytes) => KeyFormatData::Raw(ObjectBytes::Vec(bytes.to_vec())),
            _ if self.key_type() == "private" => {
                KeyFormatData::Pkcs8(ObjectBytes::Vec(self.export_pkcs8_der().or_throw(&ctx)?))
            },
            _ => KeyFormatData::Spki(ObjectBytes::Vec(self.export_spki_der().or_throw(&ctx)?)),
        };
        subtle::import_key(ctx, data, algorithm, extractable, usages)
    }
}
