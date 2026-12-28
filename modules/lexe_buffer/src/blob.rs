// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::ops::RangeInclusive;

use lexe_utils::{
    bytes::ObjectBytes,
    primordials::{BasePrimordials, Primordial},
};
use rquickjs::{
    atom::PredefinedAtom, class::Trace, function::Opt, qjs, Array, ArrayBuffer, Class, Ctx,
    Exception, Function, Result, Symbol, TypedArray, Value,
};

use super::{blob_data::BlobData, file::File};
pub(crate) use lexe_utils::string::usv_string as usv_string_from_js;
use rquickjs::prelude::Async;

static CONSTRUCT_ERROR: &str =
    "Failed to construct 'Blob': The provided value cannot be converted to a sequence.";

static BLOB_STREAM_FACTORY_JS: &str = r#"(function (size, read, limit) {
  let offset = 0;
  return new ReadableStream({
    type: "bytes",
    async pull(controller) {
      const req = controller.byobRequest;
      const view = req?.view;
      const count = Math.min(limit, view ? view.byteLength : size, size - offset);
      // Even an empty file must be checked for modification on first pull.
      const bytes = await read(offset, count);
      if (!bytes.length) {
        controller.close();
        if (req) req.respond(0);
        return;
      }
      offset += bytes.length;
      if (view) {
        new Uint8Array(view.buffer, view.byteOffset, view.byteLength).set(bytes);
        req.respond(bytes.length);
      } else {
        controller.enqueue(bytes);
      }
      if (offset >= size) controller.close();
    }
  });
})"#;

#[derive(Clone, Copy)]
pub(crate) enum EndingType {
    Native,
    Transparent,
}

#[cfg(windows)]
const LINE_ENDING: &[u8] = b"\r\n";
#[cfg(not(windows))]
const LINE_ENDING: &[u8] = b"\n";

#[rquickjs::class]
#[derive(Trace, Clone, rquickjs::JsLifetime)]
pub struct Blob {
    #[qjs(skip_trace)]
    data: BlobData,
    mime_type: String,
}

/// Convert a JS value using WebIDL `[Clamp] long long`.
fn js_to_clamped_i64<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<i64> {
    let mut num = 0.0_f64;
    let rc = unsafe { qjs::JS_ToFloat64(ctx.as_raw().as_ptr(), &mut num, value.as_raw()) };
    if rc < 0 {
        return Err(rquickjs::Error::Exception);
    }
    if num.is_nan() {
        return Ok(0);
    }
    if num >= i64::MAX as f64 {
        return Ok(i64::MAX);
    }
    if num <= i64::MIN as f64 {
        return Ok(i64::MIN);
    }
    // WebIDL round-half-to-even for [Clamp] integers
    let rounded = num.round_ties_even();
    Ok(rounded as i64)
}

pub(crate) fn normalize_type(mut mime_type: String) -> String {
    static INVALID_RANGE: RangeInclusive<u8> = 0x0020..=0x007E;

    let bytes = unsafe { mime_type.as_bytes_mut() };
    for byte in bytes {
        if !INVALID_RANGE.contains(byte) {
            return String::new();
        }
        byte.make_ascii_lowercase();
    }
    mime_type
}

pub(crate) fn parse_blob_options<'js>(
    ctx: &Ctx<'js>,
    options: &Option<Value<'js>>,
) -> Result<(EndingType, String)> {
    let mut endings = EndingType::Transparent;
    let mut mime_type = String::new();

    if let Some(opts) = options {
        if opts.is_undefined() || opts.is_null() {
            return Ok((endings, mime_type));
        }
        let Some(v) = opts.as_object() else {
            return Err(Exception::throw_type(
                ctx,
                "Failed to construct 'Blob': parameter 2 is not of type 'Object'.",
            ));
        };
        let endings_val: Value<'js> = v.get("endings")?;
        if !endings_val.is_undefined() {
            let endings_opt = usv_string_from_js(ctx, &endings_val)?;
            if endings_opt == "native" {
                endings = EndingType::Native;
            } else if endings_opt != "transparent" {
                return Err(Exception::throw_type(
                    ctx,
                    r#"expected 'endings' to be either 'transparent' or 'native'"#,
                ));
            }
        }
        let type_val: Value<'js> = v.get("type")?;
        if !type_val.is_undefined() {
            mime_type = normalize_type(usv_string_from_js(ctx, &type_val)?);
        }
    }

    Ok((endings, mime_type))
}

