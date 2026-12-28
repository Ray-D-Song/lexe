// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use rquickjs::{
    atom::PredefinedAtom,
    prelude::{Opt, This},
    Coerced, Exception, Object, Result, Value,
};

use lexe_utils::object::ObjectExt;

#[rquickjs::class]
#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
pub struct Event {
    event_type: String,
    bubbles: bool,
    cancelable: bool,
    composed: bool,
}

impl Event {
    pub(super) fn from_type(event_type: String) -> Self {
        Self {
            event_type,
            bubbles: false,
            cancelable: false,
            composed: false,
        }
    }

    pub(super) fn read_options(&mut self, options: &Value) -> Result<()> {
        if options.is_null() || options.is_undefined() {
            return Ok(());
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
    pub fn new(event_type: Coerced<String>, options: Opt<Value<'_>>) -> Result<Self> {
        let mut event = Self::from_type(event_type.0);
        if let Some(options) = options.0 {
            event.read_options(&options)?;
        }
        Ok(event)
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
