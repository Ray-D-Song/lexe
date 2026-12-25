//! Validation shared by descriptor, path and FileHandle entry points.
//! Keep the original JS value until the type and bounds have been checked.
use lexe_utils::error::invalid_arg;
use rquickjs::{Ctx, Result, Value};

use crate::fd_sync::{throw_invalid_arg_value, throw_out_of_range};

pub(crate) const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

pub(crate) fn integer(
    ctx: &Ctx<'_>,
    value: &Value<'_>,
    name: &str,
    min: f64,
    max: f64,
) -> Result<f64> {
    let n = value
        .as_number()
        .ok_or_else(|| invalid_arg(ctx, name, "number", Some(value)))?;
    if n.fract() != 0.0 {
        return Err(throw_out_of_range(
            ctx,
            &format!(
                "The value of \"{name}\" is out of range. It must be an integer. Received {n}"
            ),
        ));
    }
    if n < min || n > max {
        return Err(throw_out_of_range(ctx, &format!("The value of \"{name}\" is out of range. It must be >= {min} && <= {max}. Received {n}")));
    }
    Ok(n)
}

pub(crate) fn fd(ctx: &Ctx<'_>, value: &Value<'_>) -> Result<i32> {
    Ok(integer(ctx, value, "fd", 0., i32::MAX as f64)? as i32)
}

pub(crate) fn length(ctx: &Ctx<'_>, value: Option<&Value<'_>>) -> Result<u64> {
    let Some(value) = value.filter(|v| !v.is_undefined()) else {
        return Ok(0);
    };
    Ok(integer(ctx, value, "len", -MAX_SAFE_INTEGER, MAX_SAFE_INTEGER)?.max(0.) as u64)
}

pub(crate) fn mode(ctx: &Ctx<'_>, value: &Value<'_>) -> Result<u32> {
    if let Some(text) = value.as_string() {
        let s = text.to_string()?;
        if s.is_empty() || !s.bytes().all(|b| matches!(b, b'0'..=b'7')) {
            return Err(throw_invalid_arg_value(ctx, &format!("The argument 'mode' must be a 32-bit unsigned integer or an octal string. Received '{s}'")));
        }
        return u32::from_str_radix(&s, 8)
            .map_err(|_| throw_out_of_range(ctx, "The value of \"mode\" is out of range"));
    }
    Ok(integer(ctx, value, "mode", 0., u32::MAX as f64)? as u32)
}
