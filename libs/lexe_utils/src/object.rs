// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::collections::BTreeMap;

use rquickjs::{
    atom::PredefinedAtom, function::IntoJsFunc, prelude::Func, qjs, Array, Coerced, Ctx, Error,
    Exception, FromJs, IntoAtom, IntoJs, Object, Result, Undefined, Value,
};

use crate::primordials::{BasePrimordials, Primordial};

/// Read an own property without invoking JS getters or proxy traps. An accessor
/// shadows inherited values with `undefined`. Missing keys and proxies yield `None`.
pub fn own_property_value<'js>(
    object: &Object<'js>,
    key: PredefinedAtom,
) -> Result<Option<Value<'js>>> {
    if unsafe { qjs::JS_IsProxy(object.as_raw()) } {
        return Ok(None);
    }
    let ctx = object.ctx();
    let raw = ctx.as_raw().as_ptr();
    let mut desc = qjs::JSPropertyDescriptor {
        flags: 0,
        value: qjs::JS_UNDEFINED,
        getter: qjs::JS_UNDEFINED,
        setter: qjs::JS_UNDEFINED,
    };
    // bindgen uses signed atom constants on MSVC and unsigned ones on Unix.
    // PredefinedAtom normalizes both to the same QuickJS atom ID.
    let atom = key as qjs::JSAtom;
    let rc = unsafe { qjs::JS_GetOwnProperty(raw, &mut desc, object.as_raw(), atom) };
    if rc < 0 {
        return Err(Error::Exception);
    }
    if rc == 0 {
        return Ok(None);
    }
    // The descriptor owns all three references. Transfer only the value.
    unsafe {
        qjs::JS_FreeValue(raw, desc.getter);
        qjs::JS_FreeValue(raw, desc.setter);
        Ok(Some(Value::from_raw(ctx.clone(), desc.value)))
    }
}

/// Follow proxies for native brand checks. Property access should still go
/// through the original receiver so application traps run normally.
pub fn proxy_target<'js>(value: &Value<'js>) -> Result<Value<'js>> {
    let mut target = value.clone();
    while unsafe { qjs::JS_IsProxy(target.as_raw()) } {
        let ctx = value.ctx();
        // JS_GetProxyTarget returns an owned reference or throws on revocation.
        target = unsafe {
            Value::from_raw(
                ctx.clone(),
                qjs::JS_GetProxyTarget(ctx.as_raw().as_ptr(), target.as_raw()),
            )
        };
        if target.is_exception() {
            return Err(Error::Exception);
        }
    }
    Ok(target)
}

pub trait ObjectExt<'js> {
    fn get_optional<K: IntoAtom<'js> + Clone, V: FromJs<'js>>(&self, k: K) -> Result<Option<V>>;
    fn get_required<K: AsRef<str>, V: FromJs<'js>>(
        &self,
        k: K,
        object_name: &'static str,
    ) -> Result<V>;
    fn into_object_or_throw(self, ctx: &Ctx<'js>, object_name: &'static str)
        -> Result<Object<'js>>;
}

impl<'js> ObjectExt<'js> for Object<'js> {
    fn get_optional<K: IntoAtom<'js> + Clone, V: FromJs<'js> + Sized>(
        &self,
        k: K,
    ) -> Result<Option<V>> {
        self.get::<K, Option<V>>(k)
    }

    fn get_required<K: AsRef<str>, V: FromJs<'js>>(
        &self,
        k: K,
        object_name: &'static str,
    ) -> Result<V> {
        let k = k.as_ref();
        self.get::<&str, Option<V>>(k)?.ok_or_else(|| {
            Exception::throw_type(
                self.ctx(),
                &[object_name, " '", k, "' property required"].concat(),
            )
        })
    }

    fn into_object_or_throw(self, _: &Ctx<'js>, _: &'static str) -> Result<Object<'js>> {
        Ok(self)
    }
}

impl<'js> ObjectExt<'js> for Value<'js> {
    fn get_optional<K: IntoAtom<'js> + Clone, V: FromJs<'js>>(&self, k: K) -> Result<Option<V>> {
        if let Some(obj) = self.as_object() {
            return obj.get_optional(k);
        }
        Ok(None)
    }

    fn get_required<K: AsRef<str>, V: FromJs<'js>>(
        &self,
        k: K,
        object_name: &'static str,
    ) -> Result<V> {
        self.as_object()
            .ok_or_else(|| not_a_object_error(self.ctx(), object_name))?
            .get_required(k, object_name)
    }

    fn into_object_or_throw(
        self,
        ctx: &Ctx<'js>,
        object_name: &'static str,
    ) -> Result<Object<'js>> {
        self.into_object()
            .ok_or_else(|| not_a_object_error(ctx, object_name))
    }
}

