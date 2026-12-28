// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use rquickjs::{
    function::{Args, IntoArgs},
    Ctx, Function, Object, Result, Value,
};

/// Per-realm host slots, never exposed through the global object.
pub fn host_data<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let raw = unsafe { rquickjs::qjs::JS_GetContextHostData(ctx.as_raw().as_ptr()) };
    if unsafe { rquickjs::qjs::JS_IsException(raw) } {
        return Err(rquickjs::Error::Exception);
    }
    unsafe { Value::from_raw(ctx.clone(), raw) }
        .into_object()
        .ok_or(rquickjs::Error::Unknown)
}

/// Resolve snippets only for explicitly registered, embedded sources.
/// Keeping the original static slice avoids copying the whole file into JS.
pub fn register_builtin_source(
    ctx: &Ctx<'_>,
    name: &'static str,
    source: &'static str,
) -> Result<()> {
    let host = host_data(ctx)?;
    let lookup = Function::new(ctx.clone(), move |line: u32| {
        source
            .lines()
            .nth(line.saturating_sub(1) as usize)
            .map(str::to_owned)
    })?;
    host.set(name, lookup)
}

/// Expose a real native loader boundary in Error stacks. The guard is
/// private so the stack storage and both static strings outlive registration.
#[track_caller]
pub fn with_host_frame<T>(
    ctx: &Ctx<'_>,
    file: &'static std::ffi::CStr,
    name: &'static std::ffi::CStr,
    call: impl FnOnce() -> T,
) -> T {
    use rquickjs::qjs;
    struct Guard(*mut qjs::JSContext, *mut qjs::JSHostFrame);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { qjs::JS_LeaveHostFrame(self.0, self.1) }
        }
    }
    let site = std::panic::Location::caller();
    let mut storage = std::mem::MaybeUninit::<qjs::JSHostFrame>::uninit();
    let frame = storage.as_mut_ptr();
    let raw = ctx.as_raw().as_ptr();
    // SAFETY: The frame is never moved, and Guard unlinks it on unwind.
    unsafe {
        qjs::JS_EnterHostFrame(
            raw,
            frame,
            file.as_ptr(),
            name.as_ptr(),
            site.line() as i32,
            site.column() as i32,
        );
    }
    let _guard = Guard(raw, frame);
    call()
}

pub trait CtxExt {
    fn get_script_or_module_name(&self) -> Result<String>;
}

impl CtxExt for Ctx<'_> {
    fn get_script_or_module_name(&self) -> Result<String> {
        if let Some(name) = self.script_or_module_name(0) {
            name.to_string()
        } else {
            Ok(String::from("."))
        }
    }
}

/// QuickJS appends the receiver and the function to the job arguments.
/// Reserve both slots up front, including for three or four arguments where
/// rquickjs 0.12's Function::defer otherwise overflows its inline array.
pub fn defer_call<'js>(callback: &Function<'js>, args: impl IntoArgs<'js>) -> Result<()> {
    let mut call = Args::new(callback.ctx().clone(), args.num_args() + 2);
    args.into_args(&mut call)?;
    callback.defer_arg(call)
}

/// Schedule native API callbacks through process.nextTick so they inherit
/// normal error reporting, async hooks and ordering ahead of I/O.
pub fn next_tick<'js>(
    ctx: &Ctx<'js>,
    callback: Value<'js>,
    args: impl IntoArgs<'js>,
) -> Result<()> {
    if let Some(process) = ctx.globals().get::<_, Option<Object>>("process")? {
        let tick: Function = process.get("nextTick")?;
        let mut call = Args::new(ctx.clone(), args.num_args() + 1);
        call.this(process)?;
        call.push_arg(callback)?;
        args.into_args(&mut call)?;
        call.apply(&tick)
    } else {
        // A standalone module embedder may omit node:process.
        defer_call(&Function::from_value(callback)?, args)
    }
}

/// Queue a callback on the runtime's host queues. QuickJS takes a reference
/// to the callback and discards it with its owning context on interruption.
pub fn enqueue_host_job<'js>(
    ctx: Ctx<'js>,
    callback: rquickjs::Function<'js>,
    checkpoint: bool,
) -> Result<()> {
    let rc = unsafe {
        rquickjs::qjs::JS_EnqueueHostJob(
            ctx.as_raw().as_ptr(),
            callback.as_value().as_raw(),
            checkpoint,
        )
    };
    if rc < 0 {
        return Err(rquickjs::Error::Exception);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_tick_without_process_preserves_four_arguments() {
        let runtime = rquickjs::Runtime::new().unwrap();
        let ctx = rquickjs::Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let callback: Value = ctx
                .eval("((...args) => globalThis.result = args.join(','))")
                .unwrap();
            next_tick(&ctx, callback, (1, 2, 3, 4)).unwrap();
            assert!(ctx.execute_pending_job());
            assert_eq!(ctx.globals().get::<_, String>("result").unwrap(), "1,2,3,4");
        });
    }
}
