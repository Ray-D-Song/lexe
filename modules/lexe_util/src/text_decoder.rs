// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_encoding::{Encoder, IncrementalDecoder};
use lexe_utils::{
    error::{invalid_arg, with_code},
    string::usv_string,
};
use rquickjs::{
    function::{Opt, This},
    qjs, Coerced, Ctx, Exception, IntoJs, Result, Value,
};

#[rquickjs::class]
#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
pub struct TextDecoder {
    #[qjs(skip_trace)]
    encoder: Encoder,
    fatal: bool,
    ignore_bom: bool,
    #[qjs(skip_trace)]
    decoder: IncrementalDecoder,
    do_not_flush: bool,
    fast_latin1: bool,
}

pub fn get_encoding_from_label<'js>(ctx: Ctx<'js>, label: String) -> Result<Value<'js>> {
    match Encoder::from_label(&label) {
        Some(encoder) => encoder.as_label().into_js(&ctx),
        None => Ok(Value::new_undefined(ctx)),
    }
}

pub(super) fn inspect_handle<'js>(ctx: Ctx<'js>, value: Value<'js>) -> Result<Value<'js>> {
    let decoder = super::text_receiver::<TextDecoder>(&ctx, &value)?;
    let label = decoder.try_borrow()?.decoder.converter_label();
    match label {
        Some(label) => label.into_js(&ctx),
        None => Ok(Value::new_undefined(ctx)),
    }
}

#[rquickjs::methods]
impl<'js> TextDecoder {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'js>, label: Opt<Value<'js>>, options: Opt<Value<'js>>) -> Result<Self> {
        let options = options
            .0
            .as_ref()
            .filter(|v| !v.is_undefined() && !v.is_null());
        if options.is_some_and(|v| !v.is_object()) {
            return Err(invalid_arg(&ctx, "options", "object", options));
        }

        let label = match label.0 {
            Some(v) if !v.is_undefined() => usv_string(&ctx, &v)?,
            _ => "utf-8".to_owned(),
        };
        let encoder = match Encoder::from_label(&label) {
            Some(encoder) if !matches!(encoder.as_label(), "replacement" | "x-user-defined") => {
                encoder
            },
            unsupported => {
                let label = unsupported
                    .as_ref()
                    .map_or(label.as_str(), Encoder::as_label);
                let err = Exception::throw_range(
                    &ctx,
                    &format!("The \"{label}\" encoding is not supported"),
                );
                return Err(with_code(&ctx, err, "ERR_ENCODING_NOT_SUPPORTED"));
            },
        };

        let (fatal, ignore_bom) = if let Some(opts) = options.and_then(Value::as_object) {
            (
                opts.get::<_, Coerced<bool>>("fatal")?.0,
                opts.get::<_, Coerced<bool>>("ignoreBOM")?.0,
            )
        } else {
            (false, false)
        };

        Ok(TextDecoder {
            fast_latin1: encoder == Encoder::Windows1252,
            encoder,
            fatal,
            ignore_bom,
            decoder: IncrementalDecoder::new(),
            do_not_flush: false,
        })
    }

    #[qjs(get, configurable, enumerable)]
    fn encoding(ctx: Ctx<'js>, this: This<Value<'js>>) -> Result<String> {
        let decoder = super::text_receiver::<Self>(&ctx, &this.0)?;
        let label = decoder.try_borrow()?.encoder.as_label().to_owned();
        Ok(label)
    }

    #[qjs(get, configurable, enumerable)]
    fn fatal(ctx: Ctx<'js>, this: This<Value<'js>>) -> Result<bool> {
        let decoder = super::text_receiver::<Self>(&ctx, &this.0)?;
        let value = decoder.try_borrow()?.fatal;
        Ok(value)
    }

    #[qjs(get, rename = "ignoreBOM", configurable, enumerable)]
    fn ignore_bom(ctx: Ctx<'js>, this: This<Value<'js>>) -> Result<bool> {
        let decoder = super::text_receiver::<Self>(&ctx, &this.0)?;
        let value = decoder.try_borrow()?.ignore_bom;
        Ok(value)
    }

    pub fn decode(
        this: This<Value<'js>>,
        ctx: Ctx<'js>,
        input: Opt<Value<'js>>,
        options: Opt<Value<'js>>,
    ) -> Result<String> {
        // Validate the receiver first. An options getter can inspect the
        // decoder or run another decode before this operation starts.
        let decoder = super::text_receiver::<Self>(&ctx, &this.0)?;
        let stream = match options.0.as_ref().and_then(Value::as_object) {
            Some(opts) => opts.get::<_, Coerced<bool>>("stream")?.0,
            None => false,
        };
        // An options getter can transfer or resize the source. Snapshot only
        // after conversion and keep the JS value rooted while reading it.
        let bytes = match input.0.as_ref().filter(|v| !v.is_undefined()) {
            None => &[][..],
            Some(v) => unsafe {
                let raw = v.as_raw();
                let mut data = std::ptr::null_mut();
                let mut len = 0;
                if qjs::JS_GetBufferRange(raw, &mut data, &mut len) {
                    if len == 0 {
                        &[][..]
                    } else {
                        std::slice::from_raw_parts(data, len)
                    }
                } else if qjs::JS_IsArrayBuffer(raw)
                    || qjs::JS_IsDataView(raw)
                    || qjs::JS_GetTypedArrayType(raw) >= 0
                {
                    &[][..]
                } else {
                    return Err(invalid_arg(
                        &ctx,
                        "input",
                        "ArrayBuffer or ArrayBufferView",
                        Some(v),
                    ));
                }
            },
        };

        let mut decoder = decoder.try_borrow_mut()?;
        decoder.decode_bytes(ctx, bytes, stream)
    }
}

impl TextDecoder {
    fn decode_bytes(&mut self, ctx: Ctx<'_>, bytes: &[u8], stream: bool) -> Result<String> {
        // Node 24 uses byte-to-code-point Latin-1 until streaming selects
        // the stateful Windows-1252 decoder for this instance.
        self.fast_latin1 &= !stream;
        if self.fast_latin1 {
            return Ok(bytes.iter().map(|&b| char::from(b)).collect());
        }

        let lossy = !self.fatal;
        let continuing = self.do_not_flush;
        self.do_not_flush = stream;
        if !continuing {
            self.decoder.reset();
        }
        let decoded = self
            .decoder
            .decode_chunk(
                &self.encoder,
                bytes,
                lossy,
                stream || continuing,
                self.ignore_bom,
            )
            .and_then(|mut text| {
                if continuing && !stream {
                    text.push_str(&self.decoder.flush(&self.encoder, lossy, self.ignore_bom)?);
                }
                Ok(text)
            });
        decoded.map_err(|_| {
            self.decoder.reset();
            self.do_not_flush = false;
            let message = format!(
                "The encoded data was not valid for encoding {}",
                self.encoder.as_label()
            );
            with_code(
                &ctx,
                Exception::throw_type(&ctx, &message),
                "ERR_ENCODING_INVALID_ENCODED_DATA",
            )
        })
    }
}
