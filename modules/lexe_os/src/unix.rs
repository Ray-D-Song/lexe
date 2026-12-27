// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{
    ffi::CStr,
    sync::{Arc, Mutex},
};

use libc::{getpriority, setpriority, PRIO_PROCESS};
use once_cell::sync::Lazy;
use rquickjs::{
    prelude::{Opt, Rest},
    Ctx, Exception, IntoJs, Null, Object, Result, Value,
};
use users::{os::unix::UserExt, Groups, Users, UsersCache};

use crate::get_home_dir;

static USER_CACHE: Lazy<Arc<Mutex<UsersCache>>> =
    Lazy::new(|| Arc::new(Mutex::new(UsersCache::new())));

static OS_INFO: Lazy<(String, String, String)> = Lazy::new(uname);
pub static EOL: &str = "\n";
pub static DEV_NULL: &str = "/dev/null";

fn priority_error(ctx: &Ctx<'_>, syscall: &str, errno: i32) -> Result<rquickjs::Error> {
    let code = match errno {
        libc::EACCES => "EACCES",
        libc::EPERM => "EPERM",
        libc::ESRCH => "ESRCH",
        _ => "EINVAL",
    };
    let reason = std::io::Error::from_raw_os_error(errno).to_string();
    let reason = reason
        .split(" (os error")
        .next()
        .unwrap_or(&reason)
        .to_lowercase();
    let error = Exception::from_message(
        ctx.clone(),
        &format!("A system error occurred: {syscall} returned {code} ({reason})"),
    )?;
    let info = Object::new(ctx.clone())?;
    info.set("errno", -errno)?;
    info.set("code", code)?;
    info.set("message", reason)?;
    info.set("syscall", syscall)?;
    let obj = error.as_object();
    obj.set("name", "SystemError")?;
    obj.set("code", "ERR_SYSTEM_ERROR")?;
    obj.set("info", info)?;
    obj.set("errno", -errno)?;
    obj.set("syscall", syscall)?;
    Ok(ctx.throw(error.into_value()))
}

pub fn get_priority(ctx: Ctx<'_>, who: Opt<Value>) -> Result<i32> {
    let pid = crate::pid_arg(&ctx, who.0.as_ref())?;
    // -1 is also a legitimate nice value. Only errno disambiguates it.
    errno::set_errno(errno::Errno(0));
    let priority = unsafe { getpriority(PRIO_PROCESS, pid) };
    let errno = errno::errno().0;
    if priority == -1 && errno != 0 {
        return Err(priority_error(&ctx, "uv_os_getpriority", errno)?);
    }
    Ok(priority)
}

pub fn set_priority(ctx: Ctx<'_>, args: Rest<Value>) -> Result<()> {
    let (pid, priority) = crate::priority_args(&ctx, &args.0)?;
    if unsafe { setpriority(PRIO_PROCESS, pid, priority) } == -1 {
        return Err(priority_error(&ctx, "uv_os_setpriority", errno::errno().0)?);
    }
    Ok(())
}

pub fn get_type() -> &'static str {
    &OS_INFO.0
}

pub fn get_user_info<'js>(ctx: Ctx<'js>, _options: Opt<Value>) -> Result<Object<'js>> {
    let cache = USER_CACHE.lock().unwrap();

    let obj = Object::new(ctx.clone())?;

    let uid = cache.get_current_uid();
    obj.set("uid", uid)?;
    obj.set("gid", cache.get_current_gid())?;

    let (username, shell) = if let Some(user) = cache.get_user_by_uid(uid) {
        (
            user.name().to_str().into_js(&ctx)?,
            user.shell().to_str().into_js(&ctx)?,
        )
    } else {
        (Null.into_js(&ctx)?, Null.into_js(&ctx)?)
    };
    obj.set("username", username)?;
    obj.set("homedir", get_home_dir(ctx.clone()))?;
    obj.set("shell", shell)?;
    Ok(obj)
}

pub fn get_release() -> &'static str {
    &OS_INFO.1
}

pub fn get_version() -> &'static str {
    &OS_INFO.2
}

fn uname() -> (String, String, String) {
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: `info` is a valid pointer to a `libc::utsname` struct.
    let res = unsafe { libc::uname(info.as_mut_ptr()) };
    if res != 0 {
        return (String::new(), String::new(), String::new());
    }
    // SAFETY: `uname` returns 0 on success and info is initialized.
    let info = unsafe { info.assume_init() };
    (
        // SAFETY: `info.sysname` is a valid NUL-terminated pointer.
        unsafe {
            CStr::from_ptr(info.sysname.as_ptr())
                .to_string_lossy()
                .into_owned()
        },
        // SAFETY: `info.release` is a valid NUL-terminated pointer.
        unsafe {
            CStr::from_ptr(info.release.as_ptr())
                .to_string_lossy()
                .into_owned()
        },
        // SAFETY: `info.version` is a valid NUL-terminated pointer.
        unsafe {
            CStr::from_ptr(info.version.as_ptr())
                .to_string_lossy()
                .into_owned()
        },
    )
}
