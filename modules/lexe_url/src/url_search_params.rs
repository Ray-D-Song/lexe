// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use lexe_utils::{
    primordials::{BasePrimordials, Primordial},
    string::UsvString,
};
use rquickjs::{
    atom::PredefinedAtom,
    class::Trace,
    function::{Opt, This},
    Array, Class, Ctx, FromJs, Function, IntoJs, Null, Object, Result, Symbol, Value,
};
use url::Url;

use super::{convert_trailing_space, throw_coded, CodedError};

/// Represents `URLSearchParams` in the JavaScript context
///
/// <https://developer.mozilla.org/en-US/docs/Web/API/URLSearchParams>
///
/// # Examples
///
/// ```rust,ignore
/// // This is JavaScript
/// const params = new URLSearchParams();
/// params.set("foo", "bar");
/// ```
#[derive(Clone, Trace, rquickjs::JsLifetime)]
#[rquickjs::class]
pub struct URLSearchParams {
    // URL and URLSearchParams work together to manipulate URLs, so using a
    // reference counter (Rc) allows them to have shared ownership of the
    // undering Url, and a RefCell allows interior mutability.
    #[qjs(skip_trace)]
    pub url: Rc<RefCell<Url>>,
    #[qjs(skip_trace)]
    revision: Cell<usize>,
    #[qjs(skip_trace)]
    raw_query: Cell<bool>,
}