#[rquickjs::methods]
impl Blob {
    #[qjs(constructor)]
    pub fn new<'js>(
        ctx: Ctx<'js>,
        parts: Opt<Value<'js>>,
        options: Opt<Value<'js>>,
    ) -> Result<Self> {
        let (endings, mime_type) = parse_blob_options(&ctx, &options.0)?;

        let data = match parts.0 {
            Some(parts) if !parts.is_undefined() => bytes_from_parts(&ctx, parts, endings)?,
            _ => BlobData::default(),
        };

        Ok(Self { data, mime_type })
    }

    #[qjs(get, enumerable, configurable)]
    pub fn size(&self) -> usize {
        self.data.len
    }

    #[qjs(get, enumerable, configurable, rename = "type")]
    pub fn mime_type(&self) -> String {
        self.mime_type.clone()
    }

    pub async fn text<'js>(&self, ctx: Ctx<'js>) -> Result<String> {
        let bytes = self.data.read_async(&ctx).await?;
        let content = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        Ok(String::from_utf8_lossy(content).into_owned())
    }

    #[qjs(rename = "arrayBuffer")]
    pub async fn array_buffer<'js>(&self, ctx: Ctx<'js>) -> Result<ArrayBuffer<'js>> {
        let bytes = self.data.read_async(&ctx).await?;
        ArrayBuffer::new(ctx, bytes)
    }

    pub async fn bytes<'js>(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let bytes = self.data.read_async(&ctx).await?;
        TypedArray::new(ctx, bytes).map(|m| m.into_value())
    }

    pub fn stream<'js>(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let data = self.data.clone();
        let limit = if data.file_backed {
            64 * 1024
        } else {
            data.len
        };
        let read = Function::new(
            ctx.clone(),
            Async(move |ctx: Ctx<'js>, start: usize, len: usize| {
                let range = if start == 0 && len == data.len {
                    data.clone()
                } else {
                    data.slice(start, len)
                };
                async move {
                    let bytes = range.read_async(&ctx).await?;
                    TypedArray::new(ctx, bytes)
                }
            }),
        )?;
        let factory: Function<'js> = ctx.eval(BLOB_STREAM_FACTORY_JS)?;
        factory.call((self.size(), read, limit))
    }

    pub fn slice<'js>(
        &self,
        ctx: Ctx<'js>,
        start: Opt<Value<'js>>,
        end: Opt<Value<'js>>,
        content_type: Opt<Value<'js>>,
    ) -> Result<Blob> {
        let len = self.data.len as i64;
        let start = match start.0 {
            Some(v) if !v.is_undefined() => js_to_clamped_i64(&ctx, &v)?,
            _ => 0,
        };
        let end = match end.0 {
            Some(v) if !v.is_undefined() => js_to_clamped_i64(&ctx, &v)?,
            _ => len,
        };

        let relative_start = if start < 0 {
            (len as i128 + start as i128).max(0) as usize
        } else {
            len.min(start) as usize
        };
        let relative_end = if end < 0 {
            (len as i128 + end as i128).max(0) as usize
        } else {
            len.min(end) as usize
        };

        let span = relative_end.saturating_sub(relative_start);
        let data = self.data.slice(relative_start, span);

        let mime_type = match content_type.0 {
            Some(v) if !v.is_undefined() => normalize_type(usv_string_from_js(&ctx, &v)?),
            _ => String::new(),
        };

        Ok(Blob { mime_type, data })
    }

    #[qjs(prop, configurable, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag() -> &'static str {
        stringify!(Blob)
    }
}

impl Blob {
    pub fn from_bytes(data: Vec<u8>, content_type: Option<String>) -> Self {
        let mime_type = content_type.map(normalize_type).unwrap_or_default();
        Self {
            mime_type,
            data: BlobData::memory(data),
        }
    }

