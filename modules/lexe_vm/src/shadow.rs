// SPDX-License-Identifier: Apache-2.0
//! The child is a QuickJS realm with its own intrinsics and module map.
//! Only the private bridge owns the realm. No runtime-wide context registry.
use rquickjs::{prelude::Func, qjs, Ctx, Error, Function, Result, Value};
use std::ptr::NonNull;

pub fn is_shadow(ctx: &Ctx<'_>) -> bool {
    unsafe { qjs::JS_IsShadowRealm(ctx.as_raw().as_ptr()) }
}

fn install<'js>(ctx: &Ctx<'js>) -> Result<Value<'js>> {
    let factory: Function = ctx.eval(include_str!("shadow.js"))?;
    factory.call((Func::from(create),))
}

fn create<'js>(parent: Ctx<'js>) -> Result<Value<'js>> {
    let child = unsafe {
        let raw = qjs::JS_NewContext(qjs::JS_GetRuntime(parent.as_raw().as_ptr()));
        let ptr = NonNull::new(raw).ok_or(Error::Allocation)?;
        qjs::JS_SetShadowRealm(raw);
        // from_raw retains a reference. Balance the original JS_NewContext.
        let child = Ctx::from_raw(ptr);
        qjs::JS_FreeContext(raw);
        child
    };
    super::context::install_child_globals(&child, true)?;
    install(&child)
}

pub fn init(ctx: &Ctx<'_>) -> Result<()> {
    if lexe_process::has_exec_flag("--experimental-shadow-realm") {
        install(ctx)?;
    }
    Ok(())
}
