// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_utils::{error::invalid_arg, string::usv_string};
use rquickjs::{
    function::{Opt, This},
    qjs, Ctx, Object, Result, TypedArray, Value,
};

#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
#[rquickjs::class]
pub struct TextEncoder {}

impl Default for TextEncoder {
    fn default() -> Self {
        Self::new()
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl TextEncoder {
    #[qjs(constructor)]
    pub fn new() -> Self {
        Self {}
    }

    #[qjs(get, configurable, enumerable)]
    fn encoding<'js>(ctx: Ctx<'js>, this: This<Value<'js>>) -> Result<&'static str> {
        super::text_receiver::<Self>(&ctx, &this.0)?;
        Ok("utf-8")
    }

    pub fn encode<'js>(
        this: This<Value<'js>>,
        ctx: Ctx<'js>,
        string: Opt<Value<'js>>,
    ) -> Result<Value<'js>> {
        super::text_receiver::<Self>(&ctx, &this.0)?;
        let text = match string.0 {
            Some(v) if !v.is_undefined() => usv_string(&ctx, &v)?,
            _ => String::new(),
        };
        Ok(TypedArray::<u8>::new(ctx, text.into_bytes())?.into_value())
    }

    pub fn encode_into<'js>(
        this: This<Value<'js>>,
        ctx: Ctx<'js>,
        src: Value<'js>,
        dst: Value<'js>,
    ) -> Result<Object<'js>> {
        super::text_receiver::<Self>(&ctx, &this.0)?;
        if !src.is_string() {
            return Err(invalid_arg(&ctx, "src", "string", Some(&src)));
        }
        let text = usv_string(&ctx, &src)?;
        let view = TypedArray::<u8>::from_value(dst.clone())
            .map_err(|_| invalid_arg(&ctx, "dest", "Uint8Array", Some(&dst)))?;
        let mut data = std::ptr::null_mut();
        let mut len = 0;
        // Use the live view's native offset and length. Never call JS between
        // obtaining the pointer and copying the (whole scalar) UTF-8 prefix.
        let mut written = 0;
        unsafe {
            if qjs::JS_GetBufferRange(view.as_value().as_raw(), &mut data, &mut len) {
                written = len.min(text.len());
                while !text.is_char_boundary(written) {
                    written -= 1;
                }
                if written != 0 {
                    std::ptr::copy_nonoverlapping(text.as_ptr(), data, written);
                }
            }
        }
        let obj = Object::new(ctx)?;
        obj.set("read", text[..written].encode_utf16().count())?;
        obj.set("written", written)?;
        Ok(obj)
    }
}
