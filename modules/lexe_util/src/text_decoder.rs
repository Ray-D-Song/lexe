// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_encoding::{Encoder, IncrementalDecoder};
use lexe_utils::{
    error::{invalid_arg, with_code},
    object::ObjectExt,
    string::usv_string,
};
use rquickjs::{function::Opt, qjs, Ctx, Exception, Object, Result, Value};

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

#[rquickjs::methods]
impl<'js> TextDecoder {
    #[qjs(constructor)]
    pub fn new(
        ctx: Ctx<'js>,
        label: Opt<Value<'js>>,
        options: Opt<Option<Object<'js>>>,
    ) -> Result<Self> {
        let mut fatal = false;
        let mut ignore_bom = false;

        let label = match label.0 {
            Some(v) if !v.is_undefined() => usv_string(&ctx, &v)?,
            _ => "utf-8".to_owned(),
        };
        let encoder = Encoder::from_str(&label)
            .ok()
            .filter(|e| {
                !matches!(
                    e.as_label(),
                    "replacement" | "x-user-defined" | "hex" | "base64"
                )
            })
            .ok_or_else(|| {
                let err = Exception::throw_range(
                    &ctx,
                    &format!("The \"{label}\" encoding is not supported"),
                );
                with_code(&ctx, err, "ERR_ENCODING_NOT_SUPPORTED")
            })?;

        if let Some(options) = options.0.flatten() {
            if let Some(opt) = options.get_optional("fatal")? {
                fatal = opt;
            }
            if let Some(opt) = options.get_optional("ignoreBOM")? {
                ignore_bom = opt;
            }
        }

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
    fn encoding(&self) -> &str {
        self.encoder.as_label()
    }

    #[qjs(get, configurable, enumerable)]
    fn fatal(&self) -> bool {
        self.fatal
    }

    #[qjs(get, rename = "ignoreBOM", configurable, enumerable)]
    fn ignore_bom(&self) -> bool {
        self.ignore_bom
    }

    pub fn decode(
        &mut self,
        ctx: Ctx<'js>,
        input: Opt<Value<'js>>,
        options: Opt<Option<Object<'js>>>,
    ) -> Result<String> {
        let stream = match options.0.flatten() {
            Some(opts) => opts.get_optional::<_, bool>("stream")?.unwrap_or(false),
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
                self.encoding()
            );
            with_code(
                &ctx,
                Exception::throw_type(&ctx, &message),
                "ERR_ENCODING_INVALID_ENCODED_DATA",
            )
        })
    }
}
