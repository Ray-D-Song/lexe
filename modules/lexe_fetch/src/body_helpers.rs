// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{borrow::Cow, future::Future, pin::Pin, sync::RwLock};

use lexe_buffer::{Blob, File};
use lexe_json::parse::json_parse;
use lexe_stream_web::{
    utils::promise::{promise_rejected_catch, PromisePrimordials},
    ReadableStream,
};
use lexe_url::url_search_params::URLSearchParams;
use lexe_utils::{bytes::ObjectBytes, primordials::Primordial, string::usv_string};
use rquickjs::{
    ArrayBuffer, Class, Ctx, Error, Exception, IntoJs, Promise, Result, TypedArray, Value,
};

use super::{FormData, MIME_TYPE_FORM_DATA, MIME_TYPE_FORM_URLENCODED};

/// Keep byte-backed inputs in Rust until they need to be exposed to JS.
/// A direct fetch can move these bytes into the HTTP body without another copy.
pub(crate) enum BodyInit<'js> {
    Bytes(Vec<u8>),
    Blob(Value<'js>),
    Stream(Class<'js, ReadableStream<'js>>),
}

impl<'js> IntoJs<'js> for BodyInit<'js> {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        match self {
            Self::Bytes(bytes) => Ok(TypedArray::new(ctx.clone(), bytes)?.into_value()),
            Self::Blob(value) => Ok(value),
            Self::Stream(stream) => Ok(stream.into_value()),
        }
    }
}

/// Extract a BodyInit once. Keep immutable blobs and streams, copy the
/// exact view of a BufferSource, and convert other values to USVString.
pub(crate) fn extract_body<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
    text_type: &str,
) -> Result<(BodyInit<'js>, Option<String>)> {
    if let Some(obj) = value.as_object() {
        if let Some(stream) = Class::<ReadableStream>::from_object(obj) {
            validate_stream_usable(ctx, &stream, "construct body")?;
            return Ok((BodyInit::Stream(stream), None));
        }
        if let Some(blob) = Class::<Blob>::from_object(obj) {
            let mime = blob.borrow().mime_type();
            return Ok((BodyInit::Blob(value), (!mime.is_empty()).then_some(mime)));
        }
        if let Some(file) = Class::<File>::from_object(obj) {
            let mime = file.borrow().mime_type();
            return Ok((BodyInit::Blob(value), (!mime.is_empty()).then_some(mime)));
        }
        if let Some(form) = Class::<FormData>::from_object(obj) {
            let (bytes, boundary) = form.borrow().to_multipart_bytes(ctx)?;
            return Ok((
                BodyInit::Bytes(bytes),
                Some([MIME_TYPE_FORM_DATA, &boundary].concat()),
            ));
        }
        if let Some(bytes) = ObjectBytes::from_array_buffer(obj)? {
            return Ok((BodyInit::Bytes(bytes.into_bytes(ctx)?), None));
        }
        if obj.instance_of::<URLSearchParams>() {
            return Ok((
                BodyInit::Bytes(usv_string(ctx, &value)?.into_bytes()),
                Some(MIME_TYPE_FORM_URLENCODED.into()),
            ));
        }
    }
    Ok((
        BodyInit::Bytes(usv_string(ctx, &value)?.into_bytes()),
        Some(text_type.into()),
    ))
}

pub(crate) fn body_bytes<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<Vec<u8>> {
    if let Ok(blob) = Class::<Blob>::from_value(value) {
        blob.borrow().get_bytes(ctx)
    } else if let Ok(file) = Class::<File>::from_value(value) {
        file.borrow().get_blob().get_bytes(ctx)
    } else {
        ObjectBytes::from(ctx, value)?.into_bytes(ctx)
    }
}

pub(crate) fn create_body_value_stream<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
) -> Result<Value<'js>> {
    let bytes = body_bytes(ctx, &value)?;
    Ok(ReadableStream::from_bytes(ctx.clone(), bytes)?.into_value())
}

/// The fast byte path need not allocate a JS stream. If the getter is
/// subsequently used, it must still expose a locked, disturbed stream.
pub(crate) fn consumed_stream<'js>(ctx: &Ctx<'js>) -> Result<Value<'js>> {
    let stream = ReadableStream::from_bytes(ctx.clone(), Vec::new())?;
    drop(ReadableStream::read_all_bytes(ctx.clone(), stream.clone())?);
    Ok(stream.into_value())
}

pub(crate) type BodyRead<'js> = Pin<Box<dyn Future<Output = Result<Option<Vec<u8>>>> + 'js>>;

