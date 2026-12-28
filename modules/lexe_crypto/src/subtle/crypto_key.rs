// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{cell::OnceCell, rc::Rc};

use lexe_utils::str_enum;
use rquickjs::{
    atom::PredefinedAtom,
    class::{Trace, Tracer},
    Ctx, Exception, IntoJs, Result, Value,
};

use super::key_algorithm::KeyAlgorithm;

#[derive(PartialEq, Clone, Copy)]
pub enum KeyKind {
    Secret,
    Private,
    Public,
}

str_enum!(KeyKind,Secret => "secret", Private => "private", Public => "public");

#[rquickjs::class]
pub struct CryptoKey<'js> {
    pub kind: KeyKind,
    pub extractable: bool,
    pub algorithm: KeyAlgorithm,
    pub name: Box<str>,
    pub usages: Vec<String>,
    pub handle: Rc<[u8]>,
    // These JS projections have stable identity. Key checks and exports
    // always use the original native metadata even if JS mutates them.
    algorithm_value: OnceCell<Value<'js>>,
    usages_value: OnceCell<Value<'js>>,
}

// Only the two traced JS values carry the runtime lifetime. OnceCell does
// not implement JsLifetime, so the derive cannot express the rebind.
unsafe impl<'js> rquickjs::JsLifetime<'js> for CryptoKey<'js> {
    type Changed<'to> = CryptoKey<'to>;
}

impl CryptoKey<'_> {
    pub fn new<N, H>(
        kind: KeyKind,
        name: N,
        extractable: bool,
        algorithm: KeyAlgorithm,
        usages: Vec<String>,
        handle: H,
    ) -> Self
    where
        N: Into<Box<str>>,
        H: Into<Rc<[u8]>>,
    {
        Self {
            kind,
            extractable,
            algorithm,
            name: name.into(),
            usages,
            handle: handle.into(),
            algorithm_value: OnceCell::new(),
            usages_value: OnceCell::new(),
        }
    }
}

impl<'js> Trace<'js> for CryptoKey<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        if let Some(value) = self.algorithm_value.get() {
            value.trace(tracer);
        }
        if let Some(value) = self.usages_value.get() {
            value.trace(tracer);
        }
    }
}

#[rquickjs::methods]
impl<'js> CryptoKey<'js> {
    #[qjs(constructor)]
    fn constructor(ctx: Ctx<'_>) -> Result<Self> {
        Err(lexe_utils::error::with_code(
            &ctx,
            Exception::throw_type(&ctx, "Illegal constructor"),
            "ERR_ILLEGAL_CONSTRUCTOR",
        ))
    }

    #[qjs(get, enumerable, configurable, rename = "type")]
    pub fn get_type(&self) -> &str {
        self.kind.as_str()
    }

    #[qjs(get, enumerable, configurable)]
    pub fn extractable(&self) -> bool {
        self.extractable
    }

    #[qjs(prop, configurable, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag() -> &'static str {
        stringify!(CryptoKey)
    }

    #[qjs(get, enumerable, configurable)]
    pub fn algorithm(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        if let Some(value) = self.algorithm_value.get() {
            return Ok(value.clone());
        }
        let value = self
            .algorithm
            .as_object(&ctx, self.name.as_ref())?
            .into_value();
        Ok(self.algorithm_value.get_or_init(|| value).clone())
    }

    #[qjs(get, enumerable, configurable)]
    pub fn usages(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        if let Some(value) = self.usages_value.get() {
            return Ok(value.clone());
        }
        let value = self.usages.clone().into_js(&ctx)?;
        Ok(self.usages_value.get_or_init(|| value).clone())
    }
}

impl CryptoKey<'_> {
    pub fn check_validity(&self, ctx: &Ctx<'_>, usage: &str) -> Result<()> {
        if self.usages.iter().any(|key| key == usage) {
            return Ok(());
        }
        let message = match usage {
            "deriveKey" | "deriveBits" => format!("baseKey does not have {usage} usage"),
            "encrypt" | "decrypt" | "wrapKey" | "unwrapKey" => {
                "The requested operation is not valid for the provided key".to_owned()
            },
            _ => format!("Unable to use this key to {usage}"),
        };
        Err(super::dom_error(ctx, "InvalidAccessError", &message))
    }
}
