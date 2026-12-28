// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use std::collections::{HashMap, HashSet};

use rquickjs::{
    function::{Constructor, Opt, This},
    object::Property,
    qjs, Array, ArrayBuffer, Ctx, Function, Object, Result, Type, Value,
};

use super::{
    clone_wire::{
        native_transfer_type, throw_data_clone_error, try_clone_native, try_transfer_native,
        PendingTransfer,
    },
    primordials::{BasePrimordials, Primordial},
};

/// Ordinary errors have non-enumerable data properties. Keep the cause as
/// a graph edge, so aliases and cycles survive both local and IPC clones.
#[derive(Clone, Debug)]
pub(crate) struct ErrorData {
    pub name: String,
    pub message: Option<String>,
    pub stack: Option<String>,
}

impl ErrorData {
    pub fn capture<'js>(
        p: &BasePrimordials<'js>,
        source: &Object<'js>,
    ) -> Result<(Self, Option<Value<'js>>)> {
        let own_data = |key: &str| -> Result<Option<Value<'js>>> {
            let desc: Option<Object> = p
                .function_get_own_property_descriptor
                .call((source.clone(), key))?;
            match desc {
                Some(desc) if desc.contains_key("value")? => Ok(Some(desc.get("value")?)),
                _ => Ok(None),
            }
        };
        let name = source
            .get::<_, Value>("name")?
            .as_string()
            .map(|s| s.to_string())
            .transpose()?
            .unwrap_or_default();
        let message = own_data("message")?
            .map(|value| value.get::<rquickjs::Coerced<String>>().map(|s| s.0))
            .transpose()?;
        let stack = source
            .get::<_, Value>("stack")?
            .as_string()
            .map(|s| s.to_string())
            .transpose()?;
        Ok((
            Self {
                name,
                message,
                stack,
            },
            own_data("cause")?,
        ))
    }

    pub fn restore<'js>(&self, p: &BasePrimordials<'js>) -> Result<Object<'js>> {
        let constructor = match self.name.as_str() {
            "TypeError" => &p.constructor_type_error,
            "RangeError" => &p.constructor_range_error,
            "EvalError" => &p.constructor_eval_error,
            "ReferenceError" => &p.constructor_reference_error,
            "SyntaxError" => &p.constructor_syntax_error,
            "URIError" => &p.constructor_uri_error,
            _ => &p.constructor_error,
        };
        let error: Object = match &self.message {
            Some(message) => constructor.construct((message.as_str(),))?,
            None => constructor.construct(())?,
        };
        if let Some(stack) = &self.stack {
            error.prop(
                "stack",
                Property::from(stack.as_str()).writable().configurable(),
            )?;
        }
        Ok(error)
    }
}

enum Pending<'js> {
    Cause(Value<'js>, Object<'js>),
    Properties(Object<'js>, Object<'js>),
    Map(Object<'js>, Object<'js>),
    Set(Object<'js>, Object<'js>),
}

// Identity-based marks live in the runtime and never become properties of
// the object. A WeakSet supports frozen values and does not retain its keys.
#[derive(rquickjs::JsLifetime)]
struct CloneMarks<'js> {
    clone: Object<'js>,
    transfer: Object<'js>,
    has: Function<'js>,
    add: Function<'js>,
    active: std::cell::Cell<bool>,
}

impl<'js> Primordial<'js> for CloneMarks<'js> {
    fn new(ctx: &Ctx<'js>) -> Result<Self> {
        let ctor: Constructor = ctx.globals().get("WeakSet")?;
        let set: Object = ctor.construct(())?;
        Ok(Self {
            has: set.get("has")?,
            add: set.get("add")?,
            clone: set,
            transfer: ctor.construct(())?,
            active: std::cell::Cell::new(false),
        })
    }
}

pub fn init_clone_marks(ctx: &Ctx<'_>) -> Result<()> {
    CloneMarks::init(ctx)
}

