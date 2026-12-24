// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use rquickjs::{Ctx, Result};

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
