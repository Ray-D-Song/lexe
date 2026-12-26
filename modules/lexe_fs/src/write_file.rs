// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use std::io::Write;

use crate::errors::throw_fs_error;
use crate::fd_sync;
use crate::read_file::{check_abort, parse_file_target, signal_from_options, FileTarget};
use lexe_encoding::NodeEncoding;
use lexe_utils::bytes::ObjectBytes;
use rquickjs::{function::Opt, Class, Ctx, Error, Exception, Object, Result, Value};
use tokio::io::AsyncWriteExt;

/// Default mode for a newly created file, matching Node.
#[cfg(unix)]
const DEFAULT_MODE: u32 = 0o666;

struct WriteOptions {
    mode: Option<u32>,
    flag: String,
    encoding: Option<String>,
    flush: bool,
}

fn resolve_options<'js>(
    ctx: &Ctx<'js>,
    options: Opt<Value<'js>>,
    default_flag: &str,
) -> Result<WriteOptions> {
    let mut opts = WriteOptions {
        mode: None,
        flag: default_flag.to_owned(),
        encoding: None,
        flush: false,
    };
    let Some(value) = options.0 else {
        return Ok(opts);
    };
    if let Some(encoding) = value.as_string() {
        opts.encoding = Some(encoding.to_string()?);
    } else if !value.is_undefined() && !value.is_null() {
        let obj = value
            .as_object()
            .ok_or_else(|| Error::new_from_js(value.type_name(), "Object"))?;
        if let Some(flush) = obj.get::<_, Option<Value>>("flush")? {
            opts.flush = flush.as_bool().ok_or_else(|| {
                fd_sync::throw_invalid_arg_type(
                    ctx,
                    "The \"options.flush\" property must be of type boolean",
                )
            })?;
        }
        if let Some(mode) = obj.get::<_, Option<Value>>("mode")? {
            opts.mode = Some(crate::validate::mode(ctx, &mode)?);
        }
        if let Some(flag) = obj.get::<_, Option<String>>("flag")? {
            opts.flag = flag;
        }
        opts.encoding = obj.get("encoding")?;
    }
    Ok(opts)
}

/// The flag combinations `writeFile` accepts, mapped the same way `open` does.
fn open_options(flag: &str) -> Option<tokio::fs::OpenOptions> {
    let mut o = tokio::fs::OpenOptions::new();
    match flag {
        "a" => {
            o.append(true).create(true);
            Some(o)
        },
        "ax" => {
            o.append(true).create_new(true);
            Some(o)
        },
        "a+" => {
            o.append(true).read(true).create(true);
            Some(o)
        },
        "r" => {
            o.read(true);
            Some(o)
        },
        "r+" => {
            o.read(true).write(true);
            Some(o)
        },
        "w" => {
            o.write(true).create(true).truncate(true);
            Some(o)
        },
        "wx" => {
            o.write(true).create_new(true);
            Some(o)
        },
        "w+" => {
            o.write(true).read(true).create(true).truncate(true);
            Some(o)
        },
        "wx+" => {
            o.write(true).read(true).create_new(true);
            Some(o)
        },
        _ => None,
    }
}

fn sync_open_options(flag: &str) -> Option<std::fs::OpenOptions> {
    let mut o = std::fs::OpenOptions::new();
    match flag {
        "a" => {
            o.append(true).create(true);
            Some(o)
        },
        "ax" => {
            o.append(true).create_new(true);
            Some(o)
        },
        "a+" => {
            o.append(true).read(true).create(true);
            Some(o)
        },
        "r" => {
            o.read(true);
            Some(o)
        },
        "r+" => {
            o.read(true).write(true);
            Some(o)
        },
        "w" => {
            o.write(true).create(true).truncate(true);
            Some(o)
        },
        "wx" => {
            o.write(true).create_new(true);
            Some(o)
        },
        "w+" => {
            o.write(true).read(true).create(true).truncate(true);
            Some(o)
        },
        "wx+" => {
            o.write(true).read(true).create_new(true);
            Some(o)
        },
        _ => None,
    }
}

/// Build a `TypeError` carrying `code`, the way Node reports argument errors.
fn throw_type_error_with_code<'js>(ctx: &Ctx<'js>, code: &str, message: &str) -> rquickjs::Error {
    let Ok(type_error) = ctx.eval::<rquickjs::Function, _>("TypeError") else {
        return Exception::throw_message(ctx, message);
    };
    let Ok(instance): std::result::Result<rquickjs::Value, _> = type_error.call((message,)) else {
        return Exception::throw_message(ctx, message);
    };
    if let Some(obj) = instance.as_object() {
        let _ = obj.set("code", code);
    }
    match Exception::from_value(instance) {
        Ok(exception) => exception.throw(),
        Err(err) => err,
    }
}

fn invalid_flag<'js>(ctx: &Ctx<'js>, flag: &str) -> rquickjs::Error {
    // Node reports an invalid `flag` through ERR_INVALID_ARG_VALUE.
    throw_type_error_with_code(
        ctx,
        "ERR_INVALID_ARG_VALUE",
        &format!("The argument 'flags' is invalid. Received '{flag}'"),
    )
}