pub fn mark<'js>(ctx: Ctx<'js>, value: Value<'js>, transfer: bool) -> Result<()> {
    if value.is_object() {
        let marks = CloneMarks::get(&ctx)?;
        let set = if transfer {
            &marks.transfer
        } else {
            &marks.clone
        };
        marks.add.call::<_, ()>((This(set.clone()), value))?;
        marks.active.set(true);
    }
    Ok(())
}

pub fn is_marked<'js>(ctx: &Ctx<'js>, value: &Value<'js>, transfer: bool) -> Result<bool> {
    if let Some(marks) = ctx.userdata::<CloneMarks>() {
        if marks.active.get() && value.is_object() {
            let set = if transfer {
                &marks.transfer
            } else {
                &marks.clone
            };
            return marks.has.call((This(set.clone()), value.clone()));
        }
    }
    Ok(false)
}

fn validate_transfer<'js>(ctx: &Ctx<'js>, item: &Value<'js>) -> Result<&'static str> {
    if is_marked(ctx, item, true)? {
        return Err(throw_data_clone_error(
            ctx,
            "Cannot transfer object of unsupported type.",
        ));
    }
    if unsafe { qjs::JS_IsArrayBuffer(item.as_raw()) } {
        if ArrayBuffer::from_value(item.clone()).is_none() {
            return Err(throw_data_clone_error(ctx, "Detached ArrayBuffer"));
        }
        return Ok("ArrayBuffer");
    }
    native_transfer_type(ctx, item)?
        .ok_or_else(|| throw_data_clone_error(ctx, "Invalid value in transfer list"))
}

struct CloneGraph<'a, 'js> {
    ctx: &'a Ctx<'js>,
    primordials: &'a BasePrimordials<'js>,
    transfer: HashSet<Value<'js>>,
    // Keep both ends alive for the entire graph. A hash alone is not an identity,
    // and an address can be reused as soon as a temporary JS object is dropped.
    copies: HashMap<Value<'js>, Value<'js>>,
    pending: Vec<Pending<'js>>,
    native_transfers: Vec<PendingTransfer<'js>>,
    for_wire: bool,
}

pub fn structured_clone<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
    options: Opt<Object<'js>>,
) -> Result<Value<'js>> {
    clone_graph(ctx, value, options, false)
}

pub(crate) fn clone_graph<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
    options: Opt<Object<'js>>,
    for_wire: bool,
) -> Result<Value<'js>> {
    let primordials = BasePrimordials::get(ctx)?;
    let mut transfer = HashSet::new();
    if let Some(options) = options.0 {
        let list: Value = options.get("transfer")?;
        if !list.is_undefined() {
            if !matches!(list.as_object(), Some(obj) if obj.contains_key(rquickjs::Symbol::iterator(ctx.clone()))?)
            {
                let error: Object = primordials
                    .constructor_type_error
                    .construct(("Failed to execute 'structuredClone': transfer in Options can not be converted to sequence.",))?;
                error.set("code", "ERR_INVALID_ARG_TYPE")?;
                return Err(ctx.throw(error.into_value()));
            }
            // Finish iterating before touching any buffer or native resource.
            let items: Array = primordials.function_array_from.call((list,))?;
            for item in items.iter::<Value>() {
                let item = item?;
                let name = validate_transfer(ctx, &item)?;
                if !transfer.insert(item) {
                    return Err(throw_data_clone_error(
                        ctx,
                        &format!("Transfer list contains duplicate {name}"),
                    ));
                }
            }
        }
    }

    let mut graph = CloneGraph {
        ctx,
        primordials: &primordials,
        transfer,
        copies: HashMap::new(),
        pending: Vec::new(),
        native_transfers: Vec::new(),
        for_wire,
    };
    let result = graph.copy(value)?;
    graph.populate()?;

    // A view can occur before or after its backing buffer. Don't detach the
    // source until all offsets, lengths and contents have been read.
    for item in &graph.transfer {
        // Property getters can close a port or detach a buffer during traversal.
        // Recheck before the first irreversible native transfer.
        validate_transfer(ctx, item)?;
        if !unsafe { qjs::JS_IsArrayBuffer(item.as_raw()) } && !graph.copies.contains_key(item) {
            try_transfer_native(ctx, item, for_wire, &mut graph.native_transfers)?;
        }
    }
    for transfer in graph.native_transfers {
        (transfer.commit)(ctx, &transfer.source, &transfer.target)?;
    }
    for item in graph.transfer {
        if unsafe { qjs::JS_IsArrayBuffer(item.as_raw()) } {
            if let Some(mut ab) = ArrayBuffer::from_value(item) {
                ab.detach();
            }
        }
    }
    Ok(result)
}

