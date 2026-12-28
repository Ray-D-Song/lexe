// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use rquickjs::{
    atom::PredefinedAtom,
    prelude::{Opt, This},
    Coerced, Ctx, Exception, Object, Result, Value,
};

use lexe_utils::object::ObjectExt;

#[rquickjs::class]
#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
pub struct Event {
    event_type: String,
    bubbles: bool,
    cancelable: bool,
    composed: bool,
    trusted: bool,
}

impl Event {
    pub(super) fn from_type(event_type: String) -> Self {
        Self {
            event_type,
            bubbles: false,
            cancelable: false,
            composed: false,
            trusted: false,
        }
    }

    pub fn trusted(event_type: &str) -> Self {
        Self {
            trusted: true,
            ..Self::from_type(event_type.to_owned())
        }
    }

    pub(super) fn read_options(&mut self, options: &Value) -> Result<()> {
        if options.is_null() || options.is_undefined() {
            return Ok(());
        }
        if !options.is_object() || options.is_array() || options.is_function() {
            return Err(lexe_utils::error::invalid_arg(
                options.ctx(),
                "options",
                "object",
                Some(options),
            ));
        }
        for (name, slot) in [
            ("bubbles", &mut self.bubbles),
            ("cancelable", &mut self.cancelable),
            ("composed", &mut self.composed),
        ] {
            if let Some(Coerced(value)) = options.get_optional(name)? {
                *slot = value;
            }
        }
        Ok(())
    }
}

// Subclass instances have distinct native layouts, but Event.prototype's
// accessors and initEvent must accept any of them as the receiver.
fn with_event<T>(object: &Object, access: impl FnOnce(&mut Event) -> T) -> Result<T> {
    let ctx = object.ctx();
    if let Some(base) = super::probe_class::<Event>(ctx, object) {
        return Ok(access(&mut *base.try_borrow_mut()?));
    }
    macro_rules! derived {
        ($($class:ident),*) => {$(
            if let Some(derived) = super::probe_class::<super::$class>(ctx, object) {
                return Ok(access(&mut derived.try_borrow_mut()?.event));
            }
        )*};
    }
    derived!(
        CustomEvent,
        MessageEvent,
        ErrorEvent,
        CloseEvent,
        ProgressEvent
    );
    Err(lexe_utils::error::with_code(
        ctx,
        Exception::throw_type(ctx, "Value of \"this\" must be of type Event"),
        "ERR_INVALID_THIS",
    ))
}

pub(super) fn is_event(value: Value<'_>) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    let ctx = obj.ctx();
    super::probe_class::<Event>(ctx, obj).is_some()
        || super::probe_class::<super::CustomEvent>(ctx, obj).is_some()
        || super::probe_class::<super::MessageEvent>(ctx, obj).is_some()
        || super::probe_class::<super::ErrorEvent>(ctx, obj).is_some()
        || super::probe_class::<super::ProgressEvent>(ctx, obj).is_some()
        || super::probe_class::<super::CloseEvent>(ctx, obj).is_some()
}

pub(super) fn event_type(ctx: &Ctx<'_>, name: Opt<Coerced<String>>) -> Result<Coerced<String>> {
    name.0.ok_or_else(|| {
        lexe_utils::error::with_code(
            ctx,
            Exception::throw_type(ctx, "The \"type\" argument must be specified"),
            "ERR_MISSING_ARGS",
        )
    })
}

pub(super) fn reinitialize(
    object: Object,
    event_type: String,
    bubbles: bool,
    cancelable: bool,
) -> Result<()> {
    with_event(&object, |event| {
        event.event_type = event_type;
        event.bubbles = bubbles;
        event.cancelable = cancelable;
    })
}

#[rquickjs::methods]
impl Event {
    #[qjs(constructor)]
    pub fn construct(
        ctx: Ctx<'_>,
        name: Opt<Coerced<String>>,
        options: Opt<Value<'_>>,
    ) -> Result<Self> {
        Self::new(event_type(&ctx, name)?, options)
    }

    #[qjs(skip)]
    pub fn new(event_type: Coerced<String>, options: Opt<Value<'_>>) -> Result<Self> {
        let mut event = Self::from_type(event_type.0);
        if let Some(options) = options.0 {
            event.read_options(&options)?;
        }
        Ok(event)
    }

    #[qjs(get, enumerable, rename = "isTrusted")]
    pub fn is_trusted(this: This<Object<'_>>) -> Result<bool> {
        with_event(&this, |event| event.trusted)
    }

    #[qjs(get, enumerable, configurable)]
    pub fn bubbles(this: This<Object<'_>>) -> Result<bool> {
        with_event(&this, |event| event.bubbles)
    }

    #[qjs(get, enumerable, configurable)]
    pub fn cancelable(this: This<Object<'_>>) -> Result<bool> {
        with_event(&this, |event| event.cancelable)
    }

    #[qjs(get, enumerable, configurable)]
    pub fn composed(this: This<Object<'_>>) -> Result<bool> {
        with_event(&this, |event| event.composed)
    }

    #[qjs(get, enumerable, configurable, rename = "type")]
    pub fn event_type(this: This<Object<'_>>) -> Result<String> {
        with_event(&this, |event| event.event_type.clone())
    }

    #[qjs(prop, configurable, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag() -> &'static str {
        stringify!(Event)
    }
}
