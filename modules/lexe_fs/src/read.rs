//! Node distinguishes the options and positional read overloads by arity.
//! Validate the original offset before converting it to a native byte index.
use lexe_buffer::{ArrayBufferView, Buffer};
use rquickjs::{Coerced, Ctx, FromJs, Object, Result, Value};

use crate::fd_sync::{
    parse_read_position, throw_invalid_arg_type, throw_out_of_range, validate_read_buffer,
};
use crate::validate::{integer, MAX_SAFE_INTEGER};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ReadApi {
    Sync,
    Callback,
    Handle,
}

pub(crate) struct ReadRequest<'js> {
    pub buffer: ArrayBufferView<'js>,
    pub offset: usize,
    pub length: usize,
    pub position: Option<i64>,
}

fn options<'js>(ctx: &Ctx<'js>, value: Option<&Value<'js>>) -> Result<Option<Object<'js>>> {
    let Some(value) = value.filter(|v| !v.is_undefined() && !v.is_null()) else {
        return Ok(None);
    };
    crate::validate::options_object(value)?
        .cloned()
        .map(Some)
        .ok_or_else(|| {
            throw_invalid_arg_type(ctx, "The \"options\" argument must be of type object")
        })
}

fn view<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Option<ArrayBufferView<'js>> {
    ArrayBufferView::from_js(ctx, value.clone())
        .ok()
        .filter(ArrayBufferView::is_view)
}

pub(crate) fn prepare_read<'js>(
    ctx: &Ctx<'js>,
    api: ReadApi,
    first: Option<&Value<'js>>,
    rest: &[Value<'js>],
) -> Result<ReadRequest<'js>> {
    let invalid_buffer = |received: Option<&Value>| {
        throw_invalid_arg_type(ctx, &format!(
            "The \"buffer\" argument must be an instance of Buffer, TypedArray, or DataView. Received {}",
            lexe_utils::error::describe_argument(received)
        ))
    };
    let mut buffer = first.and_then(|v| view(ctx, v));
    // A missing options object and positional arguments have different
    // defaults. In particular, fd reads coerce a positional length with | 0.
    let offset_arg = rest.first();
    let object_offset = offset_arg.is_some_and(|v| v.is_object() && !v.is_function());
    let use_options = match api {
        ReadApi::Sync => rest.len() <= 1 || object_offset || offset_arg.is_some_and(Value::is_null),
        ReadApi::Callback => rest.len() <= 1,
        ReadApi::Handle => buffer.is_none() || object_offset,
    };
    let opts = if buffer.is_none()
        && (api == ReadApi::Handle || (api == ReadApi::Callback && rest.is_empty()))
    {
        // read({buffer, ...}) and read() allocate only when buffer is omitted.
        let opts = options(ctx, first)?;
        let supplied = opts
            .as_ref()
            .map(|o| o.get::<_, Value>("buffer"))
            .transpose()?;
        buffer = Some(match supplied.filter(|v| !v.is_undefined()) {
            Some(v) => view(ctx, &v).ok_or_else(|| invalid_buffer(Some(&v)))?,
            None => ArrayBufferView::from_buffer(ctx, Buffer::alloc(16384))?,
        });
        opts
    } else if api == ReadApi::Handle && object_offset {
        // FileHandle.read(buffer, options) destructures the second object
        // directly, unlike read(options) and the two descriptor entry points.
        offset_arg.and_then(Value::as_object).cloned()
    } else if use_options {
        options(ctx, offset_arg)?
    } else {
        None
    };
    let buffer = buffer.ok_or_else(|| invalid_buffer(first))?;
    let field = |key: &str, index: usize| -> Result<Option<Value<'js>>> {
        if use_options {
            opts.as_ref().map(|o| o.get(key)).transpose()
        } else {
            Ok(rest.get(index).cloned())
        }
    };
    let offset = field("offset", 0)?;
    let length = field("length", 1)?;
    let position = field("position", 2)?;
    let offset = match offset {
        Some(v) if !(v.is_undefined() || (api != ReadApi::Sync && v.is_null())) => {
            integer(ctx, &v, "offset", 0., MAX_SAFE_INTEGER)?
        },
        _ => 0.,
    };
    let length = match length {
        Some(v) if api == ReadApi::Handle && !v.is_null() && !v.is_undefined() => {
            // A file handle passes its length straight to the native read.
            // Refuse non-integers instead of silently consuming a prefix.
            integer(ctx, &v, "length", 0., i32::MAX as f64)?
        },
        Some(v) if api != ReadApi::Handle && !v.is_undefined() => {
            Coerced::<i32>::from_js(ctx, v)?.0 as f64
        },
        _ if use_options || api == ReadApi::Handle => buffer.len() as f64 - offset,
        _ => 0.,
    };
    // Zero-length operations never consult the position or touch the fd.
    if length == 0. {
        return Ok(ReadRequest {
            buffer,
            offset: 0,
            length: 0,
            position: None,
        });
    }
    validate_read_buffer(ctx, &buffer, length as usize)?;
    let available = buffer.len() as f64 - offset;
    if !length.is_finite() || length < 0. || length > available {
        let limit = if length < 0. {
            ">= 0".into()
        } else {
            format!("<= {available}")
        };
        return Err(throw_out_of_range(
            ctx,
            &format!(
                "The value of \"length\" is out of range. It must be {limit}. Received {length}"
            ),
        ));
    }
    let length = length as usize;
    let position = parse_read_position(ctx, position.as_ref(), length)?;
    Ok(ReadRequest {
        buffer,
        offset: offset as usize,
        length,
        position,
    })
}