pub(crate) fn read_stream<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<BodyRead<'js>> {
    let stream = Class::<ReadableStream>::from_value(value)?;
    validate_stream_usable(ctx, &stream, "read body")?;
    let read = ReadableStream::read_all_bytes(ctx.clone(), stream)?;
    Ok(Box::pin(async move { read.await.map(Some) }))
}

pub(crate) fn read_provided<'js>(
    ctx: &Ctx<'js>,
    value: &mut Option<Value<'js>>,
) -> Result<BodyRead<'js>> {
    let source = value
        .as_ref()
        .ok_or_else(|| Exception::throw_type(ctx, "Already read"))?;
    if source
        .as_object()
        .is_some_and(|obj| obj.instance_of::<ReadableStream>())
    {
        return read_stream(ctx, source);
    }
    let value = value.take().unwrap();
    let ctx = ctx.clone();
    Ok(Box::pin(async move { body_bytes(&ctx, &value).map(Some) }))
}

pub(crate) fn decode_text(bytes: Vec<u8>) -> String {
    String::from_utf8(strip_bom(bytes).into_owned())
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

pub(crate) enum BodyFormat {
    Text,
    Json,
    ArrayBuffer,
    Bytes,
    Blob(Option<String>),
    FormData(Option<String>),
}

/// Acquire the body synchronously. From here on the task owns its reader
/// or its bytes, so callers can inspect the body while a read is pending.
pub(crate) fn consume<'js>(
    ctx: &Ctx<'js>,
    read: Result<BodyRead<'js>>,
    format: BodyFormat,
) -> Result<Promise<'js>> {
    let read = match read {
        Ok(read) => read,
        Err(Error::Exception) => {
            return promise_rejected_catch(ctx, &*PromisePrimordials::get(ctx)?)
        },
        Err(error) => return Err(error),
    };
    let realm = ctx.clone();
    Promise::wrap_future(ctx, async move {
        let bytes = read.await?.unwrap_or_default();
        match format {
            BodyFormat::Text => decode_text(bytes).into_js(&realm),
            BodyFormat::Json => json_parse(&realm, strip_bom(bytes)),
            BodyFormat::ArrayBuffer => ArrayBuffer::new(realm, bytes).map(|b| b.into_value()),
            BodyFormat::Bytes => TypedArray::new(realm, bytes).map(|b| b.into_value()),
            BodyFormat::Blob(mime) => Blob::from_bytes(bytes, mime).into_js(&realm),
            BodyFormat::FormData(mime) => {
                FormData::from_multipart_bytes(&realm, mime.as_deref().unwrap_or(""), bytes)?
                    .into_js(&realm)
            },
        }
    })
}

pub(crate) fn strip_bom<'a>(bytes: impl Into<Cow<'a, [u8]>>) -> Cow<'a, [u8]> {
    let cow = bytes.into();
    if cow.starts_with(&[0xEF, 0xBB, 0xBF]) {
        match cow {
            Cow::Borrowed(bytes) => Cow::Borrowed(&bytes[3..]),
            Cow::Owned(mut bytes) => {
                bytes.drain(0..3);
                Cow::Owned(bytes)
            },
        }
    } else {
        cow
    }
}

/// Returns true if the cached body stream has been disturbed (read from).
pub(crate) fn provided_body_used(value: &Option<Value<'_>>) -> bool {
    value.as_ref().is_none_or(|v| {
        v.as_object()
            .and_then(Class::<ReadableStream>::from_object)
            .is_some_and(|stream| stream.borrow().disturbed)
    })
}

pub(crate) fn is_body_stream_disturbed(body_stream: &RwLock<Option<Value<'_>>>) -> bool {
    if let Some(stream_value) = body_stream.read().unwrap().as_ref() {
        if let Some(stream) = stream_value
            .as_object()
            .and_then(Class::<ReadableStream>::from_object)
        {
            return stream.borrow().disturbed;
        }
    }
    false
}

/// Validates that a ReadableStream is not disturbed or locked.
pub(crate) fn validate_stream_usable<'js>(
    ctx: &Ctx<'js>,
    stream: &Class<'js, ReadableStream<'js>>,
    action: &str,
) -> Result<()> {
    let stream_ref = stream.borrow();
    if stream_ref.disturbed {
        return Err(Exception::throw_type(
            ctx,
            &format!("Cannot {} with a disturbed ReadableStream", action),
        ));
    }
    if stream_ref.is_readable_stream_locked() {
        return Err(Exception::throw_type(
            ctx,
            &format!("Cannot {} with a locked ReadableStream", action),
        ));
    }
    Ok(())
}
