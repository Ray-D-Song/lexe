use lexe_events::Emitter;
use lexe_timers::IdleTimeout;
use lexe_utils::error::{invalid_arg, out_of_range};
use rquickjs::{Class, Ctx, Function, Result, Value};

pub(super) fn set<'js, T: Emitter<'js>>(
    timer: &IdleTimeout,
    ctx: &Ctx<'js>,
    target: Class<'js, T>,
    ms: Option<Value<'js>>,
    cb: Option<Value<'js>>,
) -> Result<()> {
    let ms = milliseconds(ctx, ms)?;
    if let Some(cb) = callback(ctx, cb)? {
        if ms == 0 {
            T::remove_event_listener_str(target.clone(), ctx, "timeout", cb)?;
        } else {
            T::add_event_listener_str(target.clone(), ctx, "timeout", cb, false, true)?;
        }
    }
    let context = ctx.clone();
    timer.arm(ctx, ms, move || {
        T::emit_str(target, &context, "timeout", vec![], false)
    });
    Ok(())
}

pub(super) fn callback<'js>(
    ctx: &Ctx<'js>,
    value: Option<Value<'js>>,
) -> Result<Option<Function<'js>>> {
    let Some(value) = value.filter(|v| !v.is_undefined()) else {
        return Ok(None);
    };
    if let Some(f) = value.as_function() {
        return Ok(Some(f.clone()));
    }
    Err(invalid_arg(ctx, "callback", "function", Some(&value)))
}

fn milliseconds<'js>(ctx: &Ctx<'js>, value: Option<Value<'js>>) -> Result<u64> {
    let Some(n) = value.as_ref().and_then(Value::as_number) else {
        return Err(invalid_arg(ctx, "msecs", "number", value.as_ref()));
    };
    if n >= 0.0 && n.is_finite() {
        return Ok((n as u64).min(i32::MAX as u64));
    }
    Err(out_of_range(
        ctx,
        "Timeout must be a finite, nonnegative number",
    ))
}
