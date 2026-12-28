// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use rquickjs::{
    atom::PredefinedAtom, class::JsClass, object::Accessor, prelude::This, Array, Class, Ctx,
    Function, Object, Result, Symbol, Value,
};

use super::{object::ObjectExt, result::OptionExt};

pub static CUSTOM_INSPECT_SYMBOL_DESCRIPTION: &str = "nodejs.util.inspect.custom";

/// Change only [[Enumerable]], without invoking getters or replacing native methods.
pub struct Enumerable;

impl<'js> rquickjs::object::AsProperty<'js, ()> for Enumerable {
    fn config(
        self,
        ctx: &Ctx<'js>,
    ) -> Result<(
        rquickjs::object::PropertyFlags,
        Value<'js>,
        Value<'js>,
        Value<'js>,
    )> {
        use rquickjs::qjs::{JS_PROP_ENUMERABLE, JS_PROP_HAS_ENUMERABLE};
        let empty = Value::new_undefined(ctx.clone());
        Ok((
            (JS_PROP_HAS_ENUMERABLE | JS_PROP_ENUMERABLE) as _,
            empty.clone(),
            empty.clone(),
            empty,
        ))
    }
}

/// Web IDL exposes operations and attributes as enumerable string members.
/// Keep the constructor and symbol hooks non-enumerable.
pub fn enumerable_members(proto: &Object) -> Result<()> {
    enumerable_members_except(proto, &[])
}

pub fn enumerable_members_except(proto: &Object, exclude: &[&str]) -> Result<()> {
    for key in proto.own_keys::<String>(rquickjs::object::Filter::new().string()) {
        let key = key?;
        if key != "constructor" && !exclude.contains(&key.as_str()) {
            proto.prop(key, Enumerable)?;
        }
    }
    Ok(())
}

pub trait IteratorDef<'js>
where
    Self: 'js + JsClass<'js> + Sized,
{
    fn js_entries(&self, ctx: Ctx<'js>) -> Result<Array<'js>>;

    fn js_iterator(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let value = self.js_entries(ctx)?;
        let obj = value.as_object();
        let values_fn: Function = obj.get(PredefinedAtom::Values)?;
        values_fn.call((This(value),))
    }
}

pub fn get_class_name(value: &Value) -> Result<Option<String>> {
    value
        .get_optional::<_, Object>(PredefinedAtom::Constructor)?
        .and_then_ok(|ctor| ctor.get_optional::<_, String>(PredefinedAtom::Name))
}

#[inline(always)]
pub fn get_class<'js, C>(provided: &Value<'js>) -> Result<Option<Class<'js, C>>>
where
    C: JsClass<'js>,
{
    if provided
        .as_object()
        .map(|p| p.instance_of::<C>())
        .unwrap_or_default()
    {
        return Ok(Some(Class::<C>::from_value(provided)?));
    }
    Ok(None)
}

pub trait CustomInspectExtension<'js> {
    fn define_with_custom_inspect(globals: &Object<'js>) -> Result<()>;
}

pub trait CustomInspect<'js>
where
    Self: JsClass<'js>,
{
    fn custom_inspect(&self, ctx: Ctx<'js>) -> Result<Object<'js>>;
}

impl<'js, C> CustomInspectExtension<'js> for Class<'js, C>
where
    C: JsClass<'js> + CustomInspect<'js> + 'js,
{
    fn define_with_custom_inspect(globals: &Object<'js>) -> Result<()> {
        Self::define(globals)?;
        let custom_inspect_symbol =
            Symbol::new_global(globals.ctx().clone(), CUSTOM_INSPECT_SYMBOL_DESCRIPTION)?;
        if let Some(proto) = Class::<C>::prototype(globals.ctx())? {
            proto.prop(
                custom_inspect_symbol,
                Accessor::from(|this: This<Class<'js, C>>, ctx| this.borrow().custom_inspect(ctx)),
            )?;
        }
        Ok(())
    }
}

/// Map QuickJS predefined `JSClassID` values (`quickjs.c`) to canonical internal tags.
pub fn internal_tag_for_value(value: &Value<'_>) -> &'static str {
    let class_id = unsafe { rquickjs::qjs::JS_GetClassID(value.as_raw()) };
    match class_id {
        4 => "Number",
        5 => "String",
        6 => "Boolean",
        7 => "Symbol",
        8 | 9 => "Arguments",
        10 => "Date",
        11 => "Module",
        17 => "GeneratorFunction",
        19 => "RegExp",
        20 => "ArrayBuffer",
        21 => "SharedArrayBuffer",
        22 => "Uint8ClampedArray",
        23 => "Int8Array",
        24 => "Uint8Array",
        25 => "Int16Array",
        26 => "Uint16Array",
        27 => "Int32Array",
        28 => "Uint32Array",
        29 => "BigInt64Array",
        30 => "BigUint64Array",
        31 => "Float16Array",
        32 => "Float32Array",
        33 => "Float64Array",
        34 => "DataView",
        35 => "BigInt",
        36 => "Map",
        37 => "Set",
        38 => "WeakMap",
        39 => "WeakSet",
        44 => "Map Iterator",
        45 => "Set Iterator",
        49 => "Generator",
        51 => "Proxy",
        52 => "Promise",
        55 => "AsyncFunction",
        59 => "AsyncGeneratorFunction",
        60 => "AsyncGenerator",
        _ => "",
    }
}