// URLSearchParams is designed to operate directly on the underlying Url to
// avoid maintaining derived state that can get out of sync. When it's used
// independently, it still needs a valid URL (http://example.com), but this
// doesn't have any effect on using URLSearchParams with URL as the params are
// stringified when added to a URL.
//
// ```js
// const params = new URLSearchParams("foo=bar");
// const url = new URL("http://github.com");
// url.search = params; // This works as expected
// ```
#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> URLSearchParams {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'js>, init: Opt<Value<'js>>) -> Result<Self> {
        match init.0 {
            Some(value) if value.is_object() => {
                Self::from_object(&ctx, Object::from_js(&ctx, value)?)
            },
            Some(value) if !value.is_null() && !value.is_undefined() => {
                Ok(Self::from_str(UsvString::from_js(&ctx, value)?.0))
            },
            _ => Ok(Self::empty()),
        }
    }

    //
    // Properties
    //

    #[qjs(get, enumerable, configurable)]
    pub fn size(&self) -> usize {
        self.url.borrow().query_pairs().count()
    }

    #[qjs(get, configurable, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag(&self) -> &'static str {
        stringify!(URLSearchParams)
    }

    //
    // Instance methods
    //

    pub fn append(&self, key: UsvString, value: UsvString) {
        // A URL may contain unescaped commas, %20, or omitted equals
        // signs. The first edit reserializes *all* pairs using form rules.
        // Subsequent appends can extend the canonical query in place.
        let reserialize = self.raw_query.get();
        self.changed();
        let mut url = self.url.borrow_mut();
        convert_trailing_space(&mut url);
        if reserialize {
            let old = url.query_pairs().into_owned().collect::<Vec<_>>();
            url.query_pairs_mut().clear().extend_pairs(old);
        }
        url.query_pairs_mut().append_pair(&key, &value);
    }

    pub fn delete(&self, ctx: Ctx<'js>, key: UsvString, value: Opt<Value<'js>>) -> Result<()> {
        let key = key.0;
        let value = optional_value(&ctx, value)?;
        self.changed();
        convert_trailing_space(&mut self.url.borrow_mut());

        let new_pairs: Vec<_> = self
            .url
            .borrow()
            .query_pairs()
            .filter(|(k, v)| {
                if let Some(value) = value.as_ref() {
                    return !(*k == key && *v == *value);
                }
                *k != key
            })
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();

        if !new_pairs.is_empty() {
            self.url
                .borrow_mut()
                .query_pairs_mut()
                .clear()
                .extend_pairs(new_pairs);
        } else {
            self.url.borrow_mut().set_query(None);
        }
        Ok(())
    }

    pub fn entries(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
    ) -> Result<Class<'js, URLSearchParamsIter<'js>>> {
        Self::iterator(this, ctx)
    }

    pub fn for_each(
        this: This<Class<'js, Self>>,
        callback: Function<'js>,
        this_arg: Opt<Value<'js>>,
    ) -> Result<()> {
        // A callback can edit this list or replace the owning URL's search string.
        // Never keep a URL or class borrow across JavaScript calls.
        let mut iter = URLSearchParamsIter::new(this.0.clone(), IterKind::Entries);
        while let Some((key, value)) = iter.next_pair() {
            callback.call::<_, ()>((
                This(
                    this_arg
                        .0
                        .clone()
                        .unwrap_or_else(|| Value::new_undefined(callback.ctx().clone())),
                ),
                value,
                key,
                this.0.clone(),
            ))?;
        }
        Ok(())
    }

    pub fn get(&self, ctx: Ctx<'js>, key: UsvString) -> Result<Value<'js>> {
        let key = key.0;
        match self
            .url
            .borrow()
            .query_pairs()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v)
        {
            Some(value) => value.into_js(&ctx),
            None => Null.into_js(&ctx),
        }
    }

    pub fn get_all(&self, key: UsvString) -> Vec<String> {
        let key = key.0;
        self.url
            .borrow()
            .query_pairs()
            .filter_map(|(k, v)| if k == key { Some(v.to_string()) } else { None })
            .collect()
    }

    pub fn has(&self, ctx: Ctx<'js>, key: UsvString, value: Opt<Value<'js>>) -> Result<bool> {
        let value = optional_value(&ctx, value)?;
        let key = key.0;
        Ok(self.url.borrow().query_pairs().any(|(k, v)| {
            if let Some(value) = value.as_ref() {
                return *k == key && *v == *value;
            }
            *k == key
        }))
    }

    pub fn keys(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
    ) -> Result<Class<'js, URLSearchParamsIter<'js>>> {
        Class::instance(ctx, URLSearchParamsIter::new(this.0, IterKind::Keys))
    }

    pub fn set(&self, key: UsvString, value: UsvString) {
        self.changed();
        convert_trailing_space(&mut self.url.borrow_mut());

        let mut replacement = Some(value.0);
        let mut new_query_pairs = Vec::new();
        for (name, val) in self.url.borrow().query_pairs() {
            if name != key.0 {
                new_query_pairs.push((name.into_owned(), val.into_owned()));
            } else if let Some(val) = replacement.take() {
                new_query_pairs.push((name.into_owned(), val));
            }
        }
        if let Some(val) = replacement {
            new_query_pairs.push((key.0, val));
        }

        self.url
            .borrow_mut()
            .query_pairs_mut()
            .clear()
            .extend_pairs(new_query_pairs);
    }

    pub fn sort(&self) {
        self.changed();
        let mut new_pairs: Vec<(String, String)> =
            self.url.borrow().query_pairs().into_owned().collect();
        new_pairs.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));

        if new_pairs.is_empty() {
            self.url.borrow_mut().set_query(None);
        } else {
            self.url
                .borrow_mut()
                .query_pairs_mut()
                .clear()
                .extend_pairs(new_pairs);
        }
    }

    pub fn to_string(&self) -> String {
        // The Url create doesn't properly encode query params for all edge
        // cases, so we need to construct the query string by percent-encoding
        // each key/value
        // TODO: This should probably be fixed in the Url crate
        let url = self.url.borrow();
        url.query_pairs().fold(
            String::with_capacity(url.query().map_or(0, |q| q.len())),
            |mut acc, (key, value)| {
                if !acc.is_empty() {
                    acc.push('&');
                }
                url::form_urlencoded::byte_serialize(key.as_bytes()).for_each(|b| acc.push_str(b));
                acc.push('=');
                url::form_urlencoded::byte_serialize(value.as_bytes())
                    .for_each(|b| acc.push_str(b));
                acc
            },
        )
    }

    pub fn values(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
    ) -> Result<Class<'js, URLSearchParamsIter<'js>>> {
        Class::instance(ctx, URLSearchParamsIter::new(this.0, IterKind::Values))
    }

    #[qjs(rename = PredefinedAtom::SymbolIterator)]
    pub fn iterator(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
    ) -> Result<Class<'js, URLSearchParamsIter<'js>>> {
        Class::instance(ctx, URLSearchParamsIter::new(this.0, IterKind::Entries))
    }
}

