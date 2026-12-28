// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::io;

use lexe_async_hooks::NativeRequest;

use rquickjs::{function::Args, Ctx, Exception, Function, Null, Result, Value};

pub use lexe_utils::fs_error::{
    create_fs_error, io_error_code, throw_fs_dest_error, throw_fs_error,
};

/// rquickjs callbacks have no JS stack frame of their own. Preserve
/// the public synchronous API at the boundary where a syscall failed.
pub(crate) fn sync_error(
    ctx: &Ctx<'_>,
    err: io::Error,
    syscall: &str,
    path: &str,
    api: &str,
) -> rquickjs::Error {
    api_error(ctx, err, syscall, path, &format!("Object.{api} (node:fs)"))
}

/// An async Rust function that fails after yielding has no active JS
/// frame. Retain the API boundary when constructing its rejection.
pub(crate) fn promise_error(
    ctx: &Ctx<'_>,
    err: io::Error,
    syscall: &str,
    path: &str,
    api: &str,
) -> rquickjs::Error {
    api_error(
        ctx,
        err,
        syscall,
        path,
        &format!("async Object.{api} (node:internal/fs/promises)"),
    )
}

fn api_error(
    ctx: &Ctx<'_>,
    err: io::Error,
    syscall: &str,
    path: &str,
    frame: &str,
) -> rquickjs::Error {
    let error = match create_fs_error(ctx, err, syscall, path) {
        Ok(error) => error,
        Err(err) => return err,
    };
    let object = error.as_object();
    if let Ok(stack) = object.get::<_, String>("stack") {
        if stack.starts_with("    at ") || stack == "Error" || stack.is_empty() {
            let message = object.get::<_, String>("message").unwrap_or_default();
            let rest = if stack.starts_with("    at ") {
                stack.trim_end()
            } else {
                ""
            };
            let mut text = format!("Error: {message}\n    at {frame}");
            if !rest.is_empty() {
                text.push('\n');
                text.push_str(rest);
            }
            if let Err(e) = object.set("stack", text) {
                return e;
            }
            if frame.starts_with("async ") && rest.is_empty() {
                // The first JS awaiter can add its own frame to this boundary.
                unsafe { rquickjs::qjs::JS_RecordHostErrorStack(object.as_raw()) };
            }
        }
    }
    error.throw()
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
