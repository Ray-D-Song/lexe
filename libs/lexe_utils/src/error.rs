// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use rquickjs::{
    object::Property, CatchResultExt, CaughtError, Ctx, Error, Exception, IntoJs, Result, Value,
};

pub trait ErrorExtensions<'js> {
    fn into_value(self, ctx: &Ctx<'js>) -> Result<Value<'js>>;
}

impl<'js> ErrorExtensions<'js> for Error {
    fn into_value(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Err::<(), _>(self).catch(ctx).unwrap_err().into_value(ctx)
    }
}

impl<'js> ErrorExtensions<'js> for CaughtError<'js> {
    fn into_value(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(match self {
            CaughtError::Error(err) => err.to_string().into_js(ctx)?,
            CaughtError::Exception(ex) => ex.into_value(),
            CaughtError::Value(val) => val,
        })
    }
}

/// Return a native error with the same message descriptor as new Error().
pub fn system_error<'js>(ctx: &Ctx<'js>, message: &str) -> Result<Exception<'js>> {
    let error = Exception::from_message(ctx.clone(), message)?;
    // rquickjs sets "message" by assignment, making it enumerable.
    error.as_object().remove("message")?;
    error
        .as_object()
        .prop("message", Property::from(message).writable().configurable())?;
    Ok(error)
}

// Use the intrinsic error classes even if the application has replaced the
// global constructors. Preserve any exception raised while adding the code.
pub fn with_code(ctx: &Ctx<'_>, thrown: Error, code: &str) -> Error {
    if !thrown.is_exception() {
        return thrown;
    }
    let value = ctx.catch();
    if let Some(error) = value.as_object() {
        if let Err(err) = error.set("code", code) {
            return err;
        }
    }
    ctx.throw(value)
}

pub fn out_of_range(ctx: &Ctx<'_>, message: &str) -> Error {
    with_code(
        ctx,
        rquickjs::Exception::throw_range(ctx, message),
        "ERR_OUT_OF_RANGE",
    )
}

pub fn invalid_arg(
    ctx: &Ctx<'_>,
    name: &str,
    expected: &str,
    value: Option<&Value<'_>>,
) -> rquickjs::Error {
    let received = match value {
        None => "undefined".into(),
        Some(v) if v.is_undefined() => "undefined".into(),
        Some(v) if v.is_null() => "null".into(),
        Some(v) if v.is_array() => "an instance of Array".into(),
        Some(v) if v.is_string() => format!(
            "type string ('{}')",
            v.as_string().unwrap().to_string().unwrap_or_default()
        ),
        Some(v) if v.is_object() => "an instance of Object".into(),
        Some(v) if v.is_number() => format!("type number ({})", v.as_number().unwrap()),
        Some(v) if v.is_bool() => format!("type boolean ({})", v.as_bool().unwrap()),
        Some(v) => format!("type {}", v.type_of().as_str()),
    };
    let msg = format!("The \"{name}\" argument must be of type {expected}. Received {received}");
    with_code(
        ctx,
        rquickjs::Exception::throw_type(ctx, &msg),
        "ERR_INVALID_ARG_TYPE",
    )
}
