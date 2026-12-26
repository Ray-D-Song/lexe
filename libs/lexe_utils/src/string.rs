use rquickjs::{Coerced, Result, Value};

#[inline]
pub fn get_string(value: &Value<'_>) -> Result<Option<String>> {
    if let Some(val) = value.as_string() {
        let string = val.to_string()?;
        return Ok(Some(string));
    }
    Ok(None)
}

pub fn get_coerced_string(value: &Value<'_>) -> Option<String> {
    if let Ok(val) = value.get::<Coerced<String>>() {
        return Some(val.0);
    };
    None
}

/// Web IDL USVString. Preserve valid surrogate pairs and replace each unpaired
/// UTF-16 code unit with one U+FFFD, even when the input is a JS object.
pub struct UsvString(pub String);

impl std::ops::Deref for UsvString {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl UsvString {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'js> rquickjs::FromJs<'js> for UsvString {
    fn from_js(ctx: &rquickjs::Ctx<'js>, value: Value<'js>) -> Result<Self> {
        usv_string(ctx, &value).map(Self)
    }
}

pub fn usv_string<'js>(ctx: &rquickjs::Ctx<'js>, value: &Value<'js>) -> Result<String> {
    use rquickjs::{qjs, FromJs};

    if value.is_symbol() {
        return Err(rquickjs::Exception::throw_type(
            ctx,
            "Cannot convert a Symbol value to a string",
        ));
    }
    let js = Coerced::<rquickjs::String>::from_js(ctx, value.clone())?.0;
    match js.to_string() {
        Ok(text) => Ok(text),
        Err(rquickjs::Error::Utf8(_)) => {
            let mut len = 0;
            // SAFETY: QuickJS owns the returned reference until FreeCStringUTF16.
            // Convert the rooted string, never invoke user conversion a second time.
            unsafe {
                let raw = ctx.as_raw().as_ptr();
                let ptr = qjs::JS_ToCStringLenUTF16(raw, &mut len, js.as_raw());
                if ptr.is_null() {
                    return Err(rquickjs::Error::Exception);
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len as usize));
                qjs::JS_FreeCStringUTF16(raw, ptr);
                Ok(s)
            }
        },
        Err(err) => Err(err),
    }
}

/// URL schemes are ASCII. A byte index can split the first non-ASCII path segment.
pub fn is_data_url(text: &str) -> bool {
    text.as_bytes()
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"data:"))
}