    pub fn from_file(file: std::fs::File, mime_type: String) -> std::io::Result<Self> {
        Ok(Self {
            data: BlobData::file(file)?,
            mime_type: normalize_type(mime_type),
        })
    }

    pub fn get_bytes(&self, ctx: &Ctx<'_>) -> Result<Vec<u8>> {
        self.data.read_sync(ctx)
    }

    pub(crate) fn ensure_cloneable(&self, ctx: &Ctx<'_>) -> Result<()> {
        if self.data.file_backed {
            return Err(lexe_utils::error::with_code(
                ctx,
                Exception::throw_message(ctx, "Invalid state: File-backed Blobs are not cloneable"),
                "ERR_INVALID_STATE",
            ));
        }
        Ok(())
    }

    //FIXME: cant use procedural macro for Symbol rename + static, see https://github.com/DelSkayn/rquickjs/issues/315
    pub fn has_instance(value: Value<'_>) -> bool {
        if let Some(obj) = value.as_object() {
            return obj.instance_of::<Self>() || obj.instance_of::<File>();
        }
        false
    }
}

fn convert_line_endings_native(input: &str, out: &mut Vec<u8>) {
    let bytes = input.as_bytes();
    out.reserve(bytes.len());
    let mut i = 0;
    let mut start = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                out.extend_from_slice(&bytes[start..i]);
                out.extend_from_slice(LINE_ENDING);
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    i += 2;
                } else {
                    i += 1;
                }
                start = i;
            },
            b'\n' => {
                out.extend_from_slice(&bytes[start..i]);
                out.extend_from_slice(LINE_ENDING);
                i += 1;
                start = i;
            },
            _ => i += 1,
        }
    }
    if start < bytes.len() {
        out.extend_from_slice(&bytes[start..]);
    }
}

fn bytes_from_parts<'js>(
    ctx: &Ctx<'js>,
    parts: Value<'js>,
    endings: EndingType,
) -> Result<BlobData> {
    let array: Array<'js> = if let Some(obj) = parts.as_object() {
        let iter_val: Value<'js> = obj.get(Symbol::iterator(ctx.clone()))?;
        if iter_val.is_undefined() || iter_val.is_null() || !iter_val.is_function() {
            return Err(Exception::throw_type(ctx, CONSTRUCT_ERROR));
        }
        BasePrimordials::get(ctx)?
            .function_array_from
            .call((parts.clone(),))?
    } else {
        return Err(Exception::throw_type(ctx, CONSTRUCT_ERROR));
    };

    let mut storage = BlobData::default();
    let mut data = Vec::new();
    for elem in array.iter::<Value>() {
        let elem = elem?;
        if let Ok(blob) = Class::<Blob>::from_value(&elem) {
            storage.push_memory(std::mem::take(&mut data));
            storage.append(ctx, &blob.borrow().data)?;
            continue;
        }
        if let Ok(file) = Class::<File>::from_value(&elem) {
            storage.push_memory(std::mem::take(&mut data));
            storage.append(ctx, &file.borrow().get_blob().data)?;
            continue;
        }
        if let Some(object) = elem.as_object() {
            if let Some(view) = ObjectBytes::from_array_buffer(object)? {
                let bytes = view.as_bytes(ctx).map_err(|_| {
                    Exception::throw_type(ctx, "Cannot create a blob with detached buffer")
                })?;
                data.extend_from_slice(bytes);
                continue;
            }
            if let Some(ab) = ArrayBuffer::from_object(object.clone()) {
                data.extend_from_slice(ab.as_bytes().ok_or_else(|| {
                    Exception::throw_type(ctx, "Cannot create a blob with detached buffer")
                })?);
                continue;
            }
        }

        let string = usv_string_from_js(ctx, &elem)?;
        match endings {
            EndingType::Transparent => data.extend_from_slice(string.as_bytes()),
            EndingType::Native => convert_line_endings_native(&string, &mut data),
        }
    }
    storage.push_memory(data);
    Ok(storage)
}
