// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use rquickjs::{atom::PredefinedAtom, prelude::Opt, Coerced, Ctx, IntoJs, Null, Result, Value};

use lexe_utils::object::ObjectExt;

#[rquickjs::class]
#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
pub struct CustomEvent<'js> {
    pub(super) event: super::Event,
    detail: Option<Value<'js>>,
}

#[rquickjs::methods]
impl<'js> CustomEvent<'js> {
    #[qjs(constructor)]
    pub fn new(
        ctx: Ctx<'js>,
        name: Opt<Coerced<String>>,
        options: Opt<Value<'js>>,
    ) -> Result<Self> {
        let event_type = super::event::event_type(&ctx, name)?;
        let mut event = super::Event::from_type(event_type.0);
        let mut detail = None;
        if let Some(options) = options.0 {
            event.read_options(&options)?;
            if let Some(opt) = options.get_optional("detail")? {
                detail = opt;
            }
        }
        Ok(Self { event, detail })
    }

    #[qjs(get, enumerable, configurable)]
    pub fn detail(
        this: rquickjs::function::This<rquickjs::Object<'js>>,
        ctx: Ctx<'js>,
    ) -> Result<Value<'js>> {
        let event = super::probe_class::<Self>(&ctx, &this).ok_or_else(|| {
            lexe_utils::error::with_code(
                &ctx,
                rquickjs::Exception::throw_type(
                    &ctx,
                    "Value of \"this\" must be of type CustomEvent",
                ),
                "ERR_INVALID_THIS",
            )
        })?;
        if let Some(detail) = &event.try_borrow()?.detail {
            return Ok(detail.clone());
        }
        Null.into_js(&ctx)
    }

    #[qjs(prop, configurable, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag() -> &'static str {
        stringify!(CustomEvent)
    }
}