/// Only the engine can distinguish a wrapper from an ordinary object with
/// that prototype. Reading its payload must not call valueOf or any getter.
pub(crate) fn boxed_primitive<'js>(value: &Value<'js>) -> Option<Value<'js>> {
    // SAFETY: the engine returns an owned duplicate or the undefined sentinel.
    let raw = unsafe { qjs::JS_GetBoxedPrimitive(value.as_raw()) };
    if unsafe { qjs::JS_IsUndefined(raw) } {
        None
    } else {
        Some(unsafe { Value::from_raw(value.ctx().clone(), raw) })
    }
}

impl<'js> CloneGraph<'_, 'js> {
    /// Allocate a shell before following any outgoing edges, including Map keys.
    fn copy(&mut self, value: Value<'js>) -> Result<Value<'js>> {
        match value.type_of() {
            Type::Proxy => {
                // process.env is a host environment backed by a Proxy. Clone
                // its data, never invoking traps on arbitrary user proxies.
                let key = rquickjs::Symbol::new_global(self.ctx.clone(), "lexe.envProxy")?;
                if self.ctx.globals().get::<_, Value>(key)? == value {
                    if let Some(existing) = self.copies.get(&value) {
                        return Ok(existing.clone());
                    }
                    let env = Object::new(self.ctx.clone())?;
                    for (key, entry) in crate::env_store::snapshot_env_map(self.ctx) {
                        env.prop(
                            key,
                            Property::from(entry).writable().configurable().enumerable(),
                        )?;
                    }
                    self.copies.insert(value, env.as_value().clone());
                    return Ok(env.into_value());
                }
                return Err(throw_data_clone_error(
                    self.ctx,
                    "A Proxy value could not be cloned",
                ));
            },
            Type::Symbol => {
                let description = value.as_symbol().unwrap().description()?;
                let text = description
                    .as_string()
                    .map(|s| s.to_string())
                    .transpose()?
                    .unwrap_or_default();
                return Err(throw_data_clone_error(
                    self.ctx,
                    &format!("Symbol({text}) could not be cloned."),
                ));
            },
            Type::Function | Type::Constructor => {
                let text: String = self.primordials.function_to_string.call((This(value),))?;
                return Err(throw_data_clone_error(
                    self.ctx,
                    &format!("{text} could not be cloned."),
                ));
            },
            Type::Promise => {
                return Err(throw_data_clone_error(
                    self.ctx,
                    "#<Promise> could not be cloned.",
                ));
            },
            Type::Object | Type::Array | Type::Exception => {},
            _ => return Ok(value),
        }
        if let Some(existing) = self.copies.get(&value) {
            return Ok(existing.clone());
        }
        let source = Object::from_value(value.clone())?;
        let result = if self.transfer.contains(&value) {
            if let Some(transferred) =
                try_transfer_native(self.ctx, &value, self.for_wire, &mut self.native_transfers)?
            {
                transferred
            } else {
                self.allocate(&source)?
            }
        } else {
            self.allocate(&source)?
        };
        self.copies.insert(value, result.clone());
        Ok(result)
    }

    fn allocate(&mut self, source: &Object<'js>) -> Result<Value<'js>> {
        let ctx = self.ctx;
        let p = self.primordials;
        let raw = source.as_value().as_raw();
        // SAFETY: a non-null name points to a static ASCII literal owned by
        // QuickJS. Internal class checks cannot run JavaScript.
        let name = unsafe { qjs::JS_UncloneableName(raw) };
        if !name.is_null() {
            let label = unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy();
            return Err(throw_data_clone_error(
                ctx,
                &format!("{label} could not be cloned."),
            ));
        }
        if let Some(inner) = boxed_primitive(source.as_value()) {
            return p.constructor_object.construct((inner,));
        }
        if source.is_array() {
            let target = Array::new(ctx.clone())?.into_object();
            target.set("length", source.get::<_, u32>("length")?)?;
            self.pending
                .push(Pending::Properties(source.clone(), target.clone()));
            return Ok(target.into_value());
        }
        if unsafe { qjs::JS_IsDate(raw) } {
            let time: f64 = p.function_date_get_time.call((This(source.clone()),))?;
            return p.constructor_date.construct((time,));
        }
        if unsafe { qjs::JS_IsRegExp(raw) } {
            let parts: Array = p.function_regexp_parts.call((source.clone(),))?;
            return p
                .constructor_regexp
                .construct((parts.get::<Value>(0)?, parts.get::<Value>(1)?));
        }
        if unsafe { qjs::JS_IsMap(raw) } {
            let target: Object = p.constructor_map.construct(())?;
            self.pending
                .push(Pending::Map(source.clone(), target.clone()));
            return Ok(target.into_value());
        }
        if unsafe { qjs::JS_IsSet(raw) } {
            let target: Object = p.constructor_set.construct(())?;
            self.pending
                .push(Pending::Set(source.clone(), target.clone()));
            return Ok(target.into_value());
        }

        if p.function_array_buffer_is_view
            .call::<_, bool>((source.clone(),))?
        {
            // Use the intrinsic view kind, offset and length. Looking up
            // source.constructor runs user code and calls the deprecated
            // public Buffer constructor even for internal v8 serialization.
            let receiver = || This(source.clone());
            if unsafe { qjs::JS_IsDataView(raw) } {
                let buffer: Value = p.data_view_get_buffer.call((receiver(),))?;
                let offset: u32 = p.data_view_get_byte_offset.call((receiver(),))?;
                let length: u32 = p.data_view_get_byte_length.call((receiver(),))?;
                return p
                    .constructor_data_view
                    .construct((self.copy(buffer)?, offset, length));
            }
            let buffer: Value = p.typed_array_get_buffer.call((receiver(),))?;
            let offset: u32 = p.typed_array_get_byte_offset.call((receiver(),))?;
            let length: u32 = p.typed_array_get_length.call((receiver(),))?;
            let kind: String = p.typed_array_get_tag.call((receiver(),))?;
            let copy = self.copy(buffer)?;
            if kind == "Uint8Array" && self.for_wire {
                if let Ok(class) = ctx.globals().get::<_, Function>("Buffer") {
                    if source.is_instance_of(&class) {
                        let from: Function = class.get("from")?;
                        return from.call((This(class), copy, offset, length));
                    }
                }
            }
            let ctor: Constructor = ctx.globals().get(kind.as_str())?;
            return ctor.construct((copy, offset, length));
        }
        if unsafe { qjs::JS_IsArrayBuffer(raw) } {
            let ab = ArrayBuffer::from_object(source.clone())
                .ok_or_else(|| throw_data_clone_error(ctx, "Detached ArrayBuffer"))?;
            let bytes = ab
                .as_bytes()
                .ok_or_else(|| throw_data_clone_error(ctx, "Detached ArrayBuffer"))?;
            return Ok(ArrayBuffer::new_copy(ctx.clone(), bytes)?.into_value());
        }
        // Node's clone mark applies to ordinary and host objects. Built-in
        // containers, binary views and ArrayBuffers retain their own semantics.
        if is_marked(ctx, source.as_value(), false)? {
            return Err(throw_data_clone_error(
                ctx,
                "Cannot clone object of unsupported type",
            ));
        }
        if let Some(cloned) = try_clone_native(ctx, source.as_value())? {
            return Ok(cloned);
        }
        if source.is_error() {
            let (data, cause) = ErrorData::capture(p, source)?;
            let target = data.restore(p)?;
            if let Some(cause) = cause {
                self.pending.push(Pending::Cause(cause, target.clone()));
            }
            return Ok(target.into_value());
        }
        let target = Object::new(ctx.clone())?;
        self.pending
            .push(Pending::Properties(source.clone(), target.clone()));
        Ok(target.into_value())
    }

    fn populate(&mut self) -> Result<()> {
        let p = self.primordials;
        while let Some(item) = self.pending.pop() {
            match item {
                Pending::Cause(cause, target) => {
                    target.prop(
                        "cause",
                        Property::from(self.copy(cause)?).writable().configurable(),
                    )?;
                },
                Pending::Properties(source, target) => {
                    for key in source.keys::<String>() {
                        let key = key?;
                        let cloned = self.copy(source.get(&key)?)?;
                        // Create an own data property even for "__proto__".
                        target.prop(
                            key,
                            Property::from(cloned)
                                .writable()
                                .enumerable()
                                .configurable(),
                        )?;
                    }
                },
                Pending::Map(source, target) => {
                    let iter: Value = p.function_map_entries.call((This(source),))?;
                    let entries: Array = p.function_array_from.call((iter,))?;
                    let set = &p.function_map_set;
                    for entry in entries.iter::<Array>() {
                        let entry = entry?;
                        let key = self.copy(entry.get(0)?)?;
                        let value = self.copy(entry.get(1)?)?;
                        set.call::<_, ()>((This(target.clone()), key, value))?;
                    }
                },
                Pending::Set(source, target) => {
                    let iter: Value = p.function_set_values.call((This(source),))?;
                    let entries: Array = p.function_array_from.call((iter,))?;
                    let add = &p.function_set_add;
                    for entry in entries.iter::<Value>() {
                        let value = self.copy(entry?)?;
                        add.call::<_, ()>((This(target.clone()), value))?;
                    }
                },
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {

    use lexe_test::test_sync_with;
    use rquickjs::{function::Opt, Object, Value};

    use crate::primordials::{BasePrimordials, Primordial};

    use super::structured_clone;

    #[tokio::test]
    async fn clone() {
        test_sync_with(|ctx| {
            BasePrimordials::init(&ctx)?;
            let value: Object = ctx.eval(
                r#"
const a = {
   "foo":{
      "bar":"baz"
   },
   "foo1":{
      "bar1":"baz1",
      "bar11":"baz11"
   }
};
a
"#,
            )?;

            let cloned = structured_clone(&ctx, value.clone().into_value(), Opt(None))?
                .into_object()
                .unwrap();

            let json = ctx
                .json_stringify(value.clone())?
                .unwrap()
                .to_string()?
                .to_string();

            let clone_json = ctx
                .json_stringify(cloned.clone())?
                .unwrap()
                .to_string()?
                .to_string();

            assert_eq!(json, clone_json);

            assert_ne!(
                value.get::<_, Value>("foo")?,
                cloned.get::<_, Value>("foo")?
            );

            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn clone_circular() {
        test_sync_with(|ctx| {
            BasePrimordials::init(&ctx)?;
            let value: Object = ctx.eval(
                r#"
const originalObject = { foo: { bar: "baz",arr: [1,2,3] }  };
originalObject.foo.circularRef = originalObject;
originalObject.foo.circularRef2 = originalObject;
originalObject.foo.circularRef3 = originalObject.foo;
originalObject.ref2 = originalObject;
originalObject
"#,
            )?;
            let copy = structured_clone(&ctx, value.clone().into_value(), Opt(None))?
                .into_object()
                .unwrap();
            let foo: Object = copy.get("foo")?;
            assert_ne!(value, copy);
            assert_eq!(copy.get::<_, Object>("ref2")?, copy);
            assert_eq!(foo.get::<_, Object>("circularRef")?, copy);
            assert_eq!(foo.get::<_, Object>("circularRef2")?, copy);
            assert_eq!(foo.get::<_, Object>("circularRef3")?, foo);

            Ok(())
        })
        .await
    }
}
