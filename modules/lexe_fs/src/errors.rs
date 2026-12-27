// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::io;

use lexe_async_hooks::NativeRequest;

use rquickjs::{function::Args, Ctx, Exception, Function, Null, Result, Value};

pub fn io_error_code(err: &io::Error) -> &'static str {
    // Windows and Unix disagree on which `ErrorKind` an invalid descriptor
    // maps to, so the platform code wins when it is `EBADF`.
    #[cfg(unix)]
    if let Some(raw) = err.raw_os_error() {
        match raw {
            libc::EPERM => return "EPERM",
            libc::EBUSY => return "EBUSY",
            libc::EBADF => return "EBADF",
            libc::ELOOP => return "ELOOP",
            libc::ENOTEMPTY => return "ENOTEMPTY",
            libc::EXDEV => return "EXDEV",
            libc::EMFILE => return "EMFILE",
            libc::ENFILE => return "ENFILE",
            libc::EROFS => return "EROFS",
            libc::ENAMETOOLONG => return "ENAMETOOLONG",
            libc::ESPIPE => return "ESPIPE",
            libc::EFBIG => return "EFBIG",
            libc::ENODEV => return "ENODEV",
            libc::ENXIO => return "ENXIO",
            libc::ENOSPC => return "ENOSPC",
            libc::ENOSYS => return "ENOSYS",
            #[allow(unreachable_patterns)]
            libc::ENOTSUP | libc::EOPNOTSUPP => return "ENOTSUP",
            _ => {},
        }
    }
    #[cfg(windows)]
    if err.raw_os_error() == Some(6) || err.raw_os_error() == Some(9) {
        return "EBADF";
    }
    match err.kind() {
        io::ErrorKind::NotFound => "ENOENT",
        io::ErrorKind::PermissionDenied => "EACCES",
        io::ErrorKind::AlreadyExists => "EEXIST",
        io::ErrorKind::InvalidInput => "EINVAL",
        io::ErrorKind::TimedOut => "ETIMEDOUT",
        io::ErrorKind::Interrupted => "EINTR",
        io::ErrorKind::WouldBlock => "EAGAIN",
        io::ErrorKind::IsADirectory => "EISDIR",
        io::ErrorKind::NotADirectory => "ENOTDIR",
        io::ErrorKind::BrokenPipe => "EPIPE",
        io::ErrorKind::ConnectionRefused => "ECONNREFUSED",
        io::ErrorKind::ConnectionReset => "ECONNRESET",
        io::ErrorKind::ConnectionAborted => "ECONNABORTED",
        io::ErrorKind::NotConnected => "ENOTCONN",
        io::ErrorKind::AddrInUse => "EADDRINUSE",
        io::ErrorKind::AddrNotAvailable => "EADDRNOTAVAIL",
        io::ErrorKind::OutOfMemory => "ENOMEM",
        io::ErrorKind::WriteZero => "EIO",
        // `EBADF` has no stable `ErrorKind` on all platforms; the raw code is
        // checked above so a closed or write-only descriptor reports what Node
        // reports instead of `UNKNOWN`.
        io::ErrorKind::Unsupported => "EBADF",
        io::ErrorKind::UnexpectedEof => "EOF",
        _ => "UNKNOWN",
    }
}

pub fn create_fs_error<'js>(
    ctx: &Ctx<'js>,
    err: io::Error,
    syscall: &str,
    path: &str,
) -> Result<Exception<'js>> {
    let code = io_error_code(&err);
    let description = match code {
        "ENOENT" => "no such file or directory".to_owned(),
        "EISDIR" => "illegal operation on a directory".to_owned(),
        "EEXIST" => "file already exists".to_owned(),
        "EFBIG" => "file too large".to_owned(),
        "ENOTDIR" => "not a directory".to_owned(),
        _ => err.to_string(),
    };
    let message = format!("{code}: {description}, {syscall} '{path}'");
    let exception = lexe_utils::error::system_error(ctx, &message)?;
    exception.as_object().set("code", code)?;
    if let Some(errno) = err.raw_os_error() {
        exception.as_object().set("errno", -errno)?;
    }
    exception.as_object().set("path", path)?;
    exception.as_object().set("syscall", syscall)?;
    Ok(exception)
}

pub fn throw_fs_error(ctx: &Ctx<'_>, err: io::Error, syscall: &str, path: &str) -> rquickjs::Error {
    match create_fs_error(ctx, err, syscall, path) {
        Ok(exception) => exception.throw(),
        Err(error) => error,
    }
}

/// Keep the initiating async resource alive across native I/O. Completion
/// is already asynchronous, so report a thrown callback in that same scope.
pub(crate) struct FsCallback<'js> {
    request: NativeRequest<'js>,
    callback: Function<'js>,
}

impl<'js> FsCallback<'js> {
    pub(crate) fn new(ctx: &Ctx<'js>, callback: Function<'js>) -> Result<Self> {
        Ok(Self {
            request: NativeRequest::new(ctx, "FSREQCALLBACK")?,
            callback,
        })
    }

    pub(crate) fn finish(
        self,
        ctx: &Ctx<'js>,
        outcome: std::result::Result<Value<'js>, Exception<'js>>,
    ) -> Result<()> {
        let _scope = self.request.enter()?;
        let result = match outcome {
            Ok(value) => self.callback.call::<_, ()>((Null, value)),
            Err(error) => self.callback.call::<_, ()>((error,)),
        };
        if let Err(err) = result {
            lexe_context::report_callback_error(ctx, rquickjs::CaughtError::from_error(ctx, err));
        }
        Ok(())
    }
}

/// Schedule an error-first fs callback on the next job (not the current JS stack).
///
/// Success with a value: `callback(null, result)`.
/// Void success: `callback(null)`.
/// Failure: `callback(error)`.
pub fn defer_fs_callback<'js>(
    ctx: &Ctx<'js>,
    callback: Function<'js>,
    error: Option<Exception<'js>>,
    result: Option<Value<'js>>,
) -> Result<()> {
    match (error, result) {
        (Some(err), _) => {
            let mut args = Args::new(ctx.clone(), 1);
            args.push_arg(err.into_object())?;
            callback.defer_arg(args)?;
        },
        (None, Some(value)) => {
            let mut args = Args::new(ctx.clone(), 2);
            args.push_arg(Null)?;
            args.push_arg(value)?;
            callback.defer_arg(args)?;
        },
        (None, None) => {
            let mut args = Args::new(ctx.clone(), 1);
            args.push_arg(Null)?;
            callback.defer_arg(args)?;
        },
    }
    Ok(())
}

/// Schedule a 3-argument Node fs callback `callback(null, v1, v2)` on the next job.
///
/// Uses a JS `queueMicrotask` trampoline rather than `Function::defer_arg`
/// because rquickjs's stack-arg builder panics on >2 deferred arguments.
pub fn defer_fs_callback_2<'js>(
    ctx: &Ctx<'js>,
    callback: Function<'js>,
    v1: Value<'js>,
    v2: Value<'js>,
) -> Result<()> {
    let globals = ctx.globals();
    let defer_fn: Function<'js> = if let Ok(f) = globals.get::<_, Function<'js>>("__lexeFsDefer2") {
        f
    } else {
        let f: Function<'js> =
            ctx.eval("(function(cb, a, b) { queueMicrotask(() => cb(null, a, b)); })")?;
        let _ = globals.prop(
            "__lexeFsDefer2",
            rquickjs::object::Property::from(f.clone())
                .configurable()
                .writable(),
        );
        f
    };
    defer_fn.call::<_, ()>((callback, v1, v2))
}
