// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#![allow(clippy::uninlined_format_args)]

use std::{collections::BTreeMap, rc::Rc};

use hyper::HeaderMap;
use lexe_utils::{
    class::CustomInspect,
    primordials::{BasePrimordials, Primordial},
};
use rquickjs::{
    atom::PredefinedAtom,
    class::Trace,
    methods,
    prelude::{Func, Opt, This},
    Array, Class, Coerced, Ctx, Exception, FromJs, Function, IntoJs, JsLifetime, Null, Object,
    Result, Symbol, Value,
};

const HEADERS_KEY_COOKIE: &str = "cookie";
const HEADERS_KEY_SET_COOKIE: &str = "set-cookie";
pub const HEADERS_KEY_CONTENT_TYPE: &str = "content-type";

type ImmutableString = Rc<str>;

// https://fetch.spec.whatwg.org/#concept-headers-guard
#[derive(Clone, Default, PartialEq)]
pub enum HeadersGuard {
    #[default]
    None,
    Request,
    RequestNoCors,
    Response,
    Immutable,
}

#[derive(Clone, Default, Trace, JsLifetime)]
#[rquickjs::class]
pub struct Headers {
    #[qjs(skip_trace)]
    headers: Vec<(ImmutableString, ImmutableString)>,
    // JS iteration uses normalized names. The HTTP/1 encoder needs the
    // first spelling, even after values with different casing are merged.
    #[qjs(skip_trace)]
    spelling: BTreeMap<ImmutableString, ImmutableString>,
    #[qjs(skip_trace)]
    guard: HeadersGuard,
}

#[methods(rename_all = "camelCase")]
impl Headers {
    #[qjs(constructor)]
    pub fn new<'js>(ctx: Ctx<'js>, init: Opt<Value<'js>>) -> Result<Self> {
        if let Some(init) = init.into_inner() {
            if init.is_undefined() {
                return Ok(Self::default());
            }
            if !init.is_object() {
                return Err(Exception::throw_type(&ctx, "Invalid argument"));
            }
            return Self::from_value(&ctx, init, HeadersGuard::None);
        }

        Ok(Self {
            headers: Vec::new(),
            spelling: BTreeMap::new(),
            guard: HeadersGuard::None,
        })
    }

    pub fn append<'js>(&mut self, ctx: Ctx<'js>, name: String, value: Value<'js>) -> Result<()> {
        let key: ImmutableString = name.to_ascii_lowercase().into();
        if !is_http_header_name(&key) {
            return Err(Exception::throw_type(&ctx, "Invalid key"));
        }

        let mut value = byte_string(&ctx, value)?;
        normalize_header_value_inplace(&ctx, &mut value)?;
        self.ensure_mutable(&ctx)?;
        if self.guard == HeadersGuard::RequestNoCors {
            let val = value.split(',').next().unwrap_or("").trim();
            if !is_cors_safelisted_request_header(&key, val) {
                return Ok(()); // silently ignore disallowed header
            }
            if self.headers.iter().any(|(k, _)| k == &key) {
                return Ok(()); // silently ignore same header
            }
            value = val.into();
        };

        self.append_value(key, value.into(), Some(name));
        Ok(())
    }

    pub fn get<'js>(&self, ctx: Ctx<'js>, key: String) -> Result<Value<'js>> {
        let key: ImmutableString = key.to_ascii_lowercase().into();
        if !is_http_header_name(&key) {
            return Err(Exception::throw_type(&ctx, "Invalid key"));
        }

        if key.as_ref() == HEADERS_KEY_SET_COOKIE {
            let result: Vec<&str> = self
                .headers
                .iter()
                .filter_map(|(k, v)| if k == &key { Some(v.as_ref()) } else { None })
                .collect();
            return if result.is_empty() {
                Null.into_js(&ctx)
            } else {
                result.join(", ").into_js(&ctx)
            };
        }
        self.headers
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_ref().into_js(&ctx))
            .unwrap_or_else(|| Null.into_js(&ctx))
    }

    pub fn get_set_cookie(&self) -> Vec<&str> {
        self.headers
            .iter()
            .filter_map(|(k, v)| {
                if k.as_ref() == HEADERS_KEY_SET_COOKIE {
                    Some(v.as_ref())
                } else {
                    None
                }
            })
            .collect()
    }

    pub fn has<'js>(&self, ctx: Ctx<'js>, key: String) -> Result<bool> {
        let key: ImmutableString = key.to_ascii_lowercase().into();
        if !is_http_header_name(&key) {
            return Err(Exception::throw_type(&ctx, "Invalid key"));
        }

        Ok(self.headers.iter().any(|(k, _)| k == &key))
    }

    pub fn set<'js>(&mut self, ctx: Ctx<'js>, name: String, value: Value<'js>) -> Result<()> {
        let key: ImmutableString = name.to_ascii_lowercase().into();
        if !is_http_header_name(&key) {
            return Err(Exception::throw_type(&ctx, "Invalid key"));
        }

        let mut value = byte_string(&ctx, value)?;
        normalize_header_value_inplace(&ctx, &mut value)?;
        self.ensure_mutable(&ctx)?;
        if self.guard == HeadersGuard::RequestNoCors {
            let val = value.split(',').next().unwrap_or("").trim();
            if !is_cors_safelisted_request_header(&key, val) {
                return Ok(()); // silently ignore disallowed header
            }
            value = val.into();
        }

        self.headers.retain(|(k, _)| k != &key);
        self.spelling.remove(&key);
        self.append_value(key, value.into(), Some(name));
        Ok(())
    }

    pub fn delete<'js>(&mut self, ctx: Ctx<'js>, key: String) -> Result<()> {
        let key: ImmutableString = key.to_ascii_lowercase().into();
        if !is_http_header_name(&key) {
            return Err(Exception::throw_type(&ctx, "Invalid key"));
        }

        self.ensure_mutable(&ctx)?;
        self.headers.retain(|(k, _)| k != &key);
        self.spelling.remove(&key);
        Ok(())
    }

    #[qjs(prop, configurable, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag() -> &'static str {
        stringify!(Headers)
    }
}

