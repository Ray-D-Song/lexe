// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use rquickjs::{Ctx, Error, Exception, Result, Value};
use std::ffi::{CStr, CString};
use std::ptr;

fn as_c_string(ctx: &Ctx<'_>, value: String) -> Result<CString> {
    CString::new(value).map_err(|_| Exception::throw_type(ctx, "String contains NUL bytes"))
}

fn system_error(ctx: &Ctx<'_>, op: &str, err: std::io::Error) -> Error {
    let code = match err.raw_os_error() {
        Some(libc::EPERM) => "EPERM",
        Some(libc::ENOMEM) => "ENOMEM",
        Some(libc::EAGAIN) => "EAGAIN",
        Some(libc::ERANGE) => "ERANGE",
        _ => super::io_error_code(&err),
    };
    let error = || -> Result<Error> {
        let ex = Exception::from_message(ctx.clone(), &format!("{code}, {err}"))?;
        ex.set("code", code)?;
        ex.set("syscall", op)?;
        ex.set("errno", -err.raw_os_error().unwrap_or(1))?;
        Ok(ex.throw())
    };
    error().unwrap_or_else(|e| e)
}

fn missing(ctx: &Ctx<'_>, kind: &str, id: &str) -> Error {
    lexe_utils::error::with_code(
        ctx,
        Exception::throw_message(ctx, &format!("{kind} identifier does not exist: {id}")),
        "ERR_UNKNOWN_CREDENTIAL",
    )
}

// NSS implementations can require more than the typical 16 KiB, e.g. for
// large groups. Copy names before releasing the reentrant lookup's buffer.
fn lookup<T>(
    ctx: &Ctx<'_>,
    op: &str,
    mut read: impl FnMut(*mut libc::c_char, usize) -> (i32, Option<T>),
) -> Result<Option<T>> {
    let mut buf = vec![0u8; 16384];
    loop {
        let (rc, value) = read(buf.as_mut_ptr().cast(), buf.len());
        match rc {
            0 => return Ok(value),
            libc::ERANGE if buf.len() < (1 << 22) => buf.resize(buf.len() * 2, 0),
            _ => return Err(system_error(ctx, op, std::io::Error::from_raw_os_error(rc))),
        }
    }
}

fn group(ctx: &Ctx<'_>, val: Value<'_>) -> Result<libc::gid_t> {
    if let Some(n) = val.as_number() {
        return Ok(n as libc::gid_t);
    }
    let name = val.get::<String>()?;
    let key = as_c_string(ctx, name.clone())?;
    lookup(ctx, "getgrnam", |buf, n| unsafe {
        let mut row = std::mem::MaybeUninit::uninit();
        let mut result = ptr::null_mut();
        let rc = libc::getgrnam_r(key.as_ptr(), row.as_mut_ptr(), buf, n, &mut result);
        (rc, result.as_ref().map(|row| row.gr_gid))
    })?
    .ok_or_else(|| missing(ctx, "Group", &name))
}

fn user(ctx: &Ctx<'_>, val: Value<'_>) -> Result<(libc::uid_t, CString)> {
    let id = val.as_number().map(|v| v as libc::uid_t);
    let key = if id.is_none() {
        Some(as_c_string(ctx, val.get::<String>()?)?)
    } else {
        None
    };
    lookup(ctx, "getpw", |buf, n| unsafe {
        let mut row = std::mem::MaybeUninit::uninit();
        let mut result = ptr::null_mut();
        let rc = if let Some(key) = &key {
            libc::getpwnam_r(key.as_ptr(), row.as_mut_ptr(), buf, n, &mut result)
        } else {
            libc::getpwuid_r(id.unwrap(), row.as_mut_ptr(), buf, n, &mut result)
        };
        (
            rc,
            result
                .as_ref()
                .map(|row| (row.pw_uid, CStr::from_ptr(row.pw_name).to_owned())),
        )
    })?
    .ok_or_else(|| {
        missing(
            ctx,
            "User",
            &key.map(|v| v.to_string_lossy().into_owned())
                .unwrap_or_else(|| id.unwrap().to_string()),
        )
    })
}

fn check(ctx: &Ctx<'_>, op: &str, rc: i32) -> Result<()> {
    if rc != 0 {
        return Err(system_error(ctx, op, std::io::Error::last_os_error()));
    }
    Ok(())
}

pub(super) fn set_id<'js>(ctx: Ctx<'js>, op: String, id: Value<'js>) -> Result<()> {
    super::require_main_thread(&ctx, &op)?;
    let rc = match op.as_str() {
        "setgid" | "setegid" => {
            let gid = group(&ctx, id)?;
            if op == "setgid" {
                unsafe { libc::setgid(gid) }
            } else {
                unsafe { libc::setegid(gid) }
            }
        },
        "setuid" | "seteuid" => {
            let uid = if let Some(n) = id.as_number() {
                n as libc::uid_t
            } else {
                user(&ctx, id)?.0
            };
            if op == "setuid" {
                unsafe { libc::setuid(uid) }
            } else {
                unsafe { libc::seteuid(uid) }
            }
        },
        _ => return Err(Exception::throw_type(&ctx, "Invalid credential operation")),
    };
    check(&ctx, &op, rc)
}

pub(super) fn setgroups<'js>(ctx: Ctx<'js>, groups: Vec<Value<'js>>) -> Result<()> {
    super::require_main_thread(&ctx, "setgroups")?;
    let gids = groups
        .into_iter()
        .map(|g| group(&ctx, g))
        .collect::<Result<Vec<_>>>()?;
    check(&ctx, "setgroups", unsafe {
        libc::setgroups(gids.len() as _, gids.as_ptr())
    })
}

pub(super) fn initgroups<'js>(ctx: Ctx<'js>, id: Value<'js>, extra: Value<'js>) -> Result<()> {
    super::require_main_thread(&ctx, "initgroups")?;
    let gid = group(&ctx, extra)?;
    let (_, name) = user(&ctx, id)?;
    check(&ctx, "initgroups", unsafe {
        libc::initgroups(name.as_ptr(), gid as _)
    })
}

/// Use execve directly, without PATH searching, environment merging or
/// running shutdown handlers. The owning CStrings outlive both pointer arrays.
pub(super) fn execve(
    ctx: Ctx<'_>,
    path: String,
    args: Vec<String>,
    env: Vec<String>,
) -> Result<()> {
    if super::lifecycle::WorkerExit::current(&ctx).is_some() {
        return Err(lexe_utils::error::with_code(
            &ctx,
            Exception::throw_type(&ctx, "process.execve() is not supported in workers"),
            "ERR_WORKER_UNSUPPORTED_OPERATION",
        ));
    }
    lexe_utils::permissions::ensure_child_process(&ctx, &path)?;
    let path = as_c_string(&ctx, path)?;
    let strings = |v: Vec<String>| {
        v.into_iter()
            .map(|s| as_c_string(&ctx, s))
            .collect::<Result<Vec<_>>>()
    };
    let args = strings(args)?;
    let env = strings(env)?;
    let ptrs = |v: &[CString]| {
        v.iter()
            .map(|s| s.as_ptr())
            .chain(std::iter::once(ptr::null()))
            .collect::<Vec<_>>()
    };
    let argv = ptrs(&args);
    let envp = ptrs(&env);
    unsafe { libc::execve(path.as_ptr(), argv.as_ptr(), envp.as_ptr()) };
    Err(system_error(
        &ctx,
        "execve",
        std::io::Error::last_os_error(),
    ))
}
