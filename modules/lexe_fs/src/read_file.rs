// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::io::Read;

use lexe_async_hooks::NativeRequest;
use lexe_buffer::Buffer;
use lexe_context::CtxExtension;
use lexe_encoding::NodeEncoding;
use lexe_utils::primordials::{BasePrimordials, Primordial};
use rquickjs::{function::Opt, Class, Coerced, Ctx, Error, FromJs, IntoJs, Object, Result, Value};
use tokio::{fs, io::AsyncReadExt};

use crate::errors::throw_fs_error;
use crate::fd_sync;
use crate::realpath::file_path as path_from_value;

pub(crate) enum FileTarget {
    Fd(fd_sync::FdRef),
    Path(std::path::PathBuf),
}

pub(crate) fn parse_file_target<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
    op: &str,
) -> Result<FileTarget> {
    if value.is_number() {
        return crate::validate::fd(ctx, &value)
            .map(|fd| FileTarget::Fd(fd_sync::FdRef::new(fd, op)));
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
        lexe_utils::error::invalid_arg_with_expectation(
            ctx,
            "options.signal",
            "an instance of AbortSignal",
            Some(&signal),
        )
    };
    let object = signal.as_object().ok_or_else(invalid)?;
    // Validation only checks for the property. Read the live value when
    // a cancellable operation checks for an abort, never just to parse options.
    if signal.is_function() || !object.contains_key("aborted")? {
        return Err(invalid());
    }
    Ok(Some(object.clone()))
}

pub(crate) fn check_abort<'js>(ctx: &Ctx<'js>, signal: Option<&Object<'js>>) -> Result<()> {
    if let Some(signal) = signal {
        if signal.get::<_, Coerced<bool>>("aborted")?.0 {
            let err: Object = BasePrimordials::get(ctx)?
                .constructor_error
                .construct(("The operation was aborted",))?;
            err.set("name", "AbortError")?;
            err.set("code", "ABORT_ERR")?;
            err.set("cause", signal.get::<_, Value>("reason")?)?;
            return Err(ctx.throw(err.into_value()));
        }
    }
    Ok(())
}

pub(crate) type ReadOptions<'js> = Opt<Option<ReadFileOptions<'js>>>;
pub(crate) fn read_signal<'a, 'js>(options: &'a ReadOptions<'js>) -> Option<&'a Object<'js>> {
    options.0.as_ref()?.as_ref()?.signal.as_ref()
}

fn open_options(
    ctx: &Ctx<'_>,
    path: &std::path::Path,
    options: &ReadOptions<'_>,
) -> Result<std::fs::OpenOptions> {
    let flag = options
        .0
        .as_ref()
        .and_then(Option::as_ref)
        .and_then(|opts| opts.flag.clone());
    let (options, _) = crate::open::build_std_open_options(ctx, path, Opt(flag), Opt(None))?;
    Ok(options)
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
    read_chunks(ctx, file, path, signal, &mut None).await
}

async fn read_chunks<'js>(
    ctx: &Ctx<'js>,
    file: &mut fs::File,
    path: &str,
    signal: Option<&Object<'js>>,
    request: &mut Option<NativeRequest<'js>>,
) -> Result<Vec<u8>> {
    const CHUNK: u64 = 512 * 1024;
    check_abort(ctx, signal)?;
    let meta = crate::trace::request("fstat");
    let size = file.metadata().await.map_or(0, |meta| meta.len());
    drop(meta);
    check_size(ctx, size)?;
    // The cursor may be near EOF, or the file may be a pipe with no known size.
    let mut bytes = Vec::with_capacity((size.min(8 * 1024 * 1024) + 1) as usize);
    loop {
        check_abort(ctx, signal)?;
        if let Some(req) = request {
            req.advance("FSREQCALLBACK")?;
        }
        let _read = crate::trace::request("read");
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

pub(crate) fn parse_read_options<'js>(
    ctx: &Ctx<'js>,
    options: Opt<Value<'js>>,
) -> Result<ReadOptions<'js>> {
    Ok(Opt(options
        .0
        .map(|value| Option::<ReadFileOptions>::from_js(ctx, value))
        .transpose()?))
}

// Only the callback and synchronous forms accept raw numeric descriptors.
// Promise APIs accept FileHandles, which track their own lifetime.
pub async fn read_file<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    if let Ok(handle) = Class::<crate::FileHandle>::from_value(&path) {
        return handle.try_borrow_mut()?.read_file(ctx, options).await;
    }
    let options = parse_read_options(&ctx, options)?;
    let target = FileTarget::Path(path_from_value(&ctx, path)?);
    execute_read(ctx, target, options, &mut None).await
}