impl Headers {
    pub(crate) fn init_iteration<'js>(ctx: &Ctx<'js>) -> Result<()> {
        fn read<'js>(ctx: Ctx<'js>, this: Value<'js>, index: Opt<usize>) -> Result<Value<'js>> {
            let class = Class::<Headers>::from_value(&this)
                .map_err(|_| Exception::throw_type(&ctx, "Invalid Headers receiver"))?;
            if let Some(index) = index.0 {
                let headers = class.borrow();
                if let Some((key, value)) = headers.headers.get(index) {
                    return vec![key.as_ref(), value.as_ref()].into_js(&ctx);
                }
            }
            Ok(Value::new_undefined(ctx))
        }
        let install: Function = ctx.eval(include_str!("headers.js"))?;
        install.call((Class::<Headers>::prototype(ctx)?, Func::from(read)))
    }

    pub(crate) fn make_immutable(&mut self) {
        self.guard = HeadersGuard::Immutable;
    }

    fn ensure_mutable(&self, ctx: &Ctx<'_>) -> Result<()> {
        if self.guard == HeadersGuard::Immutable {
            return Err(Exception::throw_type(ctx, "Headers are immutable"));
        }
        Ok(())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.headers.iter().map(|(k, v)| (k.as_ref(), v.as_ref()))
    }

    fn append_value(&mut self, key: ImmutableString, value: ImmutableString, name: Option<String>) {
        // Iteration is live. Keep the list sorted by normalized name, with
        // stable insertion order for the separate Set-Cookie fields.
        let at = self.headers.partition_point(|(k, _)| k <= &key);
        if key.as_ref() != HEADERS_KEY_SET_COOKIE && at > 0 && self.headers[at - 1].0 == key {
            let old = &mut self.headers[at - 1].1;
            let sep = if key.as_ref() == HEADERS_KEY_COOKIE {
                "; "
            } else {
                ", "
            };
            *old = [old.as_ref(), sep, value.as_ref()].concat().into();
        } else {
            if let Some(name) = name.filter(|n| n != key.as_ref()) {
                self.spelling
                    .entry(key.clone())
                    .or_insert_with(|| name.into());
            }
            self.headers.insert(at, (key, value));
        }
    }

    pub fn from_http_headers(header_map: &HeaderMap, guard: HeadersGuard) -> Result<Self> {
        let mut result = Self {
            headers: Vec::with_capacity(header_map.len()),
            spelling: BTreeMap::new(),
            guard,
        };
        for (name, value) in header_map {
            let value: String = value.as_bytes().iter().copied().map(char::from).collect();
            result.append_value(name.as_str().into(), value.into(), None);
        }
        Ok(result)
    }

    pub fn from_pairs(pairs: Vec<(String, String)>, guard: HeadersGuard) -> Self {
        let mut result = Self {
            headers: Vec::with_capacity(pairs.len()),
            spelling: BTreeMap::new(),
            guard,
        };
        for (key, value) in pairs {
            result.append_value(key.to_ascii_lowercase().into(), value.into(), Some(key));
        }
        result
    }

    pub fn from_value<'js>(ctx: &Ctx<'js>, value: Value<'js>, guard: HeadersGuard) -> Result<Self> {
        let mut result = Self {
            headers: Vec::new(),
            spelling: BTreeMap::new(),
            guard,
        };
        if value.is_null() || value.is_undefined() {
            return Ok(result);
        }
        let Some(obj) = value.as_object() else {
            return Err(Exception::throw_type(ctx, "Invalid HeadersInit"));
        };
        let original = Class::<Headers>::from_object(obj);
        let iterator: Value = obj.get(Symbol::iterator(ctx.clone()))?;
        if !iterator.is_null() && !iterator.is_undefined() {
            let entries = sequence(ctx, value, iterator)?;
            for entry in entries.iter::<Value>() {
                let entry = entry?;
                let pair = entry
                    .as_object()
                    .ok_or_else(|| Exception::throw_type(ctx, "Expected a header pair"))?;
                let iterator = pair.get(Symbol::iterator(ctx.clone()))?;
                let pair = sequence(ctx, entry, iterator)?;
                if pair.len() != 2 {
                    return Err(Exception::throw_type(ctx, "Expected a header pair"));
                }
                let key = byte_string(ctx, pair.get(0)?)?;
                result.append(ctx.clone(), key, pair.get(1)?)?;
            }
        } else {
            lexe_utils::primordials::for_each_record_key(obj, |key| {
                let name = byte_string(ctx, key.clone())?;
                result.append(ctx.clone(), name, obj.get(key)?)
            })?;
        }
        if let Some(original) = original {
            for (name, case) in &original.borrow().spelling {
                if result.headers.iter().any(|(key, _)| key == name) {
                    result
                        .spelling
                        .entry(name.clone())
                        .or_insert_with(|| case.clone());
                }
            }
        }
        Ok(result)
    }

    pub(crate) fn apply_spelling<B>(
        &self,
        ctx: &Ctx<'_>,
        req: &mut hyper::Request<B>,
    ) -> Result<()> {
        for (name, spelling) in &self.spelling {
            if req.headers().contains_key(name.as_ref()) {
                hyper::ext::append_header_case(req.extensions_mut(), spelling)
                    .map_err(|_| Exception::throw_type(ctx, "Invalid header name"))?;
            }
        }
        Ok(())
    }
}