pub fn not_a_object_error(ctx: &Ctx<'_>, object_name: &str) -> Error {
    Exception::throw_type(ctx, &[object_name, " is not an object"].concat())
}

pub struct Proxy<'js> {
    target: Value<'js>,
    options: Object<'js>,
}

impl<'js> IntoJs<'js> for Proxy<'js> {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        BasePrimordials::get(ctx)?
            .constructor_proxy
            .construct::<_, Value>((self.target, self.options))
    }
}

impl<'js> Proxy<'js> {
    pub fn new(ctx: Ctx<'js>) -> Result<Self> {
        let options = Object::new(ctx.clone())?;
        Ok(Self {
            target: Undefined.into_value(ctx),
            options,
        })
    }

    pub fn with_target(ctx: Ctx<'js>, target: Value<'js>) -> Result<Self> {
        let options = Object::new(ctx)?;
        Ok(Self { target, options })
    }

    pub fn setter<T, P>(&self, setter: Func<T, P>) -> Result<()>
    where
        T: IntoJsFunc<'js, P> + 'js,
    {
        self.options.set(PredefinedAtom::Setter, setter)?;
        Ok(())
    }

    pub fn getter<T, P>(&self, getter: Func<T, P>) -> Result<()>
    where
        T: IntoJsFunc<'js, P> + 'js,
    {
        self.options.set(PredefinedAtom::Getter, getter)?;
        Ok(())
    }
}

pub fn map_to_entries<'js, K, V, M>(ctx: &Ctx<'js>, map: M) -> Result<Array<'js>>
where
    M: IntoIterator<Item = (K, V)>,
    K: IntoJs<'js>,
    V: IntoJs<'js>,
{
    let array = Array::new(ctx.clone())?;
    for (idx, (key, value)) in map.into_iter().enumerate() {
        let entry = Array::new(ctx.clone())?;
        entry.set(0, key)?;
        entry.set(1, value)?;
        array.set(idx, entry)?;
    }

    Ok(array)
}

pub fn array_to_btree_map<'js>(
    ctx: &Ctx<'js>,
    array: Array<'js>,
) -> Result<BTreeMap<String, Coerced<String>>> {
    let value = object_from_entries(ctx, array)?;
    let value = value.into_value();
    BTreeMap::from_js(ctx, value)
}

pub fn object_from_entries<'js>(ctx: &Ctx<'js>, array: Array<'js>) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    for value in array.into_iter().flatten() {
        if let Some(entry) = value.as_array() {
            if let Ok(key) = entry.get::<Value>(0) {
                if let Ok(value) = entry.get::<Value>(1) {
                    let _ = obj.set(key, value); //ignore result of failed
                }
            }
        }
    }
    Ok(obj)
}

#[cfg(test)]
mod tests {
    use super::{own_property_value, Object, PredefinedAtom};
    use lexe_test::test_sync_with;

    #[tokio::test]
    async fn inspection_reads_predefined_keys_without_running_user_code() {
        test_sync_with(|ctx| {
            use PredefinedAtom::{Constructor, Name, SymbolToStringTag};

            let object: Object = ctx.eval(
                "({ constructor: class Box {}, [Symbol.toStringTag]: 42,
                    get name() { throw Error('getter called') } })",
            )?;
            let ctor = own_property_value(&object, Constructor)?.unwrap();
            let name = own_property_value(ctor.as_object().unwrap(), Name)?.unwrap();
            assert_eq!(name.as_string().unwrap().to_string()?, "Box");
            let tag = own_property_value(&object, SymbolToStringTag)?.unwrap();
            assert_eq!(tag.as_int(), Some(42));
            assert!(own_property_value(&object, Name)?.unwrap().is_undefined());

            let plain: Object = ctx.eval("({})")?;
            assert!(own_property_value(&plain, Constructor)?.is_none());
            let proxy: Object = ctx.eval(
                "new Proxy({}, { getOwnPropertyDescriptor() { throw Error('trap called') } })",
            )?;
            assert!(own_property_value(&proxy, Name)?.is_none());
            Ok(())
        })
        .await;
    }
}
