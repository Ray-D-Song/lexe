// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::path::PathBuf;

use crate::errors::throw_fs_error;
use crate::fd_sync::throw_invalid_arg_value;
use lexe_utils::result::ResultExt;
use rquickjs::{function::Opt, Ctx, Result, Value};
use tokio::fs::OpenOptions;

use super::file_handle::{crt_flags, FileHandle};

fn parse_open_mode(ctx: &Ctx<'_>, mode: Opt<Value<'_>>) -> Result<u32> {
    match mode.0 {
        Some(value) if !value.is_undefined() && !value.is_null() => {
            crate::validate::mode(ctx, &value)
        },
        _ => Ok(0o666),
    }
}

#[cfg(unix)]
mod flags {
    pub use libc::{
        O_ACCMODE, O_APPEND, O_CREAT, O_EXCL, O_RDONLY, O_RDWR, O_SYNC, O_TRUNC, O_WRONLY,
    };
}
#[cfg(not(unix))]
mod flags {
    pub use super::crt_flags::{O_APPEND, O_RDONLY, O_RDWR, O_WRONLY};
    pub const O_ACCMODE: i32 = 3;
    pub const O_CREAT: i32 = 256;
    pub const O_TRUNC: i32 = 512;
    pub const O_EXCL: i32 = 1024;
    pub const O_SYNC: i32 = 0;
}

pub(crate) fn named_flags(name: &str) -> Option<i32> {
    use flags::*;
    Some(match name {
        "r" => O_RDONLY,
        "rs" | "sr" => O_RDONLY | O_SYNC,
        "r+" => O_RDWR,
        "rs+" | "sr+" => O_RDWR | O_SYNC,
        "w" => O_TRUNC | O_CREAT | O_WRONLY,
        "wx" | "xw" => O_TRUNC | O_CREAT | O_WRONLY | O_EXCL,
        "w+" => O_TRUNC | O_CREAT | O_RDWR,
        "wx+" | "xw+" => O_TRUNC | O_CREAT | O_RDWR | O_EXCL,
        "a" => O_APPEND | O_CREAT | O_WRONLY,
        "ax" | "xa" => O_APPEND | O_CREAT | O_WRONLY | O_EXCL,
        "as" | "sa" => O_APPEND | O_CREAT | O_WRONLY | O_SYNC,
        "a+" => O_APPEND | O_CREAT | O_RDWR,
        "ax+" | "xa+" => O_APPEND | O_CREAT | O_RDWR | O_EXCL,
        "as+" | "sa+" => O_APPEND | O_CREAT | O_RDWR | O_SYNC,
        _ => return None,
    })
}

pub(crate) fn string_to_flags(ctx: &Ctx<'_>, value: Opt<Value<'_>>) -> Result<i32> {
    let Some(v) = value.0.filter(|v| !v.is_undefined() && !v.is_null()) else {
        return Ok(flags::O_RDONLY);
    };
    if let Some(name) = v.as_string() {
        let name = name.to_string()?;
        return named_flags(&name).ok_or_else(|| {
            throw_invalid_arg_value(
                ctx,
                &format!("The argument 'flags' is invalid. Received '{name}'"),
            )
        });
    }
    if v.is_number() {
        let n = crate::validate::integer(ctx, &v, "flags", i32::MIN as f64, u32::MAX as f64)?;
        return Ok((n as i64) as i32);
    }
    let received = v
        .as_bool()
        .map(|v| v.to_string())
        .unwrap_or_else(|| v.type_of().as_str().to_owned());
    Err(throw_invalid_arg_value(
        ctx,
        &format!("The argument 'flags' is invalid. Received {received}"),
    ))
}

pub(crate) fn crt_access(bits: i32) -> Option<i32> {
    use flags::*;
    let access = match bits & O_ACCMODE {
        O_RDONLY => crt_flags::O_RDONLY,
        O_WRONLY => crt_flags::O_WRONLY,
        O_RDWR => crt_flags::O_RDWR,
        _ => return None,
    };
    let append = if bits & O_APPEND != 0 {
        crt_flags::O_APPEND
    } else {
        0
    };
    Some(access | append | crt_flags::O_BINARY)
}

fn configure_flags(
    ctx: &Ctx<'_>,
    bits: i32,
    options: &mut std::fs::OpenOptions,
) -> Result<(bool, bool, i32)> {
    use flags::*;
    let access = bits & O_ACCMODE;
    let crt = crt_access(bits).ok_or_else(|| {
        throw_invalid_arg_value(
            ctx,
            &format!("The argument 'flags' is invalid. Received {bits}"),
        )
    })?;
    let read = access != O_WRONLY;
    let write = access != O_RDONLY;
    options.read(read).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Preserve all non-access flags, including O_SYNC and O_NOFOLLOW.
        // OpenOptions::append would turn O_RDONLY | O_APPEND into a writer.
        options.custom_flags(bits & !O_ACCMODE);
    }
    #[cfg(not(unix))]
    {
        if bits & O_APPEND != 0 && write {
            options.append(true);
        }
        if bits & O_CREAT != 0 {
            if bits & O_EXCL != 0 {
                options.create_new(true);
            } else {
                options.create(true);
            }
        }
        if bits & O_TRUNC != 0 {
            options.truncate(true);
        }
    }
    let may_modify = write || bits & (O_CREAT | O_TRUNC) != 0;
    Ok((read, may_modify, crt))
}

