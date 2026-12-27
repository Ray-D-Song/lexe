use std::{mem::MaybeUninit, slice};

use lexe_encoding::{DecodedText, NodeEncoding};
use lexe_utils::primordials::{BasePrimordials, Primordial};
use rquickjs::{qjs, Coerced, Ctx, Error, Object, Result, Type, Value};

/// Reads a JS string as UTF-16 code units, keeping lone surrogates intact
/// (`rquickjs::String::to_string` fails on them).
pub fn string_units(js: &rquickjs::String<'_>) -> Result<Vec<u16>> {
    let ctx = js.ctx();
    let mut len = MaybeUninit::uninit();
    let ptr = unsafe {
        qjs::JS_ToCStringLen2(ctx.as_raw().as_ptr(), len.as_mut_ptr(), js.as_raw(), true)
    };
    if ptr.is_null() {
        return Err(Error::Unknown);
    }
    let len = unsafe { len.assume_init() } as usize;
    let bytes: &[u8] = unsafe { slice::from_raw_parts(ptr as *const u8, len) };
    let units = cesu8_to_units(bytes);
    unsafe { qjs::JS_FreeCString(ctx.as_raw().as_ptr(), ptr) };
    Ok(units)
}

/// Convert text passed to Node byte-oriented methods. Typed-array input
/// bypasses this conversion, even if an encoding argument was supplied.
pub fn encode_string(text: &rquickjs::String<'_>, label: Option<&str>) -> Result<Vec<u8>> {
    let enc = match label {
        Some(label) if !label.is_empty() => {
            NodeEncoding::parse(label).ok_or_else(|| unknown_encoding(text.ctx(), label))?
        },
        _ => NodeEncoding::Utf8,
    };
    if enc == NodeEncoding::Utf8 {
        if let Ok(s) = text.to_string() {
            return Ok(s.into_bytes());
        }
    }
    Ok(enc.encode_units(&string_units(text)?))
}

fn cesu8_to_units(bytes: &[u8]) -> Vec<u16> {
    if bytes.is_ascii() {
        return bytes.iter().map(|&b| b as u16).collect();
    }
    let mut units = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        let get = |n: usize| bytes.get(i + n).map_or(0, |b| (b & 0x3f) as u32);
        match b0 {
            0x00..=0x7f => {
                units.push(b0 as u16);
                i += 1;
            },
            0xc0..=0xdf => {
                units.push((((b0 & 0x1f) as u32) << 6 | get(1)) as u16);
                i += 2;
            },
            0xe0..=0xef => {
                units.push((((b0 & 0x0f) as u32) << 12 | get(1) << 6 | get(2)) as u16);
                i += 3;
            },
            _ => {
                let cp = ((b0 & 0x07) as u32) << 18 | get(1) << 12 | get(2) << 6 | get(3);
                let cp = cp - 0x10000;
                units.push(0xd800 | (cp >> 10) as u16);
                units.push(0xdc00 | (cp & 0x3ff) as u16);
                i += 4;
            },
        }
    }
    units
}

pub fn units_to_js<'js>(ctx: &Ctx<'js>, units: &[u16]) -> Result<Value<'js>> {
    let raw =
        unsafe { qjs::JS_NewStringUTF16(ctx.as_raw().as_ptr(), units.as_ptr(), units.len() as _) };
    let value = unsafe { Value::from_raw(ctx.clone(), raw) };
    if value.is_exception() {
        return Err(Error::Exception);
    }
    Ok(value)
}

pub fn decode_to_js<'js>(
    ctx: &Ctx<'js>,
    encoding: NodeEncoding,
    bytes: &[u8],
) -> Result<Value<'js>> {
    let max = super::MAX_STRING_LENGTH as usize;
    let too_long = || {
        let message = format!("Cannot create a string longer than 0x{max:x} characters");
        let primordials = BasePrimordials::get(ctx).expect("primordials");
        let err: Object = primordials
            .constructor_error
            .construct((message,))
            .expect("error");
        err.set("code", "ERR_STRING_TOO_LONG").expect("code");
        ctx.throw(err.into_value())
    };
    if matches!(encoding, NodeEncoding::Utf8) {
        // Valid UTF-8 can be passed directly to QuickJS. In the usual case
        // byte length already gives a cheap upper bound on the unit count.
        let s = String::from_utf8_lossy(bytes);
        if s.len() > max && (s.is_ascii() || s.encode_utf16().take(max + 1).count() > max) {
            return Err(too_long());
        }
        return rquickjs::String::from_str(ctx.clone(), &s).map(|s| s.into_value());
    }
    let len = bytes.len();
    let units = match encoding {
        NodeEncoding::Hex => len.saturating_mul(2),
        NodeEncoding::Base64 => len.div_ceil(3).saturating_mul(4),
        NodeEncoding::Base64Url => (len / 3) * 4 + [0, 2, 3][len % 3],
        NodeEncoding::Utf16le => len / 2,
        _ => len,
    };
    if units > max {
        return Err(too_long());
    }
    let text = encoding.decode_bytes(bytes);
    match text {
        DecodedText::Str(s) => rquickjs::String::from_str(ctx.clone(), &s).map(|s| s.into_value()),
        DecodedText::Units(u) => units_to_js(ctx, &u),
    }
}

