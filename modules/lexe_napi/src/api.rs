// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::ptr;
use std::ptr::NonNull;

use rquickjs::function::{MutFn, Rest, This};
use rquickjs::qjs::{self, JSValue};
use rquickjs::{Ctx, Function, Result as JsResult, Value};

use crate::env::Env;
use crate::external::{create_external_object, get_external_pointer, is_external_object};
use crate::js_helpers::{
    napi_to_js_typedarray_type, new_float64, new_int32, new_int64, new_uint32, to_uint32,
    wrap_arraybuffer_as_buffer,
};
use crate::types::*;
use crate::value::{
    bytes_from_js, cstr_from_js, napi_value_for_slot, string_from_bytes, string_from_cstr,
    value_to_napi_borrowed, value_to_napi_owned,
};

thread_local! {
    static PENDING_MODULE: RefCell<Option<napi_module>> = const { RefCell::new(None) };
}

/// Stable C string for `napi_node_version.release` (must outlive the process).
static NODE_RELEASE: &[u8] = b"node\0";

#[repr(transparent)]
struct StaticNodeVersion(napi_node_version);
// SAFETY: only contains POD + a pointer into static `NODE_RELEASE`.
unsafe impl Sync for StaticNodeVersion {}

static NODE_VERSION: StaticNodeVersion = StaticNodeVersion(napi_node_version {
    major: 24,
    minor: 3,
    patch: 0,
    release: NODE_RELEASE.as_ptr().cast(),
});

fn with_env<F, R>(env: napi_env, f: F) -> R
where
    F: FnOnce(&mut Env) -> R,
{
    let env_ref = unsafe { Env::from_napi_env(env) };
    drain_driver_jobs(env_ref);
    if crate::gc_hook::has_pending_finalizers() {
        crate::gc_hook::drain_pending_finalizers(env_ref);
    }
    let result = f(env_ref);
    drain_driver_jobs(env_ref);
    if crate::gc_hook::has_pending_finalizers() {
        crate::gc_hook::drain_pending_finalizers(env_ref);
    }
    result
}

fn drain_driver_jobs(env: &mut Env) {
    if let Some(driver) = env.driver.clone() {
        if driver.should_ensure_loop() {
            driver.ensure_loop(env);
        }
        driver.drain_ready_jobs(env);
    }
    if crate::async_work::has_pending_tsfn() {
        crate::async_work::drain_threadsafe_functions(env.as_napi_env());
    }
}

/// Called from the event loop (e.g. timer poll) while the runtime lock is held.
pub fn poll_pending_drivers(rt: *mut rquickjs::qjs::JSRuntime) {
    let env_ptrs: Vec<*mut Env> = crate::dlopen::env_ptrs_for_runtime(rt);
    for ptr in env_ptrs {
        let env = unsafe { &mut *ptr };
        drain_driver_jobs(env);
    }
}

/// Whether this runtime still has driver work (async work, referenced TSFNs,
/// queued jobs). Used by the process drain loop, which cannot see these tasks
/// through the event-loop reference count.
pub fn drivers_busy(rt: *mut rquickjs::qjs::JSRuntime) -> bool {
    crate::async_work::has_refed_tsfn()
        || crate::async_work::has_pending_async_work()
        || crate::dlopen::env_ptrs_for_runtime(rt)
            .into_iter()
            .any(|ptr| {
                let env = unsafe { &*ptr };
                env.driver
                    .as_ref()
                    .is_some_and(|driver| driver.should_keep_loop_alive())
            })
}

// --- Module registration ---

#[no_mangle]
pub unsafe extern "C" fn napi_module_register(mod_: *const napi_module) {
    if mod_.is_null() {
        return;
    }
    PENDING_MODULE.with(|p| {
        *p.borrow_mut() = Some(unsafe { *mod_ });
    });
}

pub fn take_pending_module() -> Option<napi_module> {
    PENDING_MODULE.with(|p| p.borrow_mut().take())
}

// --- Version / env info ---

#[no_mangle]
pub unsafe extern "C" fn napi_get_version(env: napi_env, result: *mut u32) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    unsafe {
        *result = crate::NAPI_VERSION;
    }
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_node_version(
    env: napi_env,
    version: *mut *const napi_node_version,
) -> napi_status {
    if env.is_null() || version.is_null() {
        return napi_status::napi_invalid_arg;
    }
    unsafe {
        *version = &NODE_VERSION.0;
    }
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_last_error_info(
    env: napi_env,
    result: *mut *const napi_extended_error_info,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| unsafe {
        *result = e.last_error_info_ptr();
    });
    napi_status::napi_ok
}

// --- Handle scopes ---

#[no_mangle]
pub unsafe extern "C" fn napi_open_handle_scope(
    env: napi_env,
    result: *mut napi_handle_scope,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        e.scopes.open();
        unsafe {
            *result = e.scopes.depth() as napi_handle_scope;
        }
    });
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_close_handle_scope(
    env: napi_env,
    scope: napi_handle_scope,
) -> napi_status {
    if env.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        if e.scopes.depth() == 0 {
            return napi_status::napi_handle_scope_mismatch;
        }
        let ctx = e.ctx_ptr();
        if !e.scopes.close_handle(ctx) {
            return napi_status::napi_handle_scope_mismatch;
        }
        let _ = scope;
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_open_escapable_handle_scope(
    env: napi_env,
    result: *mut napi_escapable_handle_scope,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        e.scopes.open_escapable();
        unsafe {
            *result = e.scopes.escapable_depth() as napi_escapable_handle_scope;
        }
    });
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_close_escapable_handle_scope(
    env: napi_env,
    scope: napi_escapable_handle_scope,
) -> napi_status {
    if env.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        if e.scopes.escapable_depth() == 0 {
            return napi_status::napi_handle_scope_mismatch;
        }
        let ctx = e.ctx_ptr();
        if !e.scopes.close_escapable(ctx) {
            return napi_status::napi_handle_scope_mismatch;
        }
        let _ = scope;
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_escape_handle(
    env: napi_env,
    scope: napi_escapable_handle_scope,
    escapee: napi_value,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || escapee.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        if e.scopes.escapable_depth() == 0 {
            return napi_status::napi_handle_scope_mismatch;
        }
        if e.scopes.escapable_already_escaped() {
            return napi_status::napi_escape_called_twice;
        }
        let nv = unsafe { &*(escapee as *const crate::value::NapiValue) };
        let js_val = match e.scopes.resolve_value(nv.slot) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        let duped = unsafe { qjs::JS_DupValue(ctx, js_val) };
        let escape_slot = match e.scopes.escape_into_slot(duped) {
            Some(slot) => slot,
            None => {
                unsafe {
                    qjs::JS_FreeValue(ctx, duped);
                }
                return napi_status::napi_invalid_arg;
            },
        };
        unsafe {
            *result = napi_value_for_slot(e, escape_slot);
        }
        let _ = scope;
        napi_status::napi_ok
    })
}

// --- Exceptions ---

#[no_mangle]
pub unsafe extern "C" fn napi_throw(env: napi_env, error: napi_value) -> napi_status {
    if env.is_null() || error.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value_dup(e, error) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        e.set_pending_exception(val);
        napi_status::napi_ok
    })
}

/// Throw via the matching global constructor (Error / TypeError / RangeError).
fn throw_error_kind(
    e: &mut Env,
    code: *const c_char,
    msg: *const c_char,
    ctor_name: &str,
) -> napi_status {
    let ctx = e.ctx_ptr();
    let message = if msg.is_null() {
        "Error"
    } else {
        unsafe { CStr::from_ptr(msg) }.to_str().unwrap_or("Error")
    };

    let global = unsafe { qjs::JS_GetGlobalObject(ctx) };
    let ctor_c = CString::new(ctor_name).unwrap();
    let ctor = unsafe { qjs::JS_GetPropertyStr(ctx, global, ctor_c.as_ptr()) };
    unsafe { qjs::JS_FreeValue(ctx, global) };
    if unsafe { qjs::JS_IsException(ctor) } {
        return e.status_from_throw();
    }

    let msg_c = CString::new(message).unwrap();
    let msg_val = unsafe { qjs::JS_NewStringLen(ctx, msg_c.as_ptr(), message.len() as u64) };
    if unsafe { qjs::JS_IsException(msg_val) } {
        unsafe { qjs::JS_FreeValue(ctx, ctor) };
        return e.status_from_throw();
    }

    let mut argv = [msg_val];
    let err_obj = unsafe { qjs::JS_CallConstructor(ctx, ctor, 1, argv.as_mut_ptr()) };
    // CallConstructor consumes argv ownership on success paths; free temps.
    unsafe {
        qjs::JS_FreeValue(ctx, ctor);
        // msg_val may have been consumed by constructor; free only if still valid
        // — QuickJS CallConstructor dups args, so free our msg_val.
        qjs::JS_FreeValue(ctx, msg_val);
    }
    if unsafe { qjs::JS_IsException(err_obj) } {
        return e.status_from_throw();
    }

    if !code.is_null() {
        let code_str = unsafe { CStr::from_ptr(code) }.to_string_lossy();
        let code_c = CString::new(code_str.as_ref()).unwrap();
        let code_val = unsafe { qjs::JS_NewStringLen(ctx, code_c.as_ptr(), code_str.len() as u64) };
        if unsafe { qjs::JS_IsException(code_val) } {
            unsafe { qjs::JS_FreeValue(ctx, err_obj) };
            return e.status_from_throw();
        }
        if unsafe { qjs::JS_SetPropertyStr(ctx, err_obj, c"code".as_ptr(), code_val) } < 0 {
            unsafe { qjs::JS_FreeValue(ctx, err_obj) };
            return e.status_from_throw();
        }
    }

    e.set_pending_exception(err_obj);
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_throw_error(
    env: napi_env,
    code: *const c_char,
    msg: *const c_char,
) -> napi_status {
    if env.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| throw_error_kind(e, code, msg, "Error"))
}