impl<'js> URLSearchParams {
    pub(super) fn query_replaced(&self) {
        self.changed();
        self.raw_query.set(true);
    }

    fn changed(&self) {
        self.raw_query.set(false);
        self.revision.set(self.revision.get().wrapping_add(1));
    }

    fn empty() -> Self {
        Self::from_url(&Rc::new(RefCell::new(
            Url::parse("http://example.com").unwrap(),
        )))
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(query: String) -> Self {
        let params = Self::empty();
        let raw = query.strip_prefix('?').unwrap_or(&query);
        params
            .url
            .borrow_mut()
            .query_pairs_mut()
            .extend_pairs(url::form_urlencoded::parse(raw.as_bytes()));
        params
    }

    pub fn from_url(url: &Rc<RefCell<Url>>) -> Self {
        Self {
            url: Rc::clone(url),
            revision: Cell::new(0),
            raw_query: Cell::new(url.borrow().query().is_some()),
        }
    }

    pub fn from_array(ctx: &Ctx<'js>, array: Array<'js>) -> Result<Self> {
        let params = Self::empty();
        let invalid = || {
            throw_coded(
                ctx,
                CodedError::Type,
                "ERR_INVALID_TUPLE",
                "Each query pair must be an iterable [name, value] tuple",
            )
        };
        let from = &BasePrimordials::get(ctx)?.function_array_from;
        for item in array {
            let item = item?;
            let object = item.as_object().ok_or_else(invalid)?;
            if !object
                .get::<_, Value>(Symbol::iterator(ctx.clone()))?
                .is_function()
            {
                return Err(invalid());
            }
            let pair: Array = from.call((item,))?;
            if pair.len() != 2 {
                return Err(invalid());
            }
            let name = pair.get::<UsvString>(0)?;
            let value = pair.get::<UsvString>(1)?;
            params
                .url
                .borrow_mut()
                .query_pairs_mut()
                .append_pair(&name, &value);
        }
        Ok(params)
    }

    pub fn from_object(ctx: &Ctx<'js>, object: Object<'js>) -> Result<Self> {
        let iterator: Value = object.get(Symbol::iterator(ctx.clone()))?;
        if !iterator.is_undefined() && !iterator.is_null() {
            if !iterator.is_function() {
                return Err(throw_coded(
                    ctx,
                    CodedError::Type,
                    "ERR_ARG_NOT_ITERABLE",
                    "Query pairs must be iterable",
                ));
            }
            let entries = BasePrimordials::get(ctx)?
                .function_array_from
                .call((object,))?;
            return Self::from_array(ctx, entries);
        }

        // Web IDL record keys can collide after lone surrogates are replaced.
        // Replace the value while preserving the first insertion position.
        let mut positions = HashMap::<String, usize>::new();
        let mut pairs = Vec::<(String, String)>::new();
        lexe_utils::primordials::for_each_record_key(&object, |key| {
            let name = UsvString::from_js(ctx, key.clone())?.0;
            let value = object.get::<_, UsvString>(key)?.0;
            if let Some(index) = positions.get(&name) {
                pairs[*index].1 = value;
            } else {
                positions.insert(name.clone(), pairs.len());
                pairs.push((name, value));
            }
            Ok(())
        })?;
        let params = Self::empty();
        params
            .url
            .borrow_mut()
            .query_pairs_mut()
            .extend_pairs(pairs);
        Ok(params)
    }
}

#[derive(rquickjs::JsLifetime)]
enum IterKind {
    Entries,
    Keys,
    Values,
}

#[derive(Trace, rquickjs::JsLifetime)]
#[rquickjs::class]
pub struct URLSearchParamsIter<'js> {
    params: Class<'js, URLSearchParams>,
    #[qjs(skip_trace)]
    kind: IterKind,
    index: usize,
    revision: Option<usize>,
    #[qjs(skip_trace)]
    pairs: std::vec::IntoIter<(String, String)>,
}

impl<'js> URLSearchParamsIter<'js> {
    fn new(params: Class<'js, URLSearchParams>, kind: IterKind) -> Self {
        Self {
            params,
            kind,
            index: 0,
            revision: None,
            pairs: Vec::new().into_iter(),
        }
    }

    fn next_pair(&mut self) -> Option<(String, String)> {
        let params = self.params.borrow();
        let revision = params.revision.get();
        if self.revision != Some(revision) {
            self.pairs = params
                .url
                .borrow()
                .query_pairs()
                .into_owned()
                .skip(self.index)
                .collect::<Vec<_>>()
                .into_iter();
            self.revision = Some(revision);
        }
        let pair = self.pairs.next()?;
        self.index += 1;
        Some(pair)
    }
}

// util.inspect must not advance an iterator or retain a borrow across
// callbacks. Take a snapshot of only the remaining live query pairs.
pub(super) fn remaining<'js>(
    ctx: Ctx<'js>,
    iterator: Class<'js, URLSearchParamsIter<'js>>,
) -> Result<Array<'js>> {
    let iterator = iterator.borrow();
    let params = iterator.params.borrow();
    let result = Array::new(ctx)?;
    for (index, (name, value)) in params
        .url
        .borrow()
        .query_pairs()
        .skip(iterator.index)
        .enumerate()
    {
        match iterator.kind {
            IterKind::Entries => result.set(index, vec![name.into_owned(), value.into_owned()])?,
            IterKind::Keys => result.set(index, name.into_owned())?,
            IterKind::Values => result.set(index, value.into_owned())?,
        }
    }
    Ok(result)
}