pub(crate) fn throw_coded(ctx: &Ctx<'_>, range: bool, code: &str, message: String) -> Error {
    let primordials = BasePrimordials::get(ctx).expect("primordials");
    let constructor = if range {
        &primordials.constructor_range_error
    } else {
        &primordials.constructor_type_error
    };
    let err: Object = constructor.construct((message,)).expect("error");
    err.set("code", code).expect("code");
    ctx.throw(err.into_value())
}

pub(crate) fn unknown_encoding(ctx: &Ctx<'_>, label: &str) -> Error {
    throw_coded(
        ctx,
        false,
        "ERR_UNKNOWN_ENCODING",
        format!("Unknown encoding: {label}"),
    )
}

/// `getEncodingOps` of lib/buffer.js: the value is stringified, then looked up.
pub(crate) fn resolve_encoding(ctx: &Ctx<'_>, value: &Value<'_>) -> Result<NodeEncoding> {
    let label = match value.as_string() {
        Some(s) => s.to_string()?,
        None => value
            .get::<Coerced<String>>()
            .map(|c| c.0)
            .unwrap_or_default(),
    };
    NodeEncoding::parse(&label).ok_or_else(|| unknown_encoding(ctx, &label))
}

pub(crate) fn is_falsy(value: &Value<'_>) -> bool {
    match value.type_of() {
        Type::Undefined | Type::Null | Type::Uninitialized => true,
        Type::Bool => value.as_bool() == Some(false),
        Type::Int => value.as_int() == Some(0),
        Type::Float => value.as_float().is_some_and(|f| f == 0.0 || f.is_nan()),
        Type::String => value
            .as_string()
            .is_some_and(|s| s.to_string().is_ok_and(|s| s.is_empty())),
        _ => false,
    }
}

fn numeric_separators(value: f64) -> String {
    let digits = format!("{}", value.abs() as u64);
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push('_');
        }
        out.push(c);
    }
    if value < 0.0 {
        out.insert(0, '-');
    }
    out
}

fn describe_received(value: &Value<'_>) -> String {
    match value.type_of() {
        Type::Undefined => "undefined".into(),
        Type::Null => "null".into(),
        Type::Bool => format!("type boolean ({})", value.as_bool().unwrap_or(false)),
        Type::Object | Type::Array => "an instance of Object".into(),
        Type::Function | Type::Constructor => "function".into(),
        Type::Symbol => "type symbol".into(),
        _ => "type unknown".into(),
    }
}

/// `validateOffset` of lib/buffer.js (integer between `min` and `max`).
pub(crate) fn validate_offset(
    ctx: &Ctx<'_>,
    value: &Value<'_>,
    name: &str,
    min: f64,
    max: f64,
) -> Result<f64> {
    let Some(n) = value.as_number() else {
        return Err(throw_coded(
            ctx,
            false,
            "ERR_INVALID_ARG_TYPE",
            format!(
                "The \"{name}\" argument must be of type number. Received {}",
                describe_received(value)
            ),
        ));
    };
    let received = if n.fract() == 0.0 && n.abs() > 4_294_967_296.0 {
        numeric_separators(n)
    } else if n.is_finite() && n.fract() == 0.0 {
        format!("{}", n as i64)
    } else if n.is_nan() {
        "NaN".to_string()
    } else if n.is_infinite() {
        if n > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
    } else {
        format!("{n}")
    };
    if !n.is_finite() || n.fract() != 0.0 {
        return Err(throw_coded(
            ctx,
            true,
            "ERR_OUT_OF_RANGE",
            format!("The value of \"{name}\" is out of range. It must be an integer. Received {received}"),
        ));
    }
    if n < min || n > max {
        return Err(throw_coded(
            ctx,
            true,
            "ERR_OUT_OF_RANGE",
            format!(
                "The value of \"{name}\" is out of range. It must be >= {min} && <= {max}. Received {received}"
            ),
        ));
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cesu8_decoding_keeps_lone_surrogates() {
        // "a", U+00E9, U+20AC, lone high surrogate D800, then a pair as two 3-byte units
        let bytes = [
            0x61, 0xc3, 0xa9, 0xe2, 0x82, 0xac, 0xed, 0xa0, 0x80, 0xed, 0xa0, 0xbd, 0xed, 0xb8,
            0x80,
        ];
        assert_eq!(
            cesu8_to_units(&bytes),
            [0x61, 0xe9, 0x20ac, 0xd800, 0xd83d, 0xde00]
        );
    }

    #[test]
    fn numeric_separators_match_node() {
        assert_eq!(numeric_separators(4_294_967_297.0), "4_294_967_297");
        assert_eq!(numeric_separators(-12_345_678_901.0), "-12_345_678_901");
    }
}