#[no_mangle]
pub unsafe extern "C" fn napi_throw_type_error(
    env: napi_env,
    code: *const c_char,
    msg: *const c_char,
) -> napi_status {
    if env.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| throw_error_kind(e, code, msg, "TypeError"))
}

#[no_mangle]
pub unsafe extern "C" fn napi_throw_range_error(
    env: napi_env,
    code: *const c_char,
    msg: *const c_char,
) -> napi_status {
    if env.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| throw_error_kind(e, code, msg, "RangeError"))
}

/// Create an Error object without throwing (napi_create_error family).
///
/// Constructs via the global `Error` / `TypeError` / `RangeError` constructor so
/// the instance has the correct prototype and `instanceof` behavior.
fn create_error_object(
    e: &mut Env,
    code: napi_value,
    msg: napi_value,
    result: *mut napi_value,
    name: &str,
) -> napi_status {
    let ctx = e.ctx_ptr();

    // message is required and must be a string.
    if msg.is_null() {
        e.set_last_error(napi_status::napi_invalid_arg, Some("msg must be a string"));
        return napi_status::napi_invalid_arg;
    }
    let msg_js = match unsafe { crate::value::napi_to_value(e, msg) } {
        Some(v) => v,
        None => {
            e.set_last_error(napi_status::napi_invalid_arg, Some("invalid msg handle"));
            return napi_status::napi_invalid_arg;
        },
    };
    if !unsafe { qjs::JS_IsString(msg_js) } {
        e.set_last_error(
            napi_status::napi_string_expected,
            Some("msg must be a string"),
        );
        return napi_status::napi_string_expected;
    }

    // code: null = omit; non-null non-string = invalid; non-null string = set.
    let code_js = if code.is_null() {
        None
    } else {
        match unsafe { crate::value::napi_to_value(e, code) } {
            Some(v) if unsafe { qjs::JS_IsString(v) } => Some(v),
            Some(_) => {
                e.set_last_error(
                    napi_status::napi_string_expected,
                    Some("code must be a string"),
                );
                return napi_status::napi_string_expected;
            },
            None => {
                e.set_last_error(napi_status::napi_invalid_arg, Some("invalid code handle"));
                return napi_status::napi_invalid_arg;
            },
        }
    };

    // Resolve global constructor: Error | TypeError | RangeError.
    let global = unsafe { qjs::JS_GetGlobalObject(ctx) };
    if unsafe { qjs::JS_IsException(global) } {
        return e.status_from_throw();
    }
    let name_c = match CString::new(name) {
        Ok(s) => s,
        Err(_) => {
            unsafe { qjs::JS_FreeValue(ctx, global) };
            e.set_last_error(napi_status::napi_invalid_arg, Some("invalid error name"));
            return napi_status::napi_invalid_arg;
        },
    };
    let ctor = unsafe { qjs::JS_GetPropertyStr(ctx, global, name_c.as_ptr()) };
    unsafe { qjs::JS_FreeValue(ctx, global) };
    if unsafe { qjs::JS_IsException(ctor) } {
        return e.status_from_throw();
    }

    // Construct with the message string (argv is borrowed; CallConstructor does not take ownership).
    let mut argv = [msg_js];
    let err_obj = unsafe { qjs::JS_CallConstructor(ctx, ctor, 1, argv.as_mut_ptr()) };
    unsafe { qjs::JS_FreeValue(ctx, ctor) };
    if unsafe { qjs::JS_IsException(err_obj) } {
        return e.status_from_throw();
    }

    if let Some(code_val) = code_js {
        let code_dup = unsafe { qjs::JS_DupValue(ctx, code_val) };
        let set_rc = unsafe { qjs::JS_SetPropertyStr(ctx, err_obj, c"code".as_ptr(), code_dup) };
        if set_rc < 0 {
            unsafe { qjs::JS_FreeValue(ctx, err_obj) };
            return e.status_from_throw();
        }
    }

    unsafe {
        *result = value_to_napi_owned(e, err_obj);
    }
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_error(
    env: napi_env,
    code: napi_value,
    msg: napi_value,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| create_error_object(e, code, msg, result, "Error"))
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_type_error(
    env: napi_env,
    code: napi_value,
    msg: napi_value,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        create_error_object(e, code, msg, result, "TypeError")
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_range_error(
    env: napi_env,
    code: napi_value,
    msg: napi_value,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        create_error_object(e, code, msg, result, "RangeError")
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_is_exception_pending(
    env: napi_env,
    result: *mut bool,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| unsafe {
        *result = qjs::JS_HasException(e.ctx_ptr());
    });
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_and_clear_last_exception(
    env: napi_env,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let exc = unsafe { qjs::JS_GetException(ctx) };
        unsafe {
            *result = value_to_napi_owned(e, exc);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_fatal_error(
    location: *const c_char,
    location_len: usize,
    message: *const c_char,
    message_len: usize,
) {
    let _loc = if location.is_null() {
        "unknown"
    } else {
        unsafe {
            let _ = std::slice::from_raw_parts(location as *const u8, location_len.min(256));
        }
        "napi"
    };
    let _msg = if message.is_null() {
        "fatal napi error"
    } else {
        unsafe {
            let _ = std::slice::from_raw_parts(message as *const u8, message_len.min(256));
        }
        "fatal napi error"
    };
    let _ = _loc;
    std::process::abort();
}

#[no_mangle]
pub unsafe extern "C" fn napi_fatal_exception(env: napi_env, err: napi_value) -> napi_status {
    if env.is_null() || err.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let err_val = match crate::value::napi_to_value_dup(e, err) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        let global = unsafe { qjs::JS_GetGlobalObject(ctx) };
        if !unsafe { qjs::JS_IsException(global) } {
            let process = unsafe { qjs::JS_GetPropertyStr(ctx, global, c"process".as_ptr()) };
            unsafe { qjs::JS_FreeValue(ctx, global) };
            if unsafe { qjs::JS_IsObject(process) } {
                let emit = unsafe { qjs::JS_GetPropertyStr(ctx, process, c"emit".as_ptr()) };
                if unsafe { qjs::JS_IsFunction(ctx, emit) } {
                    let event_name = "uncaughtException";
                    let event = unsafe {
                        qjs::JS_NewStringLen(
                            ctx,
                            event_name.as_ptr().cast(),
                            event_name.len() as qjs::size_t,
                        )
                    };
                    let mut argv = [event, err_val];
                    let res = unsafe { qjs::JS_Call(ctx, emit, process, 2, argv.as_mut_ptr()) };
                    unsafe {
                        qjs::JS_FreeValue(ctx, event);
                        qjs::JS_FreeValue(ctx, emit);
                        qjs::JS_FreeValue(ctx, process);
                    }
                    if unsafe { qjs::JS_IsException(res) } {
                        let exc = unsafe { qjs::JS_GetException(ctx) };
                        unsafe { qjs::JS_FreeValue(ctx, err_val) };
                        e.set_pending_exception(exc);
                        return napi_status::napi_ok;
                    }
                    let handled = unsafe { qjs::JS_ToBool(ctx, res) } > 0;
                    unsafe { qjs::JS_FreeValue(ctx, res) };
                    if handled {
                        unsafe { qjs::JS_FreeValue(ctx, err_val) };
                        return napi_status::napi_ok;
                    }
                    e.set_pending_exception(err_val);
                    return napi_status::napi_ok;
                }
                unsafe { qjs::JS_FreeValue(ctx, emit) };
            } else if unsafe { qjs::JS_IsException(process) } {
                let exc = unsafe { qjs::JS_GetException(ctx) };
                unsafe { qjs::JS_FreeValue(ctx, exc) };
            }
            unsafe { qjs::JS_FreeValue(ctx, process) };
        }
        e.set_pending_exception(err_val);
        napi_status::napi_ok
    })
}

// --- Primitives ---

#[no_mangle]
pub unsafe extern "C" fn napi_get_undefined(env: napi_env, result: *mut napi_value) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        *result = value_to_napi_owned(e, qjs::JS_UNDEFINED);
    });
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_null(env: napi_env, result: *mut napi_value) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        *result = value_to_napi_owned(e, qjs::JS_NULL);
    });
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_global(env: napi_env, result: *mut napi_value) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let global = unsafe { qjs::JS_GetGlobalObject(ctx) };
        unsafe {
            *result = value_to_napi_owned(e, global);
        }
    });
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_boolean(
    env: napi_env,
    value: bool,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = if value { qjs::JS_TRUE } else { qjs::JS_FALSE };
        *result = value_to_napi_owned(e, val);
    });
    napi_status::napi_ok
}

// --- Numbers ---

