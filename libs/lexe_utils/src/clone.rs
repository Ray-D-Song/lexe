// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use std::collections::{HashMap, HashSet};

use rquickjs::{
    atom::PredefinedAtom,
    function::{Constructor, Opt, This},
    object::Property,
    qjs, Array, ArrayBuffer, Ctx, Function, Object, Result, Type, Value,
};

use super::{
    clone_wire::{
        is_native_transferable, throw_data_clone_error, try_clone_native, try_transfer_native,
        PendingTransfer,
    },
    object::ObjectExt,
    primordials::{BasePrimordials, Primordial},
};

enum Pending<'js> {
    Properties(Object<'js>, Object<'js>),
    Map(Object<'js>, Object<'js>),
    Set(Object<'js>, Object<'js>),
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
}

pub fn structured_clone<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
    options: Opt<Object<'js>>,
) -> Result<Value<'js>> {
    let primordials = BasePrimordials::get(ctx)?;
    let mut transfer = HashSet::new();
    if let Some(options) = options.0 {
        if let Some(items) = options.get_optional::<_, Array>("transfer")? {
            for item in items.iter::<Value>() {
                let item = item?;
                if unsafe { qjs::JS_IsArrayBuffer(item.as_raw()) } {
                    if ArrayBuffer::from_value(item.clone()).is_none() {
                        return Err(throw_data_clone_error(ctx, "Detached ArrayBuffer"));
                    }
                } else if !is_native_transferable(ctx, &item)? {
                    return Err(throw_data_clone_error(
                        ctx,
                        "Invalid value in transfer list",
                    ));
                }
                if !transfer.insert(item) {
                    return Err(throw_data_clone_error(ctx, "Duplicate transferable"));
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
    };
    let result = graph.copy(value)?;
    graph.populate()?;

    // A view can occur before or after its backing buffer. Don't detach the
    // source until all offsets, lengths and contents have been read.
    for item in &graph.transfer {
        if !unsafe { qjs::JS_IsArrayBuffer(item.as_raw()) } && !graph.copies.contains_key(item) {
            try_transfer_native(ctx, item, &mut graph.native_transfers)?;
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

impl<'js> CloneGraph<'_, 'js> {
    /// Allocate a shell before following any outgoing edges, including Map keys.
    fn copy(&mut self, value: Value<'js>) -> Result<Value<'js>> {
        match value.type_of() {
            Type::Proxy => {
                return Err(throw_data_clone_error(
                    self.ctx,
                    "A Proxy value could not be cloned",
                ))
            },
            Type::Function | Type::Constructor | Type::Promise | Type::Symbol => {
                return Err(throw_data_clone_error(
                    self.ctx,
                    "The value could not be cloned.",
                ))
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
                try_transfer_native(self.ctx, &value, &mut self.native_transfers)?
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
        if unsafe { qjs::JS_IsWeakMap(raw) || qjs::JS_IsWeakSet(raw) } {
            return Err(throw_data_clone_error(
                ctx,
                "Weak collections cannot be cloned",
            ));
        }
        if let Some(array) = source.as_array() {
            let target = Array::new(ctx.clone())?.into_object();
            target.set("length", array.len())?;
            self.pending
                .push(Pending::Properties(source.clone(), target.clone()));
            return Ok(target.into_value());
        }
        if source.is_instance_of(&p.constructor_date) {
            return p.constructor_date.construct((source.clone(),));
        }
        if source.is_instance_of(&p.constructor_regexp) {
            return p.constructor_regexp.construct((source.clone(),));
        }
        if source.is_instance_of(&p.constructor_map) {
            let target: Object = p.constructor_map.construct(())?;
            self.pending
                .push(Pending::Map(source.clone(), target.clone()));
            return Ok(target.into_value());
        }
        if source.is_instance_of(&p.constructor_set) {
            let target: Object = p.constructor_set.construct(())?;
            self.pending
                .push(Pending::Set(source.clone(), target.clone()));
            return Ok(target.into_value());
        }

        if p.function_array_buffer_is_view
            .call::<_, bool>((source.clone(),))?
        {
            let ctor: Constructor = source.get(PredefinedAtom::Constructor)?;
            let (buffer, offset, length): (Value, u32, u32) =
                if source.is_instance_of(&p.constructor_data_view) {
                    (
                        p.data_view_get_buffer.call((This(source.clone()),))?,
                        p.data_view_get_byte_offset.call((This(source.clone()),))?,
                        p.data_view_get_byte_length.call((This(source.clone()),))?,
                    )
                } else {
                    (
                        p.typed_array_get_buffer.call((This(source.clone()),))?,
                        p.typed_array_get_byte_offset
                            .call((This(source.clone()),))?,
                        source.get("length")?,
                    )
                };
            return ctor.construct((self.copy(buffer)?, offset, length));
        }
        if unsafe { qjs::JS_IsArrayBuffer(raw) } {
            let ab = ArrayBuffer::from_object(source.clone())
                .ok_or_else(|| throw_data_clone_error(ctx, "Detached ArrayBuffer"))?;
            let bytes = ab
                .as_bytes()
                .ok_or_else(|| throw_data_clone_error(ctx, "Detached ArrayBuffer"))?;
            return Ok(ArrayBuffer::new_copy(ctx.clone(), bytes)?.into_value());
        }
        if let Some(cloned) = try_clone_native(ctx, source.as_value())? {
            return Ok(cloned);
        }
        let target = if source.is_instance_of(&p.constructor_error) {
            let message: String = source.get(PredefinedAtom::Message)?;
            p.constructor_error.construct((message,))?
        } else {
            Object::new(ctx.clone())?
        };
        self.pending
            .push(Pending::Properties(source.clone(), target.clone()));
        Ok(target.into_value())
    }

    fn populate(&mut self) -> Result<()> {
        let p = self.primordials;
        while let Some(item) = self.pending.pop() {
            match item {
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
                    let entries: Array = p.function_array_from.call((source,))?;
                    let set: Function = p.prototype_map.get("set")?;
                    for entry in entries.iter::<Array>() {
                        let entry = entry?;
                        let key = self.copy(entry.get(0)?)?;
                        let value = self.copy(entry.get(1)?)?;
                        set.call::<_, ()>((This(target.clone()), key, value))?;
                    }
                },
                Pending::Set(source, target) => {
                    let entries: Array = p.function_array_from.call((source,))?;
                    let add: Function = p.prototype_set.get("add")?;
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