#[rquickjs::methods]
impl<'js> URLSearchParamsIter<'js> {
    #[qjs(rename = PredefinedAtom::SymbolIterator)]
    pub fn iterator(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.0
    }

    pub fn next(&mut self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        let obj = Object::new(ctx.clone())?;
        if let Some((name, value)) = self.next_pair() {
            obj.set("done", false)?;
            match self.kind {
                IterKind::Entries => obj.set("value", vec![name, value])?,
                IterKind::Keys => obj.set("value", name)?,
                IterKind::Values => obj.set("value", value)?,
            }
        } else {
            obj.set("done", true)?;
            obj.set("value", Value::new_undefined(ctx))?;
        }
        Ok(obj)
    }
}

fn optional_value<'js>(ctx: &Ctx<'js>, value: Opt<Value<'js>>) -> Result<Option<String>> {
    value
        .0
        .filter(|v| !v.is_undefined())
        .map(|v| UsvString::from_js(ctx, v).map(|s| s.0))
        .transpose()
}

#[cfg(test)]
mod tests {
    use lexe_test::test_sync_with;
    use rquickjs::{CatchResultExt, Class};

    use super::*;

    #[tokio::test]
    async fn test_basic() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                params.append('b', '4');
                params.append('c', 8);
                params.delete('a');
                params.delete('b', '2');
                params.toString()
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "b=4&c=8");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_iterate() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                let res = [];
                for (const [name, value] of params) {
                    res.push(`${name}=${value}`);
                }
                res.join('&')
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "a=1&b=2&a=3");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_iterate_entries() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                let res = [];
                for (const [name, value] of params.entries()) {
                    res.push(`${name}=${value}`);
                }
                res.join('&')
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "a=1&b=2&a=3");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_iterate_keys() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                let res = [];
                for (const name of params.keys()) {
                    res.push(name);
                }
                res.join('&')
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "a&b&a");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_iterate_values() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                let res = [];
                for (const name of params.values()) {
                    res.push(name);
                }
                res.join('&')
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "1&2&3");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_new_string() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams('a=1&b=2&a=3');
                params.toString()
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "a=1&b=2&a=3");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_new_string_url() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams('https://google.com?a=1&b=2&a=3');
                params.toString()
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "https%3A%2F%2Fgoogle.com%3Fa=1&b=2&a=3");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_new_object() {
        test_sync_with(|ctx| {
            BasePrimordials::init(&ctx)?;
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams({'a': 1, 'b': 2});
                params.toString()
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "a=1&b=2");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_new_array() {
        test_sync_with(|ctx| {
            BasePrimordials::init(&ctx)?;
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams([['a', 1], ['b', 2], ['a', 3]]);
                params.toString()
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "a=1&b=2&a=3");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_new_iterator() {
        test_sync_with(|ctx| {
            BasePrimordials::init(&ctx)?;
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                const params2 = new URLSearchParams(params.entries());
                params2.toString()
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "a=1&b=2&a=3");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_size() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<usize, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                params.size
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, 3);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_set() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                params.set('a', '4');
                params.toString()
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "a=4&b=2");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_get() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                params.get('a')
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "1");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_get_missing() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<bool, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                params.get('c') === null
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert!(result);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_get_all() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                params.getAll('a').join('&')
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "1&3");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_get_all_missing() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                params.getAll('c').join('&')
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_has() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<bool, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                params.has('b')
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert!(result);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_has_value() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<bool, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                params.has('b', 5)
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert!(!result);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_has_not() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<bool, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '1');
                params.append('b', '2');
                params.append('a', '3');
                params.has('c')
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert!(!result);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_sort() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '3');
                params.append('b', '2');
                params.append('a', '1');
                params.sort();
                params.toString()
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "a=3&a=1&b=2");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn test_for_each() {
        test_sync_with(|ctx| {
            Class::<URLSearchParams>::define(&ctx.globals()).unwrap();
            let result = ctx
                .eval::<String, _>(
                    r#"
                const params = new URLSearchParams();
                params.append('a', '3');
                params.append('b', '2');
                params.append('a', '1');
                let res = [];
                params.forEach((value, name) => {
                    res.push(`${name}=${value}`);
                });
                res.join('&')
            "#,
                )
                .catch(&ctx)
                .unwrap();
            assert_eq!(result, "a=3&b=2&a=1");
            Ok(())
        })
        .await
    }
}
