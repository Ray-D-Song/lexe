// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::io::Read;

use either::Either;
use lexe_buffer::Buffer;
use lexe_utils::object::ObjectExt;
use rquickjs::{
    function::Opt, Class, Ctx, Error, Exception, FromJs, IntoJs, Object, Result, Value,
};
use tokio::{fs, io::AsyncReadExt};

use crate::errors::throw_fs_error;
use crate::fd_sync;
use crate::realpath::path_from_value;

pub(crate) enum FileTarget {
    Fd(i32),
    Path(String),
}

pub(crate) fn parse_file_target<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<FileTarget> {
    if let Some(fd) = value.as_int() {
        return Ok(FileTarget::Fd(fd));
    }
    if let Some(n) = value.as_number() {
        if n.is_finite() && n.fract() == 0.0 {
            return Ok(FileTarget::Fd(n as i32));
        }
    }
    path_from_value(ctx, value).map(FileTarget::Path)
}

pub(crate) fn signal_from_options<'js>(
    ctx: &Ctx<'js>,
    options: &Value<'js>,
) -> Result<Option<Object<'js>>> {
    let Some(object) = options.as_object() else {
        return Ok(None);
    };
    let signal: Value = object.get("signal")?;
    if signal.is_undefined() {
        return Ok(None);
    }
    let invalid = || {
        fd_sync::throw_invalid_arg_type(
            ctx,
            "The \"options.signal\" property must be an instance of AbortSignal",
        )
    };
    let signal = signal.into_object().ok_or_else(invalid)?;
    if !signal.get::<_, Value>("aborted")?.is_bool() {
        return Err(invalid());
    }
    Ok(Some(signal))
}

pub(crate) fn check_abort<'js>(ctx: &Ctx<'js>, signal: Option<&Object<'js>>) -> Result<()> {
    if let Some(signal) = signal {
        if signal.get::<_, bool>("aborted")? {
            let err = Exception::from_message(ctx.clone(), "The operation was aborted")?;
            err.as_object().set("name", "AbortError")?;
            err.as_object().set("code", "ABORT_ERR")?;
            err.as_object()
                .set("cause", signal.get::<_, Value>("reason")?)?;
            return Err(err.throw());
        }
    }
    Ok(())
}

pub(crate) type ReadOptions<'js> = Opt<Option<Either<String, ReadFileOptions<'js>>>>;
pub(crate) fn read_signal<'a, 'js>(options: &'a ReadOptions<'js>) -> Option<&'a Object<'js>> {
    match options.0.as_ref()?.as_ref()? {
        Either::Right(opts) => opts.signal.as_ref(),
        Either::Left(_) => None,
    }
}

fn check_size(ctx: &Ctx<'_>, size: u64) -> Result<()> {
    if size > i32::MAX as u64 {
        let error: Object = ctx
            .globals()
            .get::<_, rquickjs::Function>("RangeError")?
            .call((format!("File size ({size}) is greater than 2 GiB"),))?;
        error.set("code", "ERR_FS_FILE_TOO_LARGE")?;
        return Err(ctx.throw(error.into_value()));
    }
    Ok(())
}

pub(crate) async fn read_to_end<'js>(
    ctx: &Ctx<'js>,
    file: &mut fs::File,
    path: &str,
    signal: Option<&Object<'js>>,
) -> Result<Vec<u8>> {
    const CHUNK: u64 = 512 * 1024;
    check_abort(ctx, signal)?;
    let size = file.metadata().await.map_or(0, |meta| meta.len());
    check_size(ctx, size)?;
    // The cursor may be near EOF, or the file may be a pipe with no known size.
    let mut bytes = Vec::with_capacity((size.min(8 * 1024 * 1024) + 1) as usize);
    loop {
        check_abort(ctx, signal)?;
        let n = (&mut *file)
            .take(CHUNK)
            .read_to_end(&mut bytes)
            .await
            .map_err(|err| throw_fs_error(ctx, err, "read", path))?;
        check_size(ctx, bytes.len() as u64)?;
        if n < CHUNK as usize {
            break;
        }
    }
    check_abort(ctx, signal)?;
    Ok(bytes)
}

pub async fn read_file<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: ReadOptions<'js>,
) -> Result<Value<'js>> {
    if let Ok(handle) = Class::<crate::FileHandle>::from_value(&path) {
        return handle.try_borrow_mut()?.read_file(ctx, options).await;
    }
    let signal = read_signal(&options);
    check_abort(&ctx, signal)?;
    let bytes = match parse_file_target(&ctx, path)? {
        FileTarget::Fd(fd) => fd_sync::with_fd(&ctx, fd, "read", |entry| {
            let mut buf = Vec::new();
            entry.file.read_to_end(&mut buf)?;
            Ok(buf)
        })?,
        FileTarget::Path(path) => {
            lexe_utils::permissions::ensure_fs_read(&ctx, &path)?;
            let mut file = fs::File::open(&path)
                .await
                .map_err(|err| throw_fs_error(&ctx, err, "open", &path))?;
            read_to_end(&ctx, &mut file, &path, signal).await?
        },
    };

    check_abort(&ctx, signal)?;
    handle_read_file_bytes(&ctx, options, bytes)
}

pub fn read_file_sync<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: ReadOptions<'js>,
) -> Result<Value<'js>> {
    let bytes = match parse_file_target(&ctx, path)? {
        FileTarget::Fd(fd) => fd_sync::with_fd(&ctx, fd, "read", |entry| {
            let mut buf = Vec::new();
            entry.file.read_to_end(&mut buf)?;
            Ok(buf)
        })?,
        FileTarget::Path(path) => {
            lexe_utils::permissions::ensure_fs_read(&ctx, &path)?;
            std::fs::read(&path).map_err(|err| throw_fs_error(&ctx, err, "open", &path))?
        },
    };

    handle_read_file_bytes(&ctx, options, bytes)
}

pub(crate) fn handle_read_file_bytes<'js>(
    ctx: &Ctx<'js>,
    options: ReadOptions<'js>,
    bytes: Vec<u8>,
) -> Result<Value<'js>> {
    let buffer = Buffer(bytes);

    if let Some(options) = options.0.flatten() {
        let encoding = match options {
            Either::Left(encoding) => Some(encoding),
            Either::Right(options) => options.encoding,
        };

        if let Some(encoding) = encoding {
            return buffer
                .to_string(ctx, &encoding)
                .and_then(|s| s.into_js(ctx));
        }
    }

    buffer.into_js(ctx)
}

pub(crate) struct ReadFileOptions<'js> {
    pub signal: Option<Object<'js>>,
    pub encoding: Option<String>,
}

impl<'js> FromJs<'js> for ReadFileOptions<'js> {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let ty_name = value.type_name();
        let obj = value
            .as_object()
            .ok_or(Error::new_from_js(ty_name, "Object"))?;

        let encoding = obj.get_optional::<_, String>("encoding")?;

        Ok(Self {
            encoding,
            signal: signal_from_options(ctx, &value)?,
        })
    }
}
