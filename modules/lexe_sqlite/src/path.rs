use lexe_url::url_class::URL;
use rquickjs::{Class, Ctx, Object, Result, TypedArray, Value};

use crate::error::throw_type_error_code;

pub fn parse_path<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Vec<u8>> {
    let invalid = || {
        throw_type_error_code(
            ctx,
            "ERR_INVALID_ARG_TYPE",
            "The \"path\" argument must be a string, Uint8Array, or URL without null bytes.",
        )
    };
    let bytes = if let Some(s) = value.as_string() {
        s.to_string()?.into_bytes()
    } else if let Ok(url) = Class::<URL>::from_value(&value) {
        if url.borrow().protocol() != "file:" {
            return Err(throw_type_error_code(
                ctx,
                "ERR_INVALID_URL_SCHEME",
                "The URL must be of scheme file:",
            ));
        }
        // Use the same decoding and path checks as node:url. In particular,
        // validate NUL bytes after decoding percent escapes.
        let decoded = lexe_url::file_url_to_path(
            ctx.clone(),
            rquickjs::function::Opt(Some(value)),
            rquickjs::function::Opt(None),
        )?;
        if decoded.contains('\0') {
            return Err(invalid());
        }
        // sqlite3_open_v2 receives SQLITE_OPEN_URI. Preserve SQLite URI
        // options (notably mode=ro) and keep encoded '?' and '#' literal.
        url.borrow().href().into_bytes()
    } else if let Ok(view) = TypedArray::<u8>::from_value(value) {
        view.as_bytes().ok_or_else(invalid)?.to_vec()
    } else {
        return Err(invalid());
    };
    if bytes.contains(&0) {
        return Err(invalid());
    }
    Ok(bytes)
}

pub fn js_type_name(value: &Value<'_>) -> String {
    if value.is_undefined() {
        "undefined".into()
    } else if value.is_null() {
        "null".into()
    } else if value.is_bool() {
        "boolean".into()
    } else if value.is_number() {
        "number".into()
    } else if value.is_string() {
        "string".into()
    } else if value.is_function() {
        "function".into()
    } else if value.is_object() {
        "object".into()
    } else if value.is_symbol() {
        "symbol".into()
    } else if value.is_big_int() {
        "bigint".into()
    } else {
        "unknown".into()
    }
}

pub fn null_prototype_object<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set_prototype(None)?;
    Ok(obj)
}

pub fn copy_buffer_to_uint8array<'js>(ctx: &Ctx<'js>, data: &[u8]) -> Result<TypedArray<'js, u8>> {
    TypedArray::new_copy(ctx.clone(), data)
}