fn invalid_data_type<'js>(ctx: &Ctx<'js>, received: &str) -> rquickjs::Error {
    throw_type_error_with_code(
        ctx,
        "ERR_INVALID_ARG_TYPE",
        &[
            "The \"data\" argument must be of type string or an instance of Buffer, TypedArray, or DataView. Received ",
            received,
        ]
        .concat(),
    )
}

/// Bytes for `data`, honouring `encoding` when a string was passed.
///
/// Node accepts only a string, `Buffer`, `TypedArray` or `DataView` here and
/// throws `ERR_INVALID_ARG_TYPE` for anything else. `ObjectBytes` is deliberately
/// laxer than that (it coerces and treats `undefined` as empty), which is right
/// for the call sites it was written for but wrong for `writeFile`, so the type
/// is checked before handing over.
fn data_bytes<'js>(ctx: &Ctx<'js>, data: &Value<'js>, encoding: Option<&str>) -> Result<Vec<u8>> {
    let encoding = encoding.unwrap_or("utf8");
    let node = NodeEncoding::parse(encoding).ok_or_else(|| {
        fd_sync::throw_invalid_arg_value(
            ctx,
            &format!("The argument 'encoding' is invalid. Received '{encoding}'"),
        )
    })?;
    if let Some(s) = data.as_string() {
        if node == NodeEncoding::Utf8 {
            if let Ok(text) = s.to_string() {
                return Ok(text.into_bytes());
            }
        }
        return Ok(node.encode_units(&lexe_buffer::string_units(s)?));
    }

    if !is_byte_source(ctx, data) {
        return Err(invalid_data_type(ctx, &describe_type(ctx, data)));
    }

    let bytes = ObjectBytes::from(ctx, data)?;
    Ok(bytes.as_bytes(ctx)?.to_vec())
}

/// Whether `value` is one of the byte containers Node accepts for `data`.
fn is_byte_source<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> bool {
    if value.is_string() {
        return true;
    }
    let Some(obj) = value.as_object() else {
        return false;
    };
    ObjectBytes::from_array_buffer(obj)
        .map(|found| found.is_some())
        .unwrap_or(false)
        && ObjectBytes::from(ctx, value).is_ok()
}

/// Node's wording for the rejected `data` type.
fn describe_type<'js>(_ctx: &Ctx<'js>, value: &Value<'js>) -> String {
    if value.is_null() {
        return "null".to_string();
    }
    if value.is_undefined() {
        return "undefined".to_string();
    }
    if let Some(n) = value.as_number() {
        let text = if n.fract() == 0.0 {
            format!("{}", n as i64)
        } else {
            format!("{n}")
        };
        return format!("type number ({text})");
    }
    if value.is_bool() {
        return "type boolean".to_string();
    }
    if value.is_function() {
        return "function".to_string();
    }
    if let Some(obj) = value.as_object() {
        if let Some(arr) = obj.as_array() {
            return format!("an instance of Array (length {})", arr.len());
        }
        return "an instance of Object".to_string();
    }
    "an unsupported type".to_string()
}

// Bound each write so a signal can interrupt a long operation between chunks.
// A handle owns its open flags and cursor. Reusing it never implies O_TRUNC.
pub(crate) async fn write_bytes<'js>(
    ctx: &Ctx<'js>,
    file: &mut tokio::fs::File,
    path: &str,
    bytes: &[u8],
    signal: Option<&Object<'js>>,
    flush: bool,
) -> Result<()> {
    for chunk in bytes.chunks(512 * 1024) {
        check_abort(ctx, signal)?;
        file.write_all(chunk)
            .await
            .map_err(|err| throw_fs_error(ctx, err, "write", path))?;
    }
    file.flush()
        .await
        .map_err(|err| throw_fs_error(ctx, err, "write", path))?;
    check_abort(ctx, signal)?;
    if flush {
        file.sync_all()
            .await
            .map_err(|err| throw_fs_error(ctx, err, "fsync", path))?;
    }
    Ok(())
}

pub(crate) fn prepare_write<'js>(
    ctx: &Ctx<'js>,
    data: &Value<'js>,
    options: Opt<Value<'js>>,
    default_flag: &str,
) -> Result<PreparedWrite<'js>> {
    let signal = options
        .0
        .as_ref()
        .map(|o| signal_from_options(ctx, o))
        .transpose()?
        .flatten();
    let WriteOptions {
        encoding,
        mode,
        flag,
        flush,
    } = resolve_options(ctx, options, default_flag)?;
    let bytes = data_bytes(ctx, data, encoding.as_deref())?;
    Ok(PreparedWrite {
        bytes,
        mode,
        flag,
        flush,
        signal,
    })
}