// The sequence overload already did GetMethod. Avoid a second observable
// Symbol.iterator lookup while still using the intrinsic iterator protocol.
fn sequence<'js>(ctx: &Ctx<'js>, receiver: Value<'js>, method: Value<'js>) -> Result<Array<'js>> {
    let method = method
        .into_function()
        .ok_or_else(|| Exception::throw_type(ctx, "Expected an iterable"))?;
    let iter: Value = method.call((This(receiver),))?;
    let holder = Object::new(ctx.clone())?;
    holder.set(
        Symbol::iterator(ctx.clone()),
        Func::from(move || iter.clone()),
    )?;
    let from = BasePrimordials::get(ctx)?.function_array_from.clone();
    from.call((holder,))
}

impl<'js> CustomInspect<'js> for Headers {
    fn custom_inspect(&self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        let obj = Object::new(ctx)?;
        for (k, v) in self.headers.iter() {
            obj.set(k.as_ref(), v.as_ref())?;
        }

        Ok(obj)
    }
}

fn byte_string<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<String> {
    let text = Coerced::<String>::from_js(ctx, value)?.0;
    if text.chars().any(|ch| ch as u32 > 255) {
        return Err(Exception::throw_type(
            ctx,
            "Cannot convert value to ByteString",
        ));
    }
    Ok(text)
}

// 3.2.6.  Field Value Components
// https://datatracker.ietf.org/doc/html/rfc7230#section-3.2.6
fn is_http_header_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }

    name.bytes().all(|b| {
        matches!(b,
            b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' |
            b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~' |
            b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z'
        )
    })
}

fn normalize_header_value_inplace(ctx: &Ctx<'_>, text: &mut String) -> Result<()> {
    // Fetch trims only the edges. Interior HTTP whitespace is significant,
    // and CR, LF and NUL must never be silently dropped or unfolded.
    let trimmed = text.trim_matches([' ', '\t', '\r', '\n']);
    if trimmed.contains(['\0', '\r', '\n']) {
        return Err(Exception::throw_type(ctx, "Invalid header value"));
    }
    if trimmed.len() != text.len() {
        *text = trimmed.to_owned();
    }
    Ok(())
}

// https://fetch.spec.whatwg.org/#cors-safelisted-request-header
pub fn is_cors_safelisted_request_header(key: &str, value: &str) -> bool {
    if value.len() > 128 {
        return false;
    }

    match key.to_ascii_lowercase().as_str() {
        "accept" => !contains_cors_unsafe_request_header_byte(value),
        "accept-language" | "content-language" => is_cors_safelisted_field_value(value),
        "content-type" => {
            if contains_cors_unsafe_request_header_byte(value) {
                return false;
            }
            let mime_type = value.split(';').next().unwrap_or("").trim();
            matches!(
                mime_type.to_ascii_lowercase().as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain" | ""
            )
        },
        _ => false,
    }
}

