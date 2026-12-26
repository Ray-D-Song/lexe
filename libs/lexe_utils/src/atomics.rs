// SPDX-License-Identifier: Apache-2.0
//! Async host side of QuickJS's shared Atomics wait queue.

use std::ffi::c_void;
use std::sync::Arc;
use std::time::Duration;

use rquickjs::{
    function::Rest, object::Property, qjs, Ctx, Error, Function, Object, Promise, Result, Value,
};
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::event_loop::{wait_until_io_unref, EventLoopRef};

pub fn install(ctx: &Ctx<'_>) -> Result<()> {
    if let Some(atomics) = ctx.globals().get::<_, Option<Object>>("Atomics")? {
        let wait = Function::new(ctx.clone(), wait_async)?
            .with_name("waitAsync")?
            .with_length(4)?;
        atomics.prop("waitAsync", Property::from(wait).writable().configurable())?;
    }
    Ok(())
}

struct Wait<'js> {
    // A queued address must retain its backing store even if JS drops the view.
    view: Value<'js>,
    signal: Arc<Notify>,
    ticket: *mut c_void,
}

impl Wait<'_> {
    fn finish(&mut self) -> bool {
        let ticket = std::mem::replace(&mut self.ticket, std::ptr::null_mut());
        // Finish unlinks under the same mutex as notify, before either the
        // signal or the view can be freed. Only the owning JS thread calls it.
        !ticket.is_null()
            && unsafe { qjs::JS_FinishAtomicsWait(self.view.ctx().as_raw().as_ptr(), ticket) }
    }
}

impl Drop for Wait<'_> {
    fn drop(&mut self) {
        self.finish();
    }
}

unsafe extern "C" fn wake(opaque: *mut c_void) {
    // May run on any worker under QuickJS's wait-list lock. Never run JS here.
    (&*opaque.cast::<Notify>()).notify_one();
}

fn wait_async<'js>(ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<Object<'js>> {
    let mut argv = [qjs::JS_UNDEFINED; 4];
    for (slot, value) in argv.iter_mut().zip(args.iter()) {
        *slot = value.as_raw();
    }
    let signal = Arc::new(Notify::new());
    let mut ticket = std::ptr::null_mut();
    let mut duration_ns = 0;
    let raw = unsafe {
        qjs::JS_AtomicsWaitAsync(
            ctx.as_raw().as_ptr(),
            argv.as_mut_ptr(),
            wake,
            Arc::as_ptr(&signal).cast_mut().cast(),
            &mut ticket,
            &mut duration_ns,
        )
    };
    let value = unsafe { Value::from_raw(ctx.clone(), raw) };
    if value.is_exception() {
        return Err(Error::Exception);
    }
    if ticket.is_null() {
        return wait_result(&ctx, false, value);
    }

    let mut wait = Wait {
        view: args[0].clone(),
        signal,
        ticket,
    };
    let deadline =
        (duration_ns != u64::MAX).then(|| Instant::now() + Duration::from_nanos(duration_ns));
    let (promise, resolve, _) = Promise::new(&ctx)?;
    let result = wait_result(&ctx, true, promise.into_value())?;
    let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    let handle = EventLoopRef::new_unreferenced(rt as usize);
    ctx.spawn(async move {
        tokio::select! {
            biased;
            _ = wait.signal.notified() => (),
            _ = async {
                if let Some(deadline) = deadline {
                    tokio::time::sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => (),
            _ = wait_until_io_unref(handle) => return,
        }
        let answer = if wait.finish() { "ok" } else { "timed-out" };
        if resolve.call::<_, ()>((answer,)).is_err() {
            resolve.ctx().catch();
        }
    });
    Ok(result)
}

fn wait_result<'js>(ctx: &Ctx<'js>, queued: bool, value: Value<'js>) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.prop(
        "async",
        Property::from(queued)
            .writable()
            .configurable()
            .enumerable(),
    )?;
    obj.prop(
        "value",
        Property::from(value).writable().configurable().enumerable(),
    )?;
    Ok(obj)
}