/// Shared flag/mode parsing and permission enforcement for `fs.promises.open` and `fs.openSync`.
pub(crate) fn build_std_open_options(
    ctx: &Ctx<'_>,
    path: &std::path::Path,
    flags: Opt<Value<'_>>,
    mode: Opt<Value<'_>>,
) -> Result<(std::fs::OpenOptions, i32)> {
    let mut options = std::fs::OpenOptions::new();
    let bits = string_to_flags(ctx, flags)?;
    let (needs_read, needs_write, crt) = configure_flags(ctx, bits, &mut options)?;
    let parsed_mode = parse_open_mode(ctx, mode)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(parsed_mode);
    }
    #[cfg(not(unix))]
    {
        let _ = parsed_mode;
    }

    if needs_read {
        crate::realpath::authorize(ctx, path, false)?;
    }
    if needs_write {
        crate::realpath::authorize(ctx, path, true)?;
    }

    Ok((options, crt))
}

pub async fn open<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    flags: Opt<Value<'js>>,
    mode: Opt<Value<'js>>,
) -> Result<rquickjs::Class<'js, FileHandle>> {
    let _event = crate::trace::request("open");
    let file = prepare_open(&ctx, path, flags, mode)?
        .execute(ctx.clone())
        .await?;
    crate::file_transfer::wrap(&ctx, file)
}

pub fn open_callback<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    flags: Opt<Value<'js>>,
    mode: Opt<Value<'js>>,
) -> Result<rquickjs::Promise<'js>> {
    let open = prepare_open(&ctx, path, flags, mode)?;
    let js = ctx.clone();
    let rt = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    let active = lexe_utils::event_loop::EventLoopRef::new_referenced_named(
        lexe_utils::event_loop::rt_key_from_ptr(rt.cast()),
        "FSReqCallback",
    );
    // Callback open transfers ownership of a raw fd to the caller. A JS
    // FileHandle kept in this isolate would close it on GC even on opt-out.
    rquickjs::Promise::wrap_future(&ctx, async move {
        let _active = active;
        let _event = crate::trace::request("open");
        let file = open
            .options
            .open(&open.path)
            .await
            .map_err(|err| throw_fs_error(&js, err, "open", &open.path.to_string_lossy()))?;
        crate::fd_sync::register_raw(&js, file.into_std().await, open.path, open.crt)
    })
}

struct Open {
    path: PathBuf,
    options: OpenOptions,
    crt: i32,
}

fn prepare_open<'js>(
    ctx: &Ctx<'js>,
    path: Value<'js>,
    flags: Opt<Value<'js>>,
    mode: Opt<Value<'js>>,
) -> Result<Open> {
    let path = crate::realpath::file_path(ctx, path)?;
    let (options, crt) = build_std_open_options(ctx, &path, flags, mode)?;
    Ok(Open {
        path,
        options: options.into(),
        crt,
    })
}

impl Open {
    async fn execute(self, ctx: Ctx<'_>) -> Result<FileHandle> {
        let Self {
            path: path_buf,
            options,
            crt,
        } = self;
        let file = options
            .open(&path_buf)
            .await
            .map_err(|err| throw_fs_error(&ctx, err, "open", &path_buf.to_string_lossy()))?;

        FileHandle::new_with_crt_flags(file, path_buf, crt).or_throw_msg(&ctx, "Cannot open file")
    }
}

#[cfg(test)]
mod tests {
    use lexe_buffer as buffer;
    use lexe_test::{call_test, given_file, test_async_with, ModuleEvaluator};

    use crate::FsPromisesModule;

    #[cfg(unix)]
    #[tokio::test]
    async fn synchronous_open_flags_reach_the_kernel() {
        use std::os::fd::AsRawFd;
        let path = given_file("open modes").await;
        test_async_with(|ctx| {
            Box::pin(async move {
                for (name, access, append) in [
                    ("rs", libc::O_RDONLY, false),
                    ("sr+", libc::O_RDWR, false),
                    ("as", libc::O_WRONLY, true),
                    ("sa+", libc::O_RDWR, true),
                ] {
                    let mut opts = std::fs::OpenOptions::new();
                    super::configure_flags(&ctx, super::named_flags(name).unwrap(), &mut opts)
                        .unwrap();
                    let file = opts.open(&path).unwrap();
                    // SAFETY: file owns a live descriptor throughout this non-mutating call.
                    let actual = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
                    assert_ne!(actual, -1);
                    assert_eq!(actual & libc::O_ACCMODE, access);
                    assert_eq!(actual & libc::O_SYNC, libc::O_SYNC);
                    assert_eq!(actual & libc::O_APPEND != 0, append);
                }
                std::fs::remove_file(path).unwrap();
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_file_handle_read() {
        let path = given_file("Hello World")
            .await
            .to_string_lossy()
            .to_string();
        let path_1 = path.clone();

        test_async_with(|ctx| {
            Box::pin(async move {
                buffer::init(&ctx).unwrap();
                ModuleEvaluator::eval_rust::<FsPromisesModule>(ctx.clone(), "fs/promises")
                    .await
                    .unwrap();

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test",
                    r#"
                        import { open } from 'fs/promises';

                        export async function test(path) {
                            let filehandle = null;
                            try {
                                filehandle = await open(path, 'r+');
                                let { buffer } = await filehandle.read();
                                return Array.from(buffer);
                            } finally {
                                await filehandle?.close();
                            }
                        }
                    "#,
                )
                .await
                .unwrap();

                let result = call_test::<Vec<u8>, _>(&ctx, &module, (path_1,)).await;

                assert!(result.starts_with(b"Hello World"));
            })
        })
        .await;

        tokio::fs::remove_file(path).await.unwrap();
    }
}
