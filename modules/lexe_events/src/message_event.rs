// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_utils::object::ObjectExt;
use rquickjs::{
    atom::PredefinedAtom,
    class::{Trace, Tracer},
    prelude::Opt,
    Array, Coerced, Ctx, Exception, FromJs, Function, IntoJs, JsLifetime, Null, Object, Result,
    Value,
};

// worker_threads installs a brand check backed by its per-runtime WeakMap.
// Checking prototype inheritance would also accept look-alike receivers.
type PortBrand = for<'js> fn(&Ctx<'js>, &Value<'js>) -> Result<bool>;
static PORT_BRAND: std::sync::OnceLock<PortBrand> = std::sync::OnceLock::new();

fn check_port<'js>(ctx: &Ctx<'js>, value: &Value<'js>, name: &str) -> Result<()> {
    if let Some(check) = PORT_BRAND.get() {
        if check(ctx, value)? {
            return Ok(());
        }
    }
    let repr = if value.is_object() {
        "{}".to_owned()
    } else {
        Coerced::<String>::from_js(ctx, value.clone())?.0
    };
    Err(Exception::throw_type(ctx, &format!(
        "MessageEvent constructor: Expected eventInitDict.{name} (\"{repr}\") to be an instance of MessagePort."
    )))
}

#[rquickjs::class]
#[derive(JsLifetime)]
pub struct MessageEvent<'js> {
    event_type: String,
    bubbles: bool,
    cancelable: bool,
    composed: bool,
    data: Value<'js>,
    origin: String,
    last_event_id: String,
    source: Value<'js>,
    ports: Value<'js>,
}

impl<'js> Trace<'js> for MessageEvent<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        tracer.mark(&self.data);
        tracer.mark(&self.source);
        tracer.mark(&self.ports);
    }
}

fn freeze_empty_array<'js>(ctx: &Ctx<'js>) -> Result<Value<'js>> {
    let arr = Array::new(ctx.clone())?;
    let freeze: Function = ctx.eval("Object.freeze")?;
    freeze.call((arr,))
}

#[rquickjs::methods]
impl<'js> MessageEvent<'js> {
    #[qjs(constructor)]
    pub fn new(
        ctx: Ctx<'js>,
        event_type: Coerced<String>,
        options: Opt<Value<'js>>,
    ) -> Result<Self> {
        let mut bubbles = false;
        let mut cancelable = false;
        let mut composed = false;
        let mut data = Null.into_value(ctx.clone());
        let mut origin = String::new();
        let mut last_event_id = String::new();
        let mut source = Null.into_value(ctx.clone());
        let mut ports = freeze_empty_array(&ctx)?;

        if let Some(options) = options.0 {
            if !options.is_undefined() && !options.is_null() {
                if !options.is_object() {
                    return Err(Exception::throw_type(
                        &ctx,
                        "Failed to construct 'MessageEvent': parameter 2 is not of type 'Object'.",
                    ));
                }
                if let Some(opt) = options.get_optional("bubbles")? {
                    bubbles = opt;
                }
                if let Some(opt) = options.get_optional("cancelable")? {
                    cancelable = opt;
                }
                if let Some(opt) = options.get_optional("composed")? {
                    composed = opt;
                }
                if let Some(opt) = options.get_optional::<_, Value<'js>>("data")? {
                    data = opt;
                }
                if let Some(opt) = options.get_optional::<_, Coerced<String>>("origin")? {
                    origin = opt.0;
                }
                if let Some(opt) = options.get_optional::<_, Coerced<String>>("lastEventId")? {
                    last_event_id = opt.0;
                }
                if let Some(opt) = options.get_optional::<_, Value<'js>>("source")? {
                    if !opt.is_null() {
                        check_port(&ctx, &opt, "source")?;
                    }
                    source = opt;
                }
                if let Some(opt) = options.get_optional::<_, Value<'js>>("ports")? {
                    if !opt.is_undefined() {
                        let iterable = opt
                            .as_object()
                            .map(|o| o.get::<_, Value>(rquickjs::Symbol::iterator(ctx.clone())))
                            .transpose()?
                            .is_some_and(|v| v.is_function());
                        if !iterable {
                            let repr = Coerced::<String>::from_js(&ctx, opt)?.0;
                            return Err(Exception::throw_type(&ctx, &format!(
                                "MessageEvent constructor: eventInitDict.ports ({repr}) is not iterable."
                            )));
                        }
                        use lexe_utils::primordials::{BasePrimordials, Primordial};
                        let from = BasePrimordials::get(&ctx)?.function_array_from.clone();
                        let copy: Array = from.call((opt,))?;
                        for (i, item) in copy.iter::<Value>().enumerate() {
                            check_port(&ctx, &item?, &format!("ports[{i}]"))?;
                        }
                        let freeze: Function = ctx.eval("Object.freeze")?;
                        ports = freeze.call((copy,))?;
                    }
                }
            }
        }

        Ok(Self {
            event_type: event_type.0,
            bubbles,
            cancelable,
            composed,
            data,
            origin,
            last_event_id,
            source,
            ports,
        })
    }

    #[qjs(get)]
    pub fn bubbles(&self) -> bool {
        self.bubbles
    }

    #[qjs(get)]
    pub fn cancelable(&self) -> bool {
        self.cancelable
    }

    #[qjs(get)]
    pub fn composed(&self) -> bool {
        self.composed
    }

    #[qjs(get, rename = "type")]
    pub fn event_type(&self) -> String {
        self.event_type.clone()
    }

    #[qjs(get)]
    pub fn data(&self) -> Value<'js> {
        self.data.clone()
    }

    #[qjs(get)]
    pub fn origin(&self) -> String {
        self.origin.clone()
    }

    #[qjs(get, rename = "lastEventId")]
    pub fn last_event_id(&self) -> String {
        self.last_event_id.clone()
    }

    #[qjs(get)]
    pub fn source(&self) -> Value<'js> {
        self.source.clone()
    }

    #[qjs(get)]
    pub fn ports(&self) -> Value<'js> {
        self.ports.clone()
    }

    #[qjs(get, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag(&self) -> &'static str {
        "MessageEvent"
    }
}

impl<'js> MessageEvent<'js> {
    pub fn register_port_brand(check: PortBrand) {
        let _ = PORT_BRAND.set(check);
    }

    pub fn with_data(
        ctx: &Ctx<'js>,
        event_type: impl Into<String>,
        data: Value<'js>,
    ) -> Result<Self> {
        let obj = Object::new(ctx.clone())?;
        obj.set("data", data)?;
        Self::new(
            ctx.clone(),
            Coerced(event_type.into()),
            Opt(Some(obj.into_js(ctx)?)),
        )
    }
}