// https://fetch.spec.whatwg.org/#cors-unsafe-request-header-byte
pub fn contains_cors_unsafe_request_header_byte(value: &str) -> bool {
    for byte in value.bytes() {
        match byte {
            // Control characters except for HT (0x09)
            0x00..=0x08 | 0x0A..=0x1F => return true,

            // byte is 0x22 ("), 0x28 (left parenthesis), 0x29 (right parenthesis), 0x3A (:), 0x3C (<),
            // 0x3E (>), 0x3F (?), 0x40 (@), 0x5B ([), 0x5C (\), 0x5D (]), 0x7B ({), 0x7D (}), or 0x7F DEL.
            0x22 | 0x28 | 0x29 | 0x3A | 0x3C | 0x3E | 0x3F | 0x40 | 0x5B | 0x5C | 0x5D | 0x7B
            | 0x7F | 0x7D => return true,

            _ => {}, // Allowed byte
        }
    }
    false
}

pub fn is_cors_safelisted_field_value(value: &str) -> bool {
    value.bytes().all(|b| match b {
        0x30..=0x39 | // 0-9
        0x41..=0x5A | // A-Z
        0x61..=0x7A | // a-z
        0x20 | 0x2A | 0x2C | 0x2D | 0x2E | 0x3B | 0x3D => true, // allowed symbols
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use lexe_test::test_async_with;

    use super::*;

    #[tokio::test]
    async fn test_get_header() {
        test_async_with(|ctx| {
            crate::init(&ctx).unwrap();
            Box::pin(async move {
                let mut headers = Headers::new(ctx.clone(), Opt(None)).unwrap();
                headers
                    .set(
                        ctx.clone(),
                        "Content-Type".into(),
                        "application/json".into_js(&ctx).unwrap(),
                    )
                    .unwrap();

                let append_headers = [
                    ("set-cookie", "cookie1=value1"),
                    ("set-cookie", "cookie2=value2"),
                    ("Accept-Encoding", "deflate"),
                    ("Accept-Encoding", "gzip"),
                ];
                for (key, value) in append_headers {
                    headers
                        .append(ctx.clone(), key.into(), value.into_js(&ctx).unwrap())
                        .unwrap();
                }

                let get_headers = [
                    ("Content-Type", "application/json"),
                    ("set-cookie", "cookie1=value1, cookie2=value2"),
                    ("Accept-Encoding", "deflate, gzip"),
                ];
                for (key, expected) in get_headers {
                    assert_eq!(
                        headers
                            .get(ctx.clone(), key.into())
                            .unwrap()
                            .as_string()
                            .unwrap()
                            .to_string()
                            .unwrap(),
                        expected
                    );
                }
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_normalize_header_value_inplace() {
        test_async_with(|ctx| {
            crate::init(&ctx).unwrap();
            Box::pin(async move {
                // https://github.com/web-platform-tests/wpt/blob/master/fetch/api/headers/headers-normalize.any.js
                let expectations = [
                    (" space ", "space"),
                    ("\ttab\t", "tab"),
                    (" spaceAndTab\t", "spaceAndTab"),
                    ("\r\n newLine", "newLine"),
                    ("newLine\r\n ", "newLine"),
                    ("\r\n\tnewLine", "newLine"),
                    ("\t\u{000C}\tnewLine\n", "\u{000C}\tnewLine"), //  \f = \u{000C}
                    ("newLine\u{00A0}", "newLine\u{00A0}"),   // \u{00A0} = NBSP
                ];
                for (input, expected) in expectations {
                    let mut value = input.to_string();
                    super::normalize_header_value_inplace(&ctx, &mut value).unwrap();
                    assert_eq!(
                        value,
                        expected,
                        "normalize_header_value_inplace failed: input = {:?}, expected = {:?}, got = {:?}",
                        input,
                        expected,
                        value
                    );
                }
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_headers_iterators() {
        test_async_with(|ctx| {
            crate::init(&ctx).unwrap();
            Box::pin(async move {
                let result: bool = ctx
                    .eval(
                        r#"
                        const h = new Headers([['x-first', '1'], ['x-second', '2']]);
                        const iter = h.keys()[Symbol.iterator]();
                        iter.next().value === 'x-first' &&
                        iter.next().value === 'x-second' &&
                        iter.next().done === true
                        "#,
                    )
                    .unwrap();
                assert!(result, "keys() iterator failed");

                let result: bool = ctx
                    .eval(
                        r#"
                        const h2 = new Headers([['x-first', '1'], ['x-second', '2']]);
                        const iter2 = h2.values()[Symbol.iterator]();
                        iter2.next().value === '1' &&
                        iter2.next().value === '2' &&
                        iter2.next().done === true
                        "#,
                    )
                    .unwrap();
                assert!(result, "values() iterator failed");
            })
        })
        .await;
    }
}
