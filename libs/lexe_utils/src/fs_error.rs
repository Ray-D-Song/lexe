// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::io;

use rquickjs::{Ctx, Exception, Result};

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
    create_path_error(ctx, err, syscall, path, None)
}

fn create_path_error<'js>(
    ctx: &Ctx<'js>,
    err: io::Error,
    syscall: &str,
    path: &str,
    dest: Option<&str>,
) -> Result<Exception<'js>> {
    let code = io_error_code(&err);
    let description = match code {
        "ENOENT" => "no such file or directory".to_owned(),
        "EISDIR" => "illegal operation on a directory".to_owned(),
        "EEXIST" => "file already exists".to_owned(),
        "EFBIG" => "file too large".to_owned(),
        "EINVAL" => "invalid argument".to_owned(),
        "ENOTEMPTY" => "directory not empty".to_owned(),
        "EACCES" => "permission denied".to_owned(),
        "EPERM" => "operation not permitted".to_owned(),
        "EBADF" => "bad file descriptor".to_owned(),
        "ELOOP" => "too many symbolic links encountered".to_owned(),
        "EXDEV" => "cross-device link not permitted".to_owned(),
        "ENOSPC" => "no space left on device".to_owned(),
        "EBUSY" => "resource busy or locked".to_owned(),
        "ENAMETOOLONG" => "name too long".to_owned(),
        "EROFS" => "read-only file system".to_owned(),
        "ENOTDIR" => "not a directory".to_owned(),
        _ => err.to_string(),
    };
    let mut message = format!("{code}: {description}, {syscall} '{path}'");
    if let Some(dest) = dest {
        message.push_str(" -> '");
        message.push_str(dest);
        message.push('\'');
    }
    let exception = crate::error::system_error(ctx, &message)?;
    if let Some(errno) = err.raw_os_error() {
        exception.as_object().set("errno", -errno)?;
    }
    exception.as_object().set("code", code)?;
    exception.as_object().set("syscall", syscall)?;
    exception.as_object().set("path", path)?;
    if let Some(dest) = dest {
        exception.as_object().set("dest", dest)?;
    }
    Ok(exception)
}

pub fn throw_fs_dest_error(
    ctx: &Ctx<'_>,
    err: io::Error,
    syscall: &str,
    path: &str,
    dest: &str,
) -> rquickjs::Error {
    match create_path_error(ctx, err, syscall, path, Some(dest)) {
        Ok(exception) => exception.throw(),
        Err(error) => error,
    }
}

pub fn throw_fs_error(ctx: &Ctx<'_>, err: io::Error, syscall: &str, path: &str) -> rquickjs::Error {
    match create_fs_error(ctx, err, syscall, path) {
        Ok(exception) => exception.throw(),
        Err(error) => error,
    }
}