pub(crate) fn validate_write_options<'js>(ctx: Ctx<'js>, options: Opt<Value<'js>>) -> Result<()> {
    let empty = rquickjs::String::from_str(ctx.clone(), "")?.into_value();
    let write = prepare_write(&ctx, &empty, options, "w")?;
    check_abort(&ctx, write.signal.as_ref())
}

pub(crate) struct PreparedWrite<'js> {
    pub bytes: Vec<u8>,
    pub flush: bool,
    pub signal: Option<Object<'js>>,
    mode: Option<u32>,
    flag: String,
}

pub async fn write_file<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    data: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<()> {
    write_file_flagged(ctx, path, data, options, "w").await
}

async fn write_file_flagged<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    data: Value<'js>,
    options: Opt<Value<'js>>,
    default_flag: &str,
) -> Result<()> {
    if let Ok(handle) = Class::<crate::FileHandle>::from_value(&path) {
        return handle
            .try_borrow_mut()?
            .write_file(ctx, data, options)
            .await;
    }
    let write = prepare_write(&ctx, &data, options, default_flag)?;
    let target = FileTarget::Path(crate::realpath::validated_path(&ctx, path)?);
    execute_write(ctx, target, write).await
}

// Parse options once, before returning to the caller. Invalid callback arguments
// throw synchronously while I/O failures and cancellation go to the callback.
pub fn write_callback<'js>(
    ctx: Ctx<'js>,
    append: bool,
    path: Value<'js>,
    data: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<rquickjs::Promise<'js>> {
    let write = prepare_write(&ctx, &data, options, if append { "a" } else { "w" })?;
    let target = parse_file_target(&ctx, path, "write")?;
    rquickjs::Promise::wrap_future(&ctx, execute_write(ctx.clone(), target, write))
}

async fn execute_write<'js>(
    ctx: Ctx<'js>,
    target: FileTarget,
    write: PreparedWrite<'js>,
) -> Result<()> {
    let PreparedWrite {
        bytes,
        mode,
        flag,
        flush,
        signal,
    } = write;
    check_abort(&ctx, signal.as_ref())?;
    let path = match target {
        FileTarget::Fd(fd) => {
            return fd
                .blocking(&ctx, "write", move |mut file| {
                    file.write_all(&bytes)?;
                    file.flush()?;
                    if flush {
                        file.sync_all()?;
                    }
                    Ok(())
                })
                .await;
        },
        FileTarget::Path(path) => path,
    };

    lexe_utils::permissions::ensure_fs_write(&ctx, &path)?;

    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut options = open_options(&flag).ok_or_else(|| invalid_flag(&ctx, &flag))?;

    #[cfg(unix)]
    options.mode(mode.unwrap_or(DEFAULT_MODE));
    #[cfg(not(unix))]
    let _ = mode;

    let mut file = options
        .open(&path)
        .await
        .map_err(|err| throw_fs_error(&ctx, err, "open", &path))?;

    write_bytes(&ctx, &mut file, &path, &bytes, signal.as_ref(), flush).await
}

pub fn write_file_sync<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    data: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<()> {
    write_file_sync_flagged(ctx, path, data, options, "w")
}

fn write_file_sync_flagged<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    data: Value<'js>,
    options: Opt<Value<'js>>,
    default_flag: &str,
) -> Result<()> {
    if let Some(options) = &options.0 {
        signal_from_options(&ctx, options)?;
    }
    let WriteOptions {
        encoding,
        mode,
        flag,
        flush,
    } = resolve_options(&ctx, options, default_flag)?;
    let bytes = data_bytes(&ctx, &data, encoding.as_deref())?;

    let path = match parse_file_target(&ctx, path, "write")? {
        FileTarget::Fd(fd) => {
            return fd.with(&ctx, "write", |entry| {
                (&entry.file).write_all(&bytes)?;
                (&entry.file).flush()?;
                if flush {
                    entry.file.sync_all()?;
                }
                Ok(())
            });
        },
        FileTarget::Path(path) => path,
    };

    lexe_utils::permissions::ensure_fs_write(&ctx, &path)?;

    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut options = sync_open_options(&flag).ok_or_else(|| invalid_flag(&ctx, &flag))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode.unwrap_or(DEFAULT_MODE));
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
    }

    let mut file = options
        .open(&path)
        .map_err(|err| throw_fs_error(&ctx, err, "open", &path))?;
    file.write_all(&bytes)
        .map_err(|err| throw_fs_error(&ctx, err, "write", &path))?;
    file.flush()
        .map_err(|err| throw_fs_error(&ctx, err, "write", &path))?;
    if flush {
        file.sync_all()
            .map_err(|err| throw_fs_error(&ctx, err, "fsync", &path))?;
    }

    Ok(())
}

/// `appendFile` is `writeFile` with `flag: 'a'` as the default. Keeping it that
/// way mirrors Node, where `appendFile` is a thin wrapper over `writeFile`.
pub async fn append_file<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    data: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<()> {
    write_file_flagged(ctx, path, data, options, "a").await
}

pub fn append_file_sync<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    data: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<()> {
    write_file_sync_flagged(ctx, path, data, options, "a")
}