#[no_mangle]
pub unsafe extern "C" fn napi_create_double(
    env: napi_env,
    value: f64,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = new_float64(value);
        *result = value_to_napi_owned(e, val);
    });
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_int32(
    env: napi_env,
    value: i32,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = new_int32(value);
        *result = value_to_napi_owned(e, val);
    });
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_uint32(
    env: napi_env,
    value: u32,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = new_uint32(value);
        *result = value_to_napi_owned(e, val);
    });
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_int64(
    env: napi_env,
    value: i64,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = new_int64(value);
        *result = value_to_napi_owned(e, val);
    });
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_double(
    env: napi_env,
    value: napi_value,
    result: *mut f64,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        let mut out = 0.0f64;
        if unsafe { qjs::JS_ToFloat64(ctx, &mut out as *mut _, val) } < 0 {
            return e.status_from_throw();
        }
        unsafe {
            *result = out;
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_int32(
    env: napi_env,
    value: napi_value,
    result: *mut i32,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        let mut out = 0i32;
        if unsafe { qjs::JS_ToInt32(ctx, &mut out as *mut _, val) } < 0 {
            return e.status_from_throw();
        }
        unsafe {
            *result = out;
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_uint32(
    env: napi_env,
    value: napi_value,
    result: *mut u32,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        let out = match unsafe { to_uint32(ctx, val) } {
            Ok(v) => v,
            Err(()) => return e.status_from_throw(),
        };
        unsafe {
            *result = out;
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_int64(
    env: napi_env,
    value: napi_value,
    result: *mut i64,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        let mut out = 0i64;
        if unsafe { qjs::JS_ToInt64(ctx, &mut out as *mut _, val) } < 0 {
            return e.status_from_throw();
        }
        unsafe {
            *result = out;
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_bool(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        unsafe {
            *result = qjs::JS_ToBool(e.ctx_ptr(), val) != 0;
        }
        napi_status::napi_ok
    })
}

// --- Coerce (ToBoolean / ToNumber / ToObject / ToString) ---

#[no_mangle]
pub unsafe extern "C" fn napi_coerce_to_bool(
    env: napi_env,
    value: napi_value,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let b = unsafe { qjs::JS_ToBool(ctx, val) };
        if b < 0 {
            return e.status_from_throw();
        }
        let out = if b != 0 { qjs::JS_TRUE } else { qjs::JS_FALSE };
        unsafe {
            *result = value_to_napi_owned(e, out);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_coerce_to_number(
    env: napi_env,
    value: napi_value,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let mut num: f64 = 0.0;
        if unsafe { qjs::JS_ToFloat64(ctx, &mut num, val) } < 0 {
            return e.status_from_throw();
        }
        let out = qjs::JS_NewFloat64(num);
        unsafe {
            *result = value_to_napi_owned(e, out);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_coerce_to_object(
    env: napi_env,
    value: napi_value,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        // Node: ToObject — null/undefined throw TypeError (napi_pending_exception).
        let out = unsafe { qjs::JS_ToObject(ctx, val) };
        if unsafe { qjs::JS_IsException(out) } {
            return e.status_from_throw();
        }
        unsafe {
            *result = value_to_napi_owned(e, out);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_coerce_to_string(
    env: napi_env,
    value: napi_value,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let out = unsafe { qjs::JS_ToString(ctx, val) };
        if unsafe { qjs::JS_IsException(out) } {
            return e.status_from_throw();
        }
        unsafe {
            *result = value_to_napi_owned(e, out);
        }
        napi_status::napi_ok
    })
}

// --- Strings ---

#[no_mangle]
pub unsafe extern "C" fn napi_create_string_utf8(
    env: napi_env,
    str_: *const c_char,
    length: usize,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| match string_from_cstr(e, str_, length) {
        Ok(v) => {
            unsafe {
                *result = v;
            }
            napi_status::napi_ok
        },
        Err(s) => s,
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_string_latin1(
    env: napi_env,
    str_: *const c_char,
    length: usize,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let len = if length == NAPI_AUTO_LENGTH {
            if str_.is_null() {
                e.set_last_error(napi_status::napi_invalid_arg, None);
                return napi_status::napi_invalid_arg;
            }
            unsafe { libc::strlen(str_) }
        } else {
            length
        };
        match string_from_bytes(e, str_ as *const u8, len, true) {
            Ok(v) => {
                unsafe { *result = v };
                napi_status::napi_ok
            },
            Err(s) => s,
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_string_utf8(
    env: napi_env,
    value: napi_value,
    buf: *mut c_char,
    bufsize: usize,
    result: *mut usize,
) -> napi_status {
    if env.is_null() || value.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        cstr_from_js(e.ctx_ptr(), val, buf, bufsize, result)
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_string_latin1(
    env: napi_env,
    value: napi_value,
    buf: *mut c_char,
    bufsize: usize,
    result: *mut usize,
) -> napi_status {
    if env.is_null() || value.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        bytes_from_js(e.ctx_ptr(), val, buf, bufsize, result, true)
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_string_utf16(
    env: napi_env,
    value: napi_value,
    buf: *mut u16,
    bufsize: usize,
    result: *mut usize,
) -> napi_status {
    if env.is_null() || value.is_null() || (buf.is_null() && result.is_null()) {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        if !unsafe { qjs::JS_IsString(val) } {
            return napi_status::napi_string_expected;
        }
        let mut len: qjs::size_t = 0;
        let ptr = unsafe { qjs::JS_ToCStringLenUTF16(ctx, &mut len, val) };
        if ptr.is_null() {
            return e.status_from_throw();
        }
        let total_units = len as usize;
        let written = if buf.is_null() {
            total_units
        } else if bufsize > 0 {
            let copy_n = total_units.min(bufsize - 1);
            unsafe {
                if copy_n > 0 {
                    ptr::copy_nonoverlapping(ptr, buf, copy_n);
                }
                *buf.add(copy_n) = 0;
            }
            copy_n
        } else {
            0
        };
        if !result.is_null() {
            unsafe {
                *result = written;
            }
        }
        unsafe {
            qjs::JS_FreeCStringUTF16(ctx, ptr);
        }
        napi_status::napi_ok
    })
}

// --- typeof ---

#[no_mangle]
pub unsafe extern "C" fn napi_typeof(
    env: napi_env,
    value: napi_value,
    result: *mut napi_valuetype,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        let ty = unsafe {
            if is_external_object(ctx, val) {
                napi_valuetype::napi_external
            } else if qjs::JS_IsSymbol(val) {
                napi_valuetype::napi_symbol
            } else if qjs::JS_IsUndefined(val) {
                napi_valuetype::napi_undefined
            } else if qjs::JS_IsNull(val) {
                napi_valuetype::napi_null
            } else if qjs::JS_IsBool(val) {
                napi_valuetype::napi_boolean
            } else if qjs::JS_IsNumber(val) {
                napi_valuetype::napi_number
            } else if qjs::JS_IsBigInt(val) {
                napi_valuetype::napi_bigint
            } else if qjs::JS_IsString(val) {
                napi_valuetype::napi_string
            } else if qjs::JS_IsFunction(ctx, val) {
                napi_valuetype::napi_function
            } else if qjs::JS_IsObject(val) {
                napi_valuetype::napi_object
            } else {
                napi_valuetype::napi_undefined
            }
        };
        unsafe {
            *result = ty;
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_is_array(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        unsafe {
            *result = qjs::JS_IsArray(val);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_is_buffer(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        let global = unsafe { qjs::JS_GetGlobalObject(ctx) };
        if unsafe { qjs::JS_IsException(global) } {
            return e.status_from_throw();
        }
        let buf_ctor = unsafe { qjs::JS_GetPropertyStr(ctx, global, c"Buffer".as_ptr()) };
        unsafe { qjs::JS_FreeValue(ctx, global) };
        let is_buf = if unsafe { qjs::JS_IsFunction(ctx, buf_ctor) || qjs::JS_IsObject(buf_ctor) } {
            let rc = unsafe { qjs::JS_IsInstanceOf(ctx, val, buf_ctor) };
            if rc < 0 {
                let exc = unsafe { qjs::JS_GetException(ctx) };
                unsafe { qjs::JS_FreeValue(ctx, exc) };
                false
            } else {
                rc > 0
            }
        } else {
            if unsafe { qjs::JS_IsException(buf_ctor) } {
                let exc = unsafe { qjs::JS_GetException(ctx) };
                unsafe { qjs::JS_FreeValue(ctx, exc) };
            }
            false
        };
        unsafe {
            qjs::JS_FreeValue(ctx, buf_ctor);
            *result = is_buf;
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_is_error(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        unsafe {
            *result = qjs::JS_IsError(val);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_strict_equals(
    env: napi_env,
    lhs: napi_value,
    rhs: napi_value,
    result: *mut bool,
) -> napi_status {
    if env.is_null() || lhs.is_null() || rhs.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let lhs_val = match crate::value::napi_to_value(e, lhs) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let rhs_val = match crate::value::napi_to_value(e, rhs) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        unsafe {
            *result = qjs::JS_IsStrictEqual(e.ctx_ptr(), lhs_val, rhs_val);
        }
        napi_status::napi_ok
    })
}

// --- Objects / arrays ---

#[no_mangle]
pub unsafe extern "C" fn napi_create_object(env: napi_env, result: *mut napi_value) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = unsafe { qjs::JS_NewObject(ctx) };
        unsafe {
            *result = value_to_napi_owned(e, obj);
        }
    });
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_array(env: napi_env, result: *mut napi_value) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let arr = unsafe { qjs::JS_NewArray(ctx) };
        unsafe {
            *result = value_to_napi_owned(e, arr);
        }
    });
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_array_with_length(
    env: napi_env,
    length: usize,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let arr = unsafe { qjs::JS_NewArray(ctx) };
        if unsafe { qjs::JS_IsException(arr) } {
            return e.status_from_throw();
        }
        let len_val = if length <= (1 << 30) {
            new_int32(length as i32)
        } else {
            new_float64(length as f64)
        };
        if unsafe { qjs::JS_SetPropertyStr(ctx, arr, c"length".as_ptr(), len_val) } < 0 {
            unsafe { qjs::JS_FreeValue(ctx, arr) };
            return e.status_from_throw();
        }
        unsafe {
            *result = value_to_napi_owned(e, arr);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_symbol(
    env: napi_env,
    description: napi_value,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let sym = if description.is_null() {
            unsafe { qjs::JS_NewSymbol(ctx, ptr::null(), false) }
        } else {
            let mut buf = [0u8; 256];
            let mut len = 0usize;
            let status = unsafe {
                napi_get_value_string_utf8(
                    env,
                    description,
                    buf.as_mut_ptr() as *mut libc::c_char,
                    buf.len() - 1,
                    &mut len,
                )
            };
            if status == napi_status::napi_string_expected {
                unsafe { qjs::JS_NewSymbol(ctx, ptr::null(), false) }
            } else if status != napi_status::napi_ok {
                return status;
            } else {
                buf[len] = 0;
                unsafe { qjs::JS_NewSymbol(ctx, buf.as_ptr() as *const libc::c_char, false) }
            }
        };
        if unsafe { qjs::JS_IsException(sym) } {
            return e.status_from_throw();
        }
        unsafe {
            *result = value_to_napi_owned(e, sym);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_array_length(
    env: napi_env,
    value: napi_value,
    result: *mut u32,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        let len_atom = CString::new("length").unwrap();
        let len_val = unsafe { qjs::JS_GetPropertyStr(ctx, val, len_atom.as_ptr()) };
        let len = match unsafe { to_uint32(ctx, len_val) } {
            Ok(v) => v,
            Err(()) => {
                unsafe { qjs::JS_FreeValue(ctx, len_val) };
                return e.status_from_throw();
            },
        };
        unsafe {
            qjs::JS_FreeValue(ctx, len_val);
            *result = len;
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_set_property(
    env: napi_env,
    object: napi_value,
    key: napi_value,
    value: napi_value,
) -> napi_status {
    if env.is_null() || object.is_null() || key.is_null() || value.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = match crate::value::napi_to_value(e, object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let key_val = match crate::value::napi_to_value_dup(e, key) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let val = match crate::value::napi_to_value_dup(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        if unsafe { crate::js_helpers::set_property(ctx, obj, key_val, val) } < 0 {
            return e.status_from_throw();
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_property(
    env: napi_env,
    object: napi_value,
    key: napi_value,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || object.is_null() || key.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = match crate::value::napi_to_value(e, object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let key_val = match crate::value::napi_to_value(e, key) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let prop = unsafe { crate::js_helpers::get_property(ctx, obj, key_val) };
        if unsafe { qjs::JS_IsException(prop) } {
            return napi_status::napi_pending_exception;
        }
        unsafe {
            *result = value_to_napi_owned(e, prop);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_set_named_property(
    env: napi_env,
    object: napi_value,
    utf8name: *const c_char,
    value: napi_value,
) -> napi_status {
    if env.is_null() || object.is_null() || utf8name.is_null() || value.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = match crate::value::napi_to_value(e, object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let val = match crate::value::napi_to_value_dup(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        if unsafe { qjs::JS_SetPropertyStr(ctx, obj, utf8name, val) } < 0 {
            return e.status_from_throw();
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_named_property(
    env: napi_env,
    object: napi_value,
    utf8name: *const c_char,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || object.is_null() || utf8name.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = match crate::value::napi_to_value(e, object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let prop = unsafe { qjs::JS_GetPropertyStr(ctx, obj, utf8name) };
        if unsafe { qjs::JS_IsException(prop) } {
            return napi_status::napi_pending_exception;
        }
        unsafe {
            *result = value_to_napi_owned(e, prop);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_has_property(
    env: napi_env,
    object: napi_value,
    key: napi_value,
    result: *mut bool,
) -> napi_status {
    if env.is_null() || object.is_null() || key.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = match crate::value::napi_to_value(e, object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let key_val = match crate::value::napi_to_value(e, key) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let atom = unsafe { crate::js_helpers::value_to_atom(ctx, key_val) };
        let has = unsafe { qjs::JS_HasProperty(ctx, obj, atom) };
        unsafe { qjs::JS_FreeAtom(ctx, atom) };
        unsafe {
            *result = has > 0;
        }
        if has < 0 {
            return e.status_from_throw();
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_has_named_property(
    env: napi_env,
    object: napi_value,
    utf8name: *const c_char,
    result: *mut bool,
) -> napi_status {
    if env.is_null() || object.is_null() || utf8name.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = match crate::value::napi_to_value(e, object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let atom = unsafe { qjs::JS_NewAtom(ctx, utf8name) };
        let has = unsafe { qjs::JS_HasProperty(ctx, obj, atom) };
        unsafe { qjs::JS_FreeAtom(ctx, atom) };
        unsafe {
            *result = has > 0;
        }
        if has < 0 {
            return e.status_from_throw();
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_delete_property(
    env: napi_env,
    object: napi_value,
    key: napi_value,
    result: *mut bool,
) -> napi_status {
    if env.is_null() || object.is_null() || key.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = match crate::value::napi_to_value(e, object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let key_val = match crate::value::napi_to_value(e, key) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let atom = unsafe { crate::js_helpers::value_to_atom(ctx, key_val) };
        let flags = qjs::JS_PROP_THROW as i32;
        let ret = unsafe { qjs::JS_DeleteProperty(ctx, obj, atom, flags) };
        unsafe { qjs::JS_FreeAtom(ctx, atom) };
        if !result.is_null() {
            unsafe {
                *result = ret > 0;
            }
        }
        if ret < 0 {
            return e.status_from_throw();
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_set_element(
    env: napi_env,
    object: napi_value,
    index: u32,
    value: napi_value,
) -> napi_status {
    if env.is_null() || object.is_null() || value.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = match crate::value::napi_to_value(e, object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let val = match crate::value::napi_to_value_dup(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        if unsafe { qjs::JS_SetPropertyUint32(ctx, obj, index, val) } < 0 {
            return e.status_from_throw();
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_element(
    env: napi_env,
    object: napi_value,
    index: u32,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || object.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = match crate::value::napi_to_value(e, object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let prop = unsafe { qjs::JS_GetPropertyUint32(ctx, obj, index) };
        if unsafe { qjs::JS_IsException(prop) } {
            return napi_status::napi_pending_exception;
        }
        unsafe {
            *result = value_to_napi_owned(e, prop);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_has_element(
    env: napi_env,
    object: napi_value,
    index: u32,
    result: *mut bool,
) -> napi_status {
    if env.is_null() || object.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = match crate::value::napi_to_value(e, object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let prop = unsafe { qjs::JS_GetPropertyUint32(ctx, obj, index) };
        unsafe {
            *result = !qjs::JS_IsUndefined(prop);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_delete_element(
    env: napi_env,
    object: napi_value,
    index: u32,
    result: *mut bool,
) -> napi_status {
    if env.is_null() || object.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = match crate::value::napi_to_value(e, object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let atom = unsafe { qjs::JS_NewAtomUInt32(ctx, index) };
        let flags = qjs::JS_PROP_THROW as i32;
        let ret = unsafe { qjs::JS_DeleteProperty(ctx, obj, atom, flags) };
        unsafe { qjs::JS_FreeAtom(ctx, atom) };
        if !result.is_null() {
            unsafe {
                *result = ret > 0;
            }
        }
        if ret < 0 {
            return e.status_from_throw();
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_property_names(
    env: napi_env,
    object: napi_value,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || object.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = match crate::value::napi_to_value(e, object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let mut props_len = 0u32;
        let mut props: *mut qjs::JSPropertyEnum = ptr::null_mut();
        let ret = unsafe {
            qjs::JS_GetOwnPropertyNames(
                ctx,
                &mut props,
                &mut props_len,
                obj,
                (qjs::JS_GPN_STRING_MASK | qjs::JS_GPN_ENUM_ONLY) as i32,
            )
        };
        if ret < 0 {
            return napi_status::napi_generic_failure;
        }
        let arr = unsafe { qjs::JS_NewArray(ctx) };
        for i in 0..props_len {
            let atom = unsafe { (*props.add(i as usize)).atom };
            let name = unsafe { qjs::JS_AtomToString(ctx, atom) };
            unsafe {
                qjs::JS_SetPropertyUint32(ctx, arr, i, name);
            }
        }
        unsafe {
            qjs::JS_FreePropertyEnum(ctx, props, props_len);
            *result = value_to_napi_owned(e, arr);
        }
        napi_status::napi_ok
    })
}

// --- Functions ---

struct ClassCtorEntry {
    env_ptr: *mut Env,
    callback: napi_callback,
    data: *mut c_void,
}

thread_local! {
    static CLASS_CTOR_SLOTS: RefCell<Vec<ClassCtorEntry>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn clear_function_callbacks() {
    CLASS_CTOR_SLOTS.with(|slots| slots.borrow_mut().clear());
}

unsafe extern "C" fn napi_class_ctor_trampoline(
    ctx: *mut qjs::JSContext,
    this_val: JSValue,
    argc: c_int,
    argv: *mut JSValue,
    magic: c_int,
) -> JSValue {
    let entry = CLASS_CTOR_SLOTS.with(|slots| {
        let slots = slots.borrow();
        slots
            .get(magic as usize)
            .map(|e| (e.env_ptr, e.callback, e.data))
    });
    let Some((env_ptr, user_callback, user_data)) = entry else {
        return qjs::JS_UNDEFINED;
    };

    let env = unsafe { &mut *env_ptr };
    let env_box = env.as_napi_env();
    env.scopes.open();

    // QuickJS JS_CFUNC_constructor_or_func_magic passes `new_target` as `this_val`
    // when invoked with `new` (non-undefined), and `undefined` for ordinary calls.
    let is_construct = !unsafe { qjs::JS_IsUndefined(this_val) };
    let (instance_val, this_arg, new_target) = if is_construct {
        let proto = unsafe { qjs::JS_GetPropertyStr(ctx, this_val, c"prototype".as_ptr()) };
        let inst = if unsafe { qjs::JS_IsObject(proto) } {
            unsafe { qjs::JS_NewObjectProto(ctx, proto) }
        } else {
            unsafe { qjs::JS_NewObject(ctx) }
        };
        unsafe { qjs::JS_FreeValue(ctx, proto) };
        let this_napi = value_to_napi_borrowed(env, inst);
        let nt_napi = value_to_napi_borrowed(env, this_val);
        (Some(inst), this_napi, nt_napi)
    } else {
        (
            None,
            value_to_napi_borrowed(env, qjs::JS_UNDEFINED),
            ptr::null_mut(),
        )
    };

    let argc_usize = argc.max(0) as usize;
    let mut napi_args: Vec<napi_value> = Vec::with_capacity(argc_usize);
    for i in 0..argc_usize {
        let arg = unsafe { *argv.add(i) };
        napi_args.push(value_to_napi_borrowed(env, arg));
    }

    let info = Box::into_raw(Box::new(NapiCallbackInfo {
        argc: argc_usize,
        argv: napi_args.as_mut_ptr(),
        this_arg,
        data: user_data,
        new_target,
    }));

    let result = if let Some(f) = user_callback {
        unsafe { f(env_box, info as napi_callback_info) }
    } else {
        ptr::null_mut()
    };
    let _ = unsafe { Box::from_raw(info) };

    if let Some(driver) = env.driver.clone() {
        driver.drain_ready_jobs(env);
    }
    if crate::async_work::has_pending_tsfn() {
        crate::async_work::drain_threadsafe_functions(env_box);
    }
    if crate::gc_hook::has_pending_finalizers() {
        crate::gc_hook::drain_pending_finalizers(env);
    }

    let has_exc = unsafe { qjs::JS_HasException(ctx) };
    let return_value = if has_exc || result.is_null() {
        None
    } else {
        unsafe { crate::value::napi_to_value_dup(env, result) }
    };
    env.scopes.close(env.ctx_ptr());

    if has_exc {
        if let Some(inst) = instance_val {
            unsafe { qjs::JS_FreeValue(ctx, inst) };
        }
        return qjs::JS_EXCEPTION;
    }

    if let Some(inst) = instance_val {
        if let Some(ret) = return_value {
            if unsafe { qjs::JS_IsObject(ret) || qjs::JS_IsFunction(ctx, ret) } {
                unsafe { qjs::JS_FreeValue(ctx, inst) };
                return ret;
            }
            unsafe { qjs::JS_FreeValue(ctx, ret) };
        }
        inst
    } else {
        return_value.unwrap_or(qjs::JS_UNDEFINED)
    }
}

#[repr(C)]
pub struct NapiCallbackInfo {
    pub argc: usize,
    pub argv: *mut napi_value,
    pub this_arg: napi_value,
    pub data: *mut c_void,
    pub new_target: napi_value,
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_function(
    env: napi_env,
    utf8name: *const c_char,
    length: usize,
    cb: napi_callback,
    data: *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let name = if utf8name.is_null() {
            CString::new("").unwrap()
        } else {
            let len = if length == NAPI_AUTO_LENGTH {
                unsafe { libc::strlen(utf8name) }
            } else {
                length
            };
            let slice = unsafe { std::slice::from_raw_parts(utf8name as *const u8, len) };
            CString::new(slice).unwrap_or_default()
        };
        // Temporary Ctx for Function construction only. Capture raw ctx pointer
        // (not Ctx) in the MutFn — permanent Ctx would DupContext until GC and
        // leave residual JS_CONTEXT at FreeRuntime.
        let ctx_js = unsafe { Ctx::from_raw(NonNull::new_unchecked(ctx)) };
        let env_ptr = env as *mut Env;
        let ctx_ptr = ctx;
        let user_callback = cb;
        let user_data = data;
        let func_result = Function::new(
            ctx_js,
            MutFn::new(
                move |this: This<Value<'_>>, args: Rest<Value<'_>>| -> JsResult<Value<'_>> {
                    // Ephemeral DupContext for this call only; dropped before return.
                    let ctx = unsafe { Ctx::from_raw(NonNull::new_unchecked(ctx_ptr)) };
                    let env = unsafe { &mut *env_ptr };
                    let env_box = env.as_napi_env();
                    env.scopes.open();

                    let argc = args.len();
                    let mut napi_args: Vec<napi_value> = Vec::with_capacity(argc);
                    for arg in args.iter() {
                        napi_args.push(value_to_napi_borrowed(env, arg.as_raw()));
                    }
                    let this_arg = value_to_napi_borrowed(env, this.0.as_raw());

                    let info = Box::into_raw(Box::new(NapiCallbackInfo {
                        argc,
                        argv: napi_args.as_mut_ptr(),
                        this_arg,
                        data: user_data,
                        new_target: ptr::null_mut(),
                    }));

                    let result = if let Some(f) = user_callback {
                        f(env_box, info as napi_callback_info)
                    } else {
                        ptr::null_mut()
                    };
                    let _ = unsafe { Box::from_raw(info) };

                    if let Some(driver) = env.driver.clone() {
                        driver.drain_ready_jobs(env);
                    }
                    if crate::async_work::has_pending_tsfn() {
                        crate::async_work::drain_threadsafe_functions(env_box);
                    }
                    if crate::gc_hook::has_pending_finalizers() {
                        crate::gc_hook::drain_pending_finalizers(env);
                    }

                    let return_value = if result.is_null() {
                        None
                    } else {
                        unsafe { crate::value::napi_to_value_dup(env, result) }
                    };
                    env.scopes.close(env.ctx_ptr());

                    if let Some(v) = return_value {
                        unsafe { Ok(Value::from_raw(ctx, v)) }
                    } else {
                        Ok(Value::new_undefined(ctx))
                    }
                },
            ),
        );
        match func_result {
            Ok(func) => {
                if !name.as_bytes().is_empty() {
                    let _ = func.set_name(name.to_str().unwrap_or(""));
                }
                unsafe {
                    *result = value_to_napi_borrowed(e, func.as_raw());
                }
                napi_status::napi_ok
            },
            Err(_) => e.status_from_throw(),
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_cb_info(
    env: napi_env,
    cbinfo: napi_callback_info,
    argc: *mut usize,
    argv: *mut napi_value,
    this_arg: *mut napi_value,
    data: *mut *mut c_void,
) -> napi_status {
    if env.is_null() || cbinfo.is_null() {
        return napi_status::napi_invalid_arg;
    }
    let info = unsafe { &*(cbinfo as *const NapiCallbackInfo) };
    if !argc.is_null() {
        unsafe {
            *argc = info.argc;
        }
    }
    if !argv.is_null() && !info.argv.is_null() {
        unsafe {
            ptr::copy_nonoverlapping(info.argv, argv, info.argc);
        }
    }
    if !this_arg.is_null() {
        unsafe {
            *this_arg = info.this_arg;
        }
    }
    if !data.is_null() {
        unsafe {
            *data = info.data;
        }
    }
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_new_target(
    env: napi_env,
    cbinfo: napi_callback_info,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || cbinfo.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    let info = unsafe { &*(cbinfo as *const NapiCallbackInfo) };
    unsafe {
        *result = info.new_target;
    }
    napi_status::napi_ok
}

struct NapiAsyncContext {
    resource_ref: napi_ref,
}

struct NapiCallbackScope {
    env: napi_env,
}

fn drain_quickjs_jobs(ctx: *mut qjs::JSContext) {
    let rt = unsafe { qjs::JS_GetRuntime(ctx) };
    let mut pctx: *mut qjs::JSContext = ptr::null_mut();
    loop {
        let rc = unsafe { qjs::JS_ExecutePendingJob(rt, &mut pctx) };
        if rc <= 0 {
            break;
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_async_init(
    env: napi_env,
    async_resource: napi_value,
    _async_resource_name: napi_value,
    result: *mut napi_async_context,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    let mut resource_ref: napi_ref = ptr::null_mut();
    if !async_resource.is_null() {
        let status = crate::refs::napi_create_reference(env, async_resource, 1, &mut resource_ref);
        if status != napi_status::napi_ok {
            return status;
        }
    }
    let boxed = Box::new(NapiAsyncContext { resource_ref });
    unsafe {
        *result = Box::into_raw(boxed) as napi_async_context;
    }
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_async_destroy(
    env: napi_env,
    async_context: napi_async_context,
) -> napi_status {
    if env.is_null() || async_context.is_null() {
        return napi_status::napi_invalid_arg;
    }
    let ctx_box = unsafe { Box::from_raw(async_context as *mut NapiAsyncContext) };
    if !ctx_box.resource_ref.is_null() {
        let _ = crate::refs::napi_delete_reference(env, ctx_box.resource_ref);
    }
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_open_callback_scope(
    env: napi_env,
    _resource_object: napi_value,
    _context: napi_async_context,
    result: *mut napi_callback_scope,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    let boxed = Box::new(NapiCallbackScope { env });
    unsafe {
        *result = Box::into_raw(boxed) as napi_callback_scope;
    }
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_close_callback_scope(
    env: napi_env,
    scope: napi_callback_scope,
) -> napi_status {
    if env.is_null() || scope.is_null() {
        return napi_status::napi_invalid_arg;
    }
    let scope_box = unsafe { Box::from_raw(scope as *mut NapiCallbackScope) };
    let _ = scope_box.env;
    with_env(env, |e| {
        if !unsafe { qjs::JS_HasException(e.ctx_ptr()) } {
            drain_quickjs_jobs(e.ctx_ptr());
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_make_callback(
    env: napi_env,
    _async_context: napi_async_context,
    recv: napi_value,
    func: napi_value,
    argc: usize,
    argv: *const napi_value,
    result: *mut napi_value,
) -> napi_status {
    let status = napi_call_function(env, recv, func, argc, argv, result);
    if status == napi_status::napi_ok {
        with_env(env, |e| {
            if !unsafe { qjs::JS_HasException(e.ctx_ptr()) } {
                drain_quickjs_jobs(e.ctx_ptr());
            }
            napi_status::napi_ok
        });
    }
    status
}

#[no_mangle]
pub unsafe extern "C" fn napi_call_function(
    env: napi_env,
    recv: napi_value,
    func: napi_value,
    argc: usize,
    argv: *const napi_value,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || func.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let fn_val = match crate::value::napi_to_value(e, func) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let this_val = if recv.is_null() {
            qjs::JS_UNDEFINED
        } else {
            match crate::value::napi_to_value(e, recv) {
                Some(v) => v,
                None => return napi_status::napi_invalid_arg,
            }
        };
        let mut js_argv: Vec<JSValue> = Vec::with_capacity(argc);
        for i in 0..argc {
            let arg = unsafe { *argv.add(i) };
            let v = match crate::value::napi_to_value_dup(e, arg) {
                Some(v) => v,
                None => return napi_status::napi_invalid_arg,
            };
            js_argv.push(v);
        }
        let ret = unsafe { qjs::JS_Call(ctx, fn_val, this_val, argc as i32, js_argv.as_mut_ptr()) };
        for v in js_argv {
            unsafe { qjs::JS_FreeValue(ctx, v) };
        }
        if unsafe { qjs::JS_IsException(ret) } {
            return napi_status::napi_pending_exception;
        }
        if !result.is_null() {
            unsafe {
                *result = value_to_napi_owned(e, ret);
            }
        } else {
            unsafe { qjs::JS_FreeValue(ctx, ret) };
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_new_instance(
    env: napi_env,
    constructor: napi_value,
    argc: usize,
    argv: *const napi_value,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || constructor.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let ctor_val = match crate::value::napi_to_value(e, constructor) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let mut js_argv: Vec<JSValue> = Vec::with_capacity(argc);
        for i in 0..argc {
            let arg = unsafe { *argv.add(i) };
            let v = match crate::value::napi_to_value_dup(e, arg) {
                Some(v) => v,
                None => {
                    for prev in js_argv {
                        unsafe { qjs::JS_FreeValue(ctx, prev) };
                    }
                    return napi_status::napi_invalid_arg;
                },
            };
            js_argv.push(v);
        }
        let ret =
            unsafe { qjs::JS_CallConstructor(ctx, ctor_val, argc as i32, js_argv.as_mut_ptr()) };
        for v in js_argv {
            unsafe { qjs::JS_FreeValue(ctx, v) };
        }
        if unsafe { qjs::JS_IsException(ret) } {
            return napi_status::napi_pending_exception;
        }
        unsafe {
            *result = value_to_napi_owned(e, ret);
        }
        napi_status::napi_ok
    })
}

// --- define_properties / define_class ---

#[no_mangle]
pub unsafe extern "C" fn napi_define_properties(
    env: napi_env,
    object: napi_value,
    property_count: usize,
    properties: *const napi_property_descriptor,
) -> napi_status {
    if env.is_null() || object.is_null() || properties.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let obj = match crate::value::napi_to_value(e, object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        for i in 0..property_count {
            let desc = unsafe { &*properties.add(i) };
            let name = if !desc.utf8name.is_null() {
                unsafe { CStr::from_ptr(desc.utf8name) }
                    .to_string_lossy()
                    .into_owned()
            } else if !desc.name.is_null() {
                return napi_status::napi_invalid_arg;
            } else {
                continue;
            };
            let name_c = CString::new(name.as_str()).unwrap();
            if let Some(method) = desc.method {
                let mut fn_result: napi_value = ptr::null_mut();
                let status = napi_create_function(
                    env,
                    name_c.as_ptr(),
                    name.len(),
                    Some(method),
                    desc.data,
                    &mut fn_result,
                );
                if status != napi_status::napi_ok {
                    return status;
                }
                let fn_val = match crate::value::napi_to_value_dup(e, fn_result) {
                    Some(v) => v,
                    None => return napi_status::napi_invalid_arg,
                };
                if unsafe { qjs::JS_SetPropertyStr(ctx, obj, name_c.as_ptr(), fn_val) } < 0 {
                    return e.status_from_throw();
                }
            } else if let Some(getter) = desc.getter {
                let mut getter_result: napi_value = ptr::null_mut();
                let status = napi_create_function(
                    env,
                    name_c.as_ptr(),
                    name.len(),
                    Some(getter),
                    desc.data,
                    &mut getter_result,
                );
                if status != napi_status::napi_ok {
                    return status;
                }
                let getter_val = match crate::value::napi_to_value_dup(e, getter_result) {
                    Some(v) => v,
                    None => return napi_status::napi_invalid_arg,
                };
                let setter_val = if let Some(setter) = desc.setter {
                    let mut setter_result: napi_value = ptr::null_mut();
                    let status = napi_create_function(
                        env,
                        name_c.as_ptr(),
                        name.len(),
                        Some(setter),
                        desc.data,
                        &mut setter_result,
                    );
                    if status != napi_status::napi_ok {
                        return status;
                    }
                    match crate::value::napi_to_value_dup(e, setter_result) {
                        Some(v) => v,
                        None => return napi_status::napi_invalid_arg,
                    }
                } else {
                    qjs::JS_UNDEFINED
                };
                let atom = unsafe { qjs::JS_NewAtom(ctx, name_c.as_ptr()) };
                let flags = (qjs::JS_PROP_ENUMERABLE | qjs::JS_PROP_CONFIGURABLE) as i32;
                let ret = unsafe {
                    qjs::JS_DefinePropertyGetSet(ctx, obj, atom, getter_val, setter_val, flags)
                };
                unsafe { qjs::JS_FreeAtom(ctx, atom) };
                if ret < 0 {
                    return e.status_from_throw();
                }
            } else if !desc.value.is_null() {
                let val = match crate::value::napi_to_value_dup(e, desc.value) {
                    Some(v) => v,
                    None => return napi_status::napi_invalid_arg,
                };
                if unsafe { qjs::JS_SetPropertyStr(ctx, obj, name_c.as_ptr(), val) } < 0 {
                    return e.status_from_throw();
                }
            }
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_define_class(
    env: napi_env,
    utf8name: *const c_char,
    length: usize,
    constructor: napi_callback,
    data: *mut c_void,
    property_count: usize,
    properties: *const napi_property_descriptor,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || utf8name.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    let name_c = {
        let len = if length == NAPI_AUTO_LENGTH {
            unsafe { libc::strlen(utf8name) }
        } else {
            length
        };
        let slice = unsafe { std::slice::from_raw_parts(utf8name as *const u8, len) };
        CString::new(slice).unwrap_or_default()
    };
    let slot_idx = CLASS_CTOR_SLOTS.with(|slots| {
        let mut slots = slots.borrow_mut();
        let idx = slots.len();
        slots.push(ClassCtorEntry {
            env_ptr: env as *mut Env,
            callback: constructor,
            data,
        });
        idx
    });
    let ctor: napi_value = with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let ctor_js = unsafe {
            qjs::JS_NewCFunction2(
                ctx,
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(
                        *mut qjs::JSContext,
                        JSValue,
                        c_int,
                        *mut JSValue,
                        c_int,
                    ) -> JSValue,
                    unsafe extern "C" fn(
                        *mut qjs::JSContext,
                        JSValue,
                        c_int,
                        *mut JSValue,
                    ) -> JSValue,
                >(napi_class_ctor_trampoline)),
                name_c.as_ptr(),
                0,
                qjs::JSCFunctionEnum_JS_CFUNC_constructor_or_func_magic,
                slot_idx as c_int,
            )
        };
        if unsafe { qjs::JS_IsException(ctor_js) } {
            ptr::null_mut()
        } else {
            value_to_napi_owned(e, ctor_js)
        }
    });
    if ctor.is_null() {
        return napi_status::napi_generic_failure;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let prototype = unsafe { qjs::JS_NewObject(ctx) };
        if property_count > 0 && !properties.is_null() {
            for i in 0..property_count {
                let desc = unsafe { &*properties.add(i) };
                let is_static =
                    (desc.attributes as u32) & (napi_property_attributes::napi_static as u32) != 0;
                let name = if !desc.utf8name.is_null() {
                    unsafe { CStr::from_ptr(desc.utf8name) }
                        .to_string_lossy()
                        .into_owned()
                } else {
                    continue;
                };
                let name_c = CString::new(name.as_str()).unwrap();
                let target = if is_static {
                    match crate::value::napi_to_value_dup(e, ctor) {
                        Some(v) => v,
                        None => {
                            unsafe { qjs::JS_FreeValue(ctx, prototype) };
                            return napi_status::napi_invalid_arg;
                        },
                    }
                } else {
                    prototype
                };
                if let Some(method) = desc.method {
                    let mut fn_result: napi_value = ptr::null_mut();
                    let st = napi_create_function(
                        env,
                        name_c.as_ptr(),
                        name.len(),
                        Some(method),
                        desc.data,
                        &mut fn_result,
                    );
                    if st != napi_status::napi_ok {
                        if is_static {
                            unsafe { qjs::JS_FreeValue(ctx, target) };
                        }
                        unsafe { qjs::JS_FreeValue(ctx, prototype) };
                        return st;
                    }
                    let fn_val = match crate::value::napi_to_value_dup(e, fn_result) {
                        Some(v) => v,
                        None => {
                            if is_static {
                                unsafe { qjs::JS_FreeValue(ctx, target) };
                            }
                            unsafe { qjs::JS_FreeValue(ctx, prototype) };
                            return napi_status::napi_invalid_arg;
                        },
                    };
                    if unsafe { qjs::JS_SetPropertyStr(ctx, target, name_c.as_ptr(), fn_val) } < 0 {
                        if is_static {
                            unsafe { qjs::JS_FreeValue(ctx, target) };
                        }
                        unsafe { qjs::JS_FreeValue(ctx, prototype) };
                        return e.status_from_throw();
                    }
                } else if !desc.value.is_null() {
                    let val = match crate::value::napi_to_value_dup(e, desc.value) {
                        Some(v) => v,
                        None => {
                            if is_static {
                                unsafe { qjs::JS_FreeValue(ctx, target) };
                            }
                            unsafe { qjs::JS_FreeValue(ctx, prototype) };
                            return napi_status::napi_invalid_arg;
                        },
                    };
                    if unsafe { qjs::JS_SetPropertyStr(ctx, target, name_c.as_ptr(), val) } < 0 {
                        if is_static {
                            unsafe { qjs::JS_FreeValue(ctx, target) };
                        }
                        unsafe { qjs::JS_FreeValue(ctx, prototype) };
                        return e.status_from_throw();
                    }
                }
                if is_static {
                    unsafe { qjs::JS_FreeValue(ctx, target) };
                }
            }
        }
        let ctor_val = match crate::value::napi_to_value_dup(e, ctor) {
            Some(v) => v,
            None => {
                unsafe { qjs::JS_FreeValue(ctx, prototype) };
                return napi_status::napi_invalid_arg;
            },
        };
        if unsafe { qjs::JS_SetPropertyStr(ctx, ctor_val, c"prototype".as_ptr(), prototype) } < 0 {
            unsafe { qjs::JS_FreeValue(ctx, ctor_val) };
            return e.status_from_throw();
        }
        let ctor_dup = unsafe { qjs::JS_DupValue(ctx, ctor_val) };
        if unsafe { qjs::JS_SetPropertyStr(ctx, prototype, c"constructor".as_ptr(), ctor_dup) } < 0
        {
            unsafe { qjs::JS_FreeValue(ctx, ctor_val) };
            return e.status_from_throw();
        }
        // Mark as constructor so `class X extends NapiClass` works in QuickJS
        // (JS_IsConstructor must be true for the parent).
        unsafe {
            qjs::JS_SetConstructorBit(ctx, ctor_val, true);
        }
        unsafe { qjs::JS_FreeValue(ctx, ctor_val) };
        unsafe {
            *result = ctor;
        }
        napi_status::napi_ok
    })
}

// --- Instance data / cleanup ---

#[no_mangle]
pub unsafe extern "C" fn napi_set_instance_data(
    env: napi_env,
    data: *mut c_void,
    finalize_cb: napi_finalize,
    finalize_hint: *mut c_void,
) -> napi_status {
    if env.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        e.instance_data.insert(0, data);
        if finalize_cb.is_some() {
            e.instance_finalize = Some((finalize_cb, finalize_hint));
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_instance_data(
    env: napi_env,
    data: *mut *mut c_void,
) -> napi_status {
    if env.is_null() || data.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        unsafe {
            *data = e.instance_data.get(&0).copied().unwrap_or(ptr::null_mut());
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_add_env_cleanup_hook(
    env: napi_env,
    fun: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> napi_status {
    if env.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        e.cleanup_hooks.push((fun, arg));
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_remove_env_cleanup_hook(
    env: napi_env,
    fun: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> napi_status {
    if env.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        e.cleanup_hooks
            .retain(|&(f, a)| f as usize != fun as usize || a != arg);
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_adjust_external_memory(
    env: napi_env,
    change_in_bytes: i64,
    adjusted_value: *mut i64,
) -> napi_status {
    if env.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        e.external_memory += change_in_bytes;
        if !adjusted_value.is_null() {
            unsafe {
                *adjusted_value = e.external_memory;
            }
        }
        napi_status::napi_ok
    })
}

// --- External / buffers / typed arrays (Tier B) ---

#[no_mangle]
pub unsafe extern "C" fn napi_create_external(
    env: napi_env,
    data: *mut c_void,
    finalize_cb: napi_finalize,
    finalize_hint: *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let obj = create_external_object(e, data, finalize_cb, finalize_hint);
        unsafe {
            *result = value_to_napi_owned(e, obj);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_external(
    env: napi_env,
    value: napi_value,
    result: *mut *mut c_void,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        unsafe {
            *result = get_external_pointer(e.ctx_ptr(), val).unwrap_or(ptr::null_mut());
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_arraybuffer(
    env: napi_env,
    byte_length: usize,
    data: *mut *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let buf = unsafe {
            let layout = std::alloc::Layout::from_size_align(byte_length.max(1), 1).unwrap();
            let ptr = std::alloc::alloc(layout);
            if !data.is_null() {
                *data = ptr as *mut c_void;
            }
            qjs::JS_NewArrayBuffer(
                ctx,
                ptr,
                byte_length as qjs::size_t,
                qjs::size_t::MAX,
                Some(arraybuffer_realloc),
                layout.size() as *mut c_void,
                false,
            )
        };
        unsafe {
            *result = value_to_napi_owned(e, buf);
        }
        napi_status::napi_ok
    })
}

unsafe extern "C" fn arraybuffer_realloc(
    rt: *mut qjs::JSRuntime,
    opaque: *mut c_void,
    ptr: *mut c_void,
    new_size: qjs::size_t,
) -> *mut c_void {
    if new_size == 0 {
        unsafe {
            arraybuffer_free(rt, opaque, ptr);
        }
    }
    ptr::null_mut()
}

unsafe extern "C" fn arraybuffer_free(
    _rt: *mut qjs::JSRuntime,
    opaque: *mut c_void,
    ptr: *mut c_void,
) {
    if !ptr.is_null() {
        let size = opaque as usize;
        if size > 0 {
            let layout = std::alloc::Layout::from_size_align(size, 1)
                .unwrap_or_else(|_| std::alloc::Layout::from_size_align(1, 1).unwrap());
            unsafe {
                std::alloc::dealloc(ptr as *mut u8, layout);
            }
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_arraybuffer_info(
    env: napi_env,
    arraybuffer: napi_value,
    data: *mut *mut c_void,
    byte_length: *mut usize,
) -> napi_status {
    if env.is_null() || arraybuffer.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, arraybuffer) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        let mut len: u64 = 0;
        let ptr = unsafe { qjs::JS_GetArrayBuffer(ctx, &mut len, val) };
        if !data.is_null() {
            unsafe {
                *data = ptr as *mut c_void;
            }
        }
        if !byte_length.is_null() {
            unsafe {
                *byte_length = len as usize;
            }
        }
        napi_status::napi_ok
    })
}

fn create_owned_buffer(
    e: &mut Env,
    length: usize,
    copy_from: Option<*const c_void>,
    out_data: *mut *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    let ctx = e.ctx_ptr();
    let layout = match std::alloc::Layout::from_size_align(length.max(1), 1) {
        Ok(l) => l,
        Err(_) => return napi_status::napi_invalid_arg,
    };
    let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
    if ptr.is_null() {
        return napi_status::napi_generic_failure;
    }
    if let Some(src) = copy_from {
        if length > 0 {
            unsafe {
                ptr::copy_nonoverlapping(src as *const u8, ptr, length);
            }
        }
    }
    let ab = unsafe {
        qjs::JS_NewArrayBuffer(
            ctx,
            ptr,
            length as qjs::size_t,
            qjs::size_t::MAX,
            Some(arraybuffer_realloc),
            layout.size() as *mut c_void,
            false,
        )
    };
    if unsafe { qjs::JS_IsException(ab) } {
        unsafe {
            arraybuffer_free(
                ptr::null_mut(),
                layout.size() as *mut c_void,
                ptr as *mut c_void,
            );
        }
        return e.status_from_throw();
    }
    let buf = unsafe { wrap_arraybuffer_as_buffer(ctx, ab) };
    if unsafe { qjs::JS_IsException(buf) } {
        return e.status_from_throw();
    }
    if !out_data.is_null() {
        unsafe {
            *out_data = ptr as *mut c_void;
        }
    }
    unsafe {
        *result = value_to_napi_owned(e, buf);
    }
    napi_status::napi_ok
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_buffer(
    env: napi_env,
    length: usize,
    data: *mut *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| create_owned_buffer(e, length, None, data, result))
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_buffer_copy(
    env: napi_env,
    length: usize,
    data: *const c_void,
    result_data: *mut *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() || (length > 0 && data.is_null()) {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        create_owned_buffer(e, length, Some(data), result_data, result)
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_external_buffer(
    env: napi_env,
    length: usize,
    data: *mut c_void,
    finalize_cb: napi_finalize,
    finalize_hint: *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() || (length > 0 && data.is_null()) {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let ab = unsafe {
            qjs::JS_NewArrayBuffer(
                ctx,
                data as *mut u8,
                length as qjs::size_t,
                qjs::size_t::MAX,
                None,
                ptr::null_mut(),
                false,
            )
        };
        if unsafe { qjs::JS_IsException(ab) } {
            return e.status_from_throw();
        }
        if finalize_cb.is_some()
            && !e
                .finalizers
                .add(ctx, ab, data, finalize_cb, finalize_hint, e.as_napi_env())
        {
            unsafe { qjs::JS_FreeValue(ctx, ab) };
            return napi_status::napi_generic_failure;
        }
        let buf = unsafe { wrap_arraybuffer_as_buffer(ctx, ab) };
        if unsafe { qjs::JS_IsException(buf) } {
            return e.status_from_throw();
        }
        unsafe {
            *result = value_to_napi_owned(e, buf);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_buffer_info(
    env: napi_env,
    value: napi_value,
    data: *mut *mut c_void,
    length: *mut usize,
) -> napi_status {
    if env.is_null() || value.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        let mut byte_offset: qjs::size_t = 0;
        let mut byte_length: qjs::size_t = 0;
        let mut bytes_per_element: qjs::size_t = 0;
        let ab = unsafe {
            qjs::JS_GetTypedArrayBuffer(
                ctx,
                val,
                &mut byte_offset,
                &mut byte_length,
                &mut bytes_per_element,
            )
        };
        if unsafe { qjs::JS_IsException(ab) } {
            let exc = unsafe { qjs::JS_GetException(ctx) };
            unsafe { qjs::JS_FreeValue(ctx, exc) };
            return napi_status::napi_invalid_arg;
        }
        let mut ab_len: qjs::size_t = 0;
        let base = unsafe { qjs::JS_GetArrayBuffer(ctx, &mut ab_len, ab) };
        unsafe { qjs::JS_FreeValue(ctx, ab) };
        if base.is_null() {
            return napi_status::napi_invalid_arg;
        }
        let ptr = unsafe { base.add(byte_offset as usize) };
        if !data.is_null() {
            unsafe {
                *data = ptr as *mut c_void;
            }
        }
        if !length.is_null() {
            unsafe {
                *length = byte_length as usize;
            }
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_typedarray(
    env: napi_env,
    type_: napi_typedarray_type,
    length: usize,
    arraybuffer: napi_value,
    byte_offset: usize,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || arraybuffer.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let ab = match crate::value::napi_to_value_dup(e, arraybuffer) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let offset_val = new_int64(byte_offset as i64);
        let length_val = new_int64(length as i64);
        let mut argv = [ab, offset_val, length_val];
        let js_type = napi_to_js_typedarray_type(type_);
        let ta = unsafe { qjs::JS_NewTypedArray(ctx, 3, argv.as_mut_ptr(), js_type) };
        unsafe {
            qjs::JS_FreeValue(ctx, ab);
            qjs::JS_FreeValue(ctx, offset_val);
            qjs::JS_FreeValue(ctx, length_val);
        }
        if unsafe { qjs::JS_IsException(ta) } {
            return napi_status::napi_pending_exception;
        }
        unsafe {
            *result = value_to_napi_owned(e, ta);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_add_finalizer(
    env: napi_env,
    js_object: napi_value,
    finalize_data: *mut c_void,
    finalize_cb: napi_finalize,
    finalize_hint: *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || js_object.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let obj = match crate::value::napi_to_value(e, js_object) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        if !e.finalizers.add(
            e.ctx_ptr(),
            obj,
            finalize_data,
            finalize_cb,
            finalize_hint,
            e.as_napi_env(),
        ) {
            return napi_status::napi_generic_failure;
        }
        if !result.is_null() {
            unsafe {
                *result = js_object;
            }
        }
        napi_status::napi_ok
    })
}

// --- BigInt ---

#[no_mangle]
pub unsafe extern "C" fn napi_create_bigint_int64(
    env: napi_env,
    value: i64,
    result: *mut napi_value,
) -> napi_status {
    if env.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let ctx = e.ctx_ptr();
        let val = unsafe { qjs::JS_NewBigInt64(ctx, value) };
        unsafe {
            *result = value_to_napi_owned(e, val);
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_bigint_int64(
    env: napi_env,
    value: napi_value,
    result: *mut i64,
    lossless: *mut bool,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        let mut out = 0i64;
        if unsafe { qjs::JS_ToBigInt64(ctx, &mut out as *mut _, val) } < 0 {
            return e.status_from_throw();
        }
        unsafe {
            *result = out;
            if !lossless.is_null() {
                *lossless = true;
            }
        }
        napi_status::napi_ok
    })
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_bigint_words(
    env: napi_env,
    value: napi_value,
    sign_bit: *mut c_int,
    word_count: *mut usize,
    words: *mut u64,
) -> napi_status {
    if env.is_null() || value.is_null() || word_count.is_null() {
        return napi_status::napi_invalid_arg;
    }
    with_env(env, |e| {
        let val = match crate::value::napi_to_value(e, value) {
            Some(v) => v,
            None => return napi_status::napi_invalid_arg,
        };
        let ctx = e.ctx_ptr();
        if !unsafe { qjs::JS_IsBigInt(val) } {
            return napi_status::napi_bigint_expected;
        }
        let atom = unsafe { qjs::JS_NewAtom(ctx, c"toString".as_ptr()) };
        let radix = new_int32(16);
        let mut args = [radix];
        let str_val = unsafe { qjs::JS_Invoke(ctx, val, atom, 1, args.as_mut_ptr()) };
        unsafe { qjs::JS_FreeAtom(ctx, atom) };
        if unsafe { qjs::JS_IsException(str_val) } {
            return e.status_from_throw();
        }
        let mut hex_len: qjs::size_t = 0;
        let hex_ptr = unsafe { qjs::JS_ToCStringLen2(ctx, &mut hex_len, str_val, false) };
        if hex_ptr.is_null() {
            unsafe { qjs::JS_FreeValue(ctx, str_val) };
            return e.status_from_throw();
        }
        let hex_str = unsafe {
            std::str::from_utf8(std::slice::from_raw_parts(
                hex_ptr as *const u8,
                hex_len as usize,
            ))
        }
        .unwrap_or("0");
        let (sign, digits) = if let Some(rest) = hex_str.strip_prefix('-') {
            (1 as c_int, rest)
        } else {
            (0 as c_int, hex_str)
        };
        let mut parsed_words = Vec::new();
        if digits != "0" && !digits.is_empty() {
            for chunk in digits.as_bytes().rchunks(16) {
                let chunk_str = std::str::from_utf8(chunk).unwrap_or("0");
                let word = u64::from_str_radix(chunk_str, 16).unwrap_or(0);
                parsed_words.push(word);
            }
        }
        unsafe {
            qjs::JS_FreeCString(ctx, hex_ptr);
            qjs::JS_FreeValue(ctx, str_val);
        }
        if !sign_bit.is_null() {
            unsafe {
                *sign_bit = sign;
            }
        }
        let total_words = parsed_words.len();
        if !words.is_null() {
            let cap = unsafe { *word_count };
            let copy_n = cap.min(total_words);
            if copy_n > 0 {
                unsafe {
                    ptr::copy_nonoverlapping(parsed_words.as_ptr(), words, copy_n);
                }
            }
        }
        unsafe {
            *word_count = total_words;
        }
        napi_status::napi_ok
    })
}

// --- Stub: uv event loop ---

#[no_mangle]
pub unsafe extern "C" fn napi_get_uv_event_loop(
    _env: napi_env,
    loop_: *mut *mut c_void,
) -> napi_status {
    if !loop_.is_null() {
        unsafe {
            *loop_ = ptr::null_mut();
        }
    }
    napi_status::napi_generic_failure
}

// Re-export refs and wrap functions are in their modules
