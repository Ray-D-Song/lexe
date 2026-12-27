// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use rquickjs::{Ctx, Exception, Result, Value};

use std::io;

#[cfg(unix)]
macro_rules! generate_signal_from_str_fn {
    ($($signal:path),*) => {
        pub fn signal_from_str(signal: &str) -> Option<i32> {
            let signal = ["libc::", signal].concat();
            match signal.as_str() {
                $(stringify!($signal) => Some($signal),)*
                _ => None,
            }
        }

        pub fn signal_str_from_i32(signal: i32) -> Option<&'static str> {
            $(if signal == $signal {
                return Some(&stringify!($signal)[6..]);
            })*
            None
        }
    };
}

#[cfg(unix)]
generate_signal_from_str_fn!(
    libc::SIGHUP,
    libc::SIGINT,
    libc::SIGQUIT,
    libc::SIGILL,
    libc::SIGABRT,
    libc::SIGFPE,
    libc::SIGKILL,
    libc::SIGSEGV,
    libc::SIGPIPE,
    libc::SIGALRM,
    libc::SIGTERM,
    libc::SIGCHLD,
    libc::SIGCONT,
    libc::SIGTSTP,
    libc::SIGUSR1,
    libc::SIGUSR2,
    libc::SIGXFSZ,
    libc::SIGWINCH
);

#[cfg(not(unix))]
static WINDOWS_SIGTERM: i32 = -1;

#[cfg(not(unix))]
pub fn signal_from_str(signal: &str) -> Option<i32> {
    match signal {
        "SIGHUP" => Some(1),
        "SIGINT" => Some(2),
        "SIGQUIT" => Some(3),
        "SIGILL" => Some(4),
        "SIGABRT" => Some(6),
        "SIGFPE" => Some(8),
        "SIGKILL" => Some(9),
        "SIGUSR1" => Some(10),
        "SIGSEGV" => Some(11),
        "SIGUSR2" => Some(12),
        "SIGPIPE" => Some(13),
        "SIGALRM" => Some(14),
        "SIGTERM" => Some(15),
        "SIGCHLD" => Some(17),
        "SIGCONT" => Some(18),
        "SIGTSTP" => Some(20),
        "SIGBREAK" => Some(21),
        "SIGXFSZ" => Some(25),
        "SIGWINCH" => Some(28),
        _ => None,
    }
}

pub fn parse_signal(signal: Option<Value<'_>>) -> Result<i32> {
    let Some(val) = signal else {
        #[cfg(unix)]
        return Ok(libc::SIGTERM);
        #[cfg(not(unix))]
        return Ok(WINDOWS_SIGTERM);
    };

    if let Some(num) = val.as_number() {
        let sig = num as i32;
        #[cfg(unix)]
        return Ok(sig);
        // On Windows: 0 checks existence, anything else kills
        #[cfg(not(unix))]
        return Ok(if sig == 0 { 0 } else { WINDOWS_SIGTERM });
    }

    if let Some(str_val) = val.as_string() {
        let s = str_val.to_string()?;

        #[cfg(unix)]
        let mapped_sig = signal_from_str(&s);

        #[cfg(not(unix))]
        let mapped_sig = match s.as_str() {
            "SIGINT" | "SIGTERM" | "SIGKILL" | "SIGQUIT" | "SIGHUP" | "SIGUSR1" => {
                Some(WINDOWS_SIGTERM)
            },
            _ => None,
        };

        return match mapped_sig {
            Some(sig) => Ok(sig),
            None => Err(crate::error::with_code(
                val.ctx(),
                Exception::throw_type(val.ctx(), &format!("Unknown signal: {}", s)),
                "ERR_UNKNOWN_SIGNAL",
            )),
        };
    }

    Err(Exception::throw_type(val.ctx(), "Invalid signal type"))
}

#[cfg(unix)]
pub fn kill_process_raw(pid: u32, signal: i32) -> io::Result<()> {
    // libc::kill returns 0 on success, -1 on error
    // SAFETY: kill is a safe system call as long as the signal value is valid, which is ensured by parse_signal
    if unsafe { libc::kill(pid as i32, signal) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
pub fn kill_process_raw(pid: u32, signal: i32) -> io::Result<()> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};

    // SAFETY: OpenProcess is safe to call with valid parameters, and PROCESS_TERMINATE is a valid access right
    let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if handle == std::ptr::null_mut() {
        return Err(io::Error::last_os_error());
    }

    let result = if signal == 0 {
        Ok(())
    } else {
        // SAFETY: TerminateProcess is safe to call with a valid process handle obtained from OpenProcess
        if unsafe { TerminateProcess(handle, 1) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    };

    // SAFETY: CloseHandle is safe to call with a valid handle obtained from OpenProcess
    unsafe { CloseHandle(handle) };
    result
}

#[cfg(not(any(unix, windows)))]
pub fn kill_process_raw(_pid: u32, _signal: i32) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process signals are not supported on this platform",
    ))
}

pub fn kill(ctx: &Ctx<'_>, pid: i32, signal: i32, missing_ok: bool) -> Result<bool> {
    // Unix kill accepts negative process groups. Signal zero performs the
    // same validation as delivery, including reporting ESRCH.
    kill_process_raw(pid as u32, signal)
        .map(|_| true)
        .or_else(|e| {
            #[cfg(unix)]
            if missing_ok && e.raw_os_error() == Some(libc::ESRCH) {
                return Ok(false);
            }
            Err(e)
        })
        .map_err(|err| {
            #[cfg(unix)]
            if let Some(code) = match err.raw_os_error() {
                Some(libc::ESRCH) => Some("ESRCH"),
                Some(libc::EPERM) => Some("EPERM"),
                Some(libc::EINVAL) => Some("EINVAL"),
                _ => None,
            } {
                if let Ok(ex) = Exception::from_message(ctx.clone(), &format!("kill {code}")) {
                    let _ = ex.as_object().set("code", code);
                    let _ = ex.as_object().set("syscall", "kill");
                    let _ = ex
                        .as_object()
                        .set("errno", -err.raw_os_error().unwrap_or(1));
                    return ex.throw();
                }
            }
            Exception::throw_message(ctx, &err.to_string())
        })
}
