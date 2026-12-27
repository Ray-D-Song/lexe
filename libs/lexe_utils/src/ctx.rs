// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use rquickjs::{
    function::{Args, IntoArgs},
    Ctx, Function, Object, Result, Value,
};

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