pub fn read_callback<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Value<'js>,
    callback: rquickjs::Function<'js>,
) -> Result<()> {
    let options = parse_read_options(&ctx, Opt(Some(options)))?;
    let target = parse_file_target(&ctx, path, "read")?;
    let mut request = Some(NativeRequest::new(&ctx, "FSREQCALLBACK")?);
    ctx.clone().spawn_exit_simple(async move {
        let result = execute_read(ctx.clone(), target, options, &mut request).await;
        let error = match result {
            Err(Error::Exception) => Some(ctx.catch()),
            Err(err) => return Err(err),
            Ok(_) => None,
        };
        // Dropping a Tokio file completes the close synchronously. When
        // hooks observe the previous read, deliver close after its destroy
        // checkpoint, just as for separate asynchronous I/O completions.
        if lexe_async_hooks::has_pending_destroy_hooks(&ctx) {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let resume = rquickjs::Function::new(
                ctx.clone(),
                rquickjs::function::OnceFn::new(move || {
                    let _ = tx.send(());
                }),
            )?;
            lexe_utils::ctx::enqueue_host_job(ctx.clone(), resume, true)?;
            if rx.await.is_err() {
                return Ok(());
            }
        }
        let _scope = request.as_ref().map(NativeRequest::enter).transpose()?;
        let completion = match result {
            Ok(value) => callback.call::<_, ()>((rquickjs::Null, value)),
            Err(_) => callback.call::<_, ()>((error,)),
        };
        if let Err(err) = completion {
            lexe_context::report_callback_error(&ctx, rquickjs::CaughtError::from_error(&ctx, err));
        }
        Ok(())
    });
    Ok(())
}

async fn execute_read<'js>(
    ctx: Ctx<'js>,
    target: FileTarget,
    options: ReadOptions<'js>,
    request: &mut Option<NativeRequest<'js>>,
) -> Result<Value<'js>> {
    let signal = read_signal(&options);
    check_abort(&ctx, signal)?;
    let bytes = match target {
        FileTarget::Fd(fd) => {
            let _event = crate::trace::request("read");
            fd.blocking(&ctx, "read", |mut file| {
                let mut buf = Vec::new();
                file.read_to_end(&mut buf)?;
                Ok(buf)
            })
            .await?
        },
        FileTarget::Path(path) => {
            let options = open_options(&ctx, &path, &options)?;
            let open = crate::trace::request("open");
            let mut file = fs::OpenOptions::from(options)
                .open(&path)
                .await
                .map_err(|err| throw_fs_error(&ctx, err, "open", &path.to_string_lossy()))?;
            drop(open);
            // Opening, fstat, each bounded read, and closing are separate
            // requests. A caller-owned descriptor is never closed here.
            if let Some(req) = request.as_mut() {
                req.advance("FSREQCALLBACK")?;
            }
            let result =
                read_chunks(&ctx, &mut file, &path.to_string_lossy(), signal, request).await;
            if let Some(req) = request.as_mut() {
                let error = if matches!(result, Err(Error::Exception)) {
                    Some(ctx.catch())
                } else {
                    None
                };
                req.advance("FSREQCALLBACK")?;
                let _close = crate::trace::request("close");
                drop(file);
                if let Some(error) = error {
                    return Err(ctx.throw(error));
                }
            } else {
                let _close = crate::trace::request("close");
                drop(file);
            }
            result?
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
    let bytes = match parse_file_target(&ctx, path, "read")? {
        FileTarget::Fd(fd) => fd.with(&ctx, "read", |entry| {
            let _read = crate::trace::sync("fs.sync.read");
            let mut buf = Vec::new();
            (&entry.file).read_to_end(&mut buf)?;
            Ok(buf)
        })?,
        FileTarget::Path(path) => {
            let open = crate::trace::sync("fs.sync.open");
            let mut file = open_options(&ctx, &path, &options)?
                .open(&path)
                .map_err(|err| {
                    crate::errors::sync_error(
                        &ctx,
                        err,
                        "open",
                        &path.to_string_lossy(),
                        "readFileSync",
                    )
                })?;
            drop(open);
            let meta = crate::trace::sync("fs.sync.fstat");
            let size = file.metadata().map_or(0, |meta| meta.len());
            drop(meta);
            check_size(&ctx, size)?;
            let mut buf = Vec::with_capacity(size.min(8 * 1024 * 1024) as usize);
            let read = crate::trace::sync("fs.sync.read");
            file.read_to_end(&mut buf).map_err(|err| {
                crate::errors::sync_error(
                    &ctx,
                    err,
                    "read",
                    &path.to_string_lossy(),
                    "readFileSync",
                )
            })?;
            drop(read);
            let _close = crate::trace::sync("fs.sync.close");
            drop(file);
            buf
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

    if let Some(encoding) = options.0.flatten().and_then(|opts| opts.encoding) {
        return buffer.to_string(ctx, &encoding)?.into_js(ctx);
    }
    buffer.into_js(ctx)
}

pub(crate) struct ReadFileOptions<'js> {
    signal: Option<Object<'js>>,
    encoding: Option<String>,
    flag: Option<Value<'js>>,
}

impl<'js> FromJs<'js> for ReadFileOptions<'js> {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let (encoding, flag) = if let Some(text) = value.as_string() {
            (Some(text.to_string()?), None)
        } else {
            let obj = value
                .as_object()
                .ok_or_else(|| Error::new_from_js(value.type_name(), "Object"))?;
            (obj.get::<_, Option<String>>("encoding")?, obj.get("flag")?)
        };
        // Validate before opening a path with a potentially destructive flag
        // or advancing the shared cursor of an existing descriptor.
        let encoding = encoding.filter(|s| !s.is_empty());
        if let Some(label) = &encoding {
            if label != "buffer" && NodeEncoding::parse(label).is_none() {
                return Err(fd_sync::throw_invalid_arg_value(
                    ctx,
                    &format!("The argument 'encoding' is invalid. Received '{label}'"),
                ));
            }
        }
        Ok(Self {
            encoding,
            flag,
            signal: signal_from_options(ctx, &value)?,
        })
    }
}
