// SPDX-License-Identifier: Apache-2.0

use http::{HeaderMap, HeaderValue};
use rquickjs::{Array, Ctx, Object, Result, Symbol};

pub fn list_bytes(map: &HeaderMap) -> usize {
    map.iter()
        .map(|(name, value)| name.as_str().len() + value.as_bytes().len())
        .sum()
}

// Two possible HPACK table-size updates, optional priority fields, and
// two variable-length integers per field for name and value lengths.
pub fn block_bound(count: usize, bytes: usize) -> usize {
    12 + 5 + 12 * count + bytes
}

pub const RAW: &str = "lexe.http2.raw";
const SENSITIVE: &str = "nodejs.http2.sensitiveHeaders";

pub fn strict(session: &Object<'_>) -> Result<bool> {
    session.get(Symbol::new_global(
        session.ctx().clone(),
        "lexe.http2.strict",
    )?)
}

pub fn sensitivity(headers: &Object<'_>) -> Result<Vec<String>> {
    Ok(headers
        .get::<_, Option<Vec<String>>>(Symbol::new_global(headers.ctx().clone(), SENSITIVE)?)?
        .unwrap_or_default())
}

pub fn field_order(headers: &Object<'_>) -> Result<Option<h2::ext::FieldOrder>> {
    let names = headers.get::<_, Option<Vec<String>>>(Symbol::new_global(
        headers.ctx().clone(),
        "lexe.http2.order",
    )?)?;
    let Some(mut names) = names else {
        return Ok(None);
    };
    if headers.contains_key("date")? && !names.iter().any(|key| key == "date") {
        names.push("date".into());
    }
    Ok(names
        .into_iter()
        .map(|name| http::HeaderName::from_bytes(name.as_bytes()).ok())
        .collect::<Option<Vec<_>>>()
        .map(h2::ext::FieldOrder::new))
}

pub fn copy_sensitivity<'js>(from: &Object<'js>, to: &Object<'js>) -> Result<()> {
    let order = Symbol::new_global(from.ctx().clone(), "lexe.http2.order")?;
    if let Some(keys) = from.get::<_, Option<Array>>(order.clone())? {
        to.set(order, keys)?;
    }
    let symbol = Symbol::new_global(from.ctx().clone(), SENSITIVE)?;
    if let Some(keys) = from.get::<_, Option<Array>>(symbol.clone())? {
        to.set(symbol, keys)?;
    }
    Ok(())
}

pub fn wire_value(name: &str, value: &str, never: &[String]) -> Option<HeaderValue> {
    let mut field = if value.is_ascii() {
        HeaderValue::from_str(value).ok()?
    } else {
        let data = value
            .chars()
            .map(|ch| u8::try_from(ch as u32))
            .collect::<std::result::Result<Vec<_>, _>>()
            .ok()?;
        HeaderValue::from_bytes(&data).ok()?
    };
    // Match the HTTP/2 client's default non-indexing policy, plus the
    // fields explicitly marked by the application.
    field.set_sensitive(
        name == "authorization"
            || (name == "cookie" && field.as_bytes().len() < 20)
            || never.iter().any(|key| key == name),
    );
    Some(field)
}

/// Keep duplicate fields separate in the raw list. Build the public header
/// object from the same bytes so filtering and character conversion agree.
pub fn decode<'js>(
    ctx: &Ctx<'js>,
    map: &HeaderMap,
    strict: bool,
    mut raw: Vec<String>,
    order: Option<&h2::ext::FieldOrder>,
) -> Result<(Object<'js>, Vec<String>)> {
    let obj = Object::new(ctx.clone())?;
    obj.set_prototype(None)?;
    let ordered = order.and_then(|order| order.ordered(map));
    let valid = |value: &HeaderValue| {
        let bytes = value.as_bytes();
        !strict
            || (!matches!(bytes.first(), Some(b' ' | b'\t'))
                && !matches!(bytes.last(), Some(b' ' | b'\t')))
    };
    let mut sensitive = Vec::new();
    for name in map.keys() {
        let key = name.as_str();
        let mut combined = String::new();
        let mut count = 0;
        let cookies = if key == "set-cookie" {
            Some(Array::new(ctx.clone())?)
        } else {
            None
        };
        for value in map.get_all(name) {
            let bytes = value.as_bytes();
            if !valid(value) {
                continue;
            }
            let text: String = bytes.iter().copied().map(char::from).collect();
            if value.is_sensitive() {
                sensitive.push(key);
            }
            if let Some(array) = &cookies {
                array.set(count, text.as_str())?;
            } else {
                if count > 0 {
                    combined.push_str(if key == "cookie" { "; " } else { ", " });
                }
                combined.push_str(&text);
            }
            if ordered.is_none() {
                raw.push(key.to_owned());
                raw.push(text);
            }
            count += 1;
        }
        if count > 0 {
            if let Some(array) = cookies {
                obj.set(key, array)?;
            } else {
                obj.set(key, combined)?;
            }
        }
    }
    if let Some(fields) = ordered {
        for (name, value) in fields {
            if valid(value) {
                raw.push(name.as_str().to_owned());
                raw.push(value.as_bytes().iter().copied().map(char::from).collect());
            }
        }
    }
    obj.set(Symbol::new_global(ctx.clone(), SENSITIVE)?, sensitive)?;
    Ok((obj, raw))
}

pub fn response<'js>(
    ctx: &Ctx<'js>,
    status: u16,
    map: &HeaderMap,
    strict: bool,
    order: Option<&h2::ext::FieldOrder>,
) -> Result<(Object<'js>, Vec<String>)> {
    let (obj, raw) = decode(
        ctx,
        map,
        strict,
        vec![":status".to_owned(), status.to_string()],
        order,
    )?;
    obj.set(":status", status)?;
    Ok((obj, raw))
}
