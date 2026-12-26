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

/// Owned error data is the only part of a thrown JS exception that may
/// outlive its worker runtime. Never send a QuickJS value across threads.
#[derive(Clone, Debug, Default)]
pub struct WorkerError {
    name: String,
    message: String,
    stack: Option<String>,
    code: Option<String>,
}

impl From<String> for WorkerError {
    fn from(message: String) -> Self {
        Self {
            message,
            ..Self::default()
        }
    }
}

impl From<CaughtError<'_>> for WorkerError {
    fn from(error: CaughtError<'_>) -> Self {
        match error {
            CaughtError::Exception(error) => Self::capture(&error),
            other => other.to_string().into(),
        }
    }
}

impl WorkerError {
    pub fn init_failed(message: String) -> Self {
        Self {
            name: "Error".into(),
            message,
            code: Some("ERR_WORKER_INIT_FAILED".into()),
            ..Self::default()
        }
    }

    pub fn capture(error: &Exception<'_>) -> Self {
        let obj = error.as_object();
        // User-defined accessors can throw. An error reporting a failure
        // must not replace it or leave another pending exception.
        let field = |key: &str| obj.get::<_, String>(key).catch(obj.ctx()).ok();
        Self {
            name: field("name").unwrap_or_default(),
            message: field("message").unwrap_or_default(),
            code: field("code"),
            stack: field("stack"),
        }
    }

    pub fn into_exception<'js>(self, ctx: &Ctx<'js>) -> Result<rquickjs::Object<'js>> {
        use crate::primordials::{BasePrimordials, Primordial};
        let ctor = match self.name.as_str() {
            "TypeError" => BasePrimordials::get(ctx)?.constructor_type_error.clone(),
            "RangeError" => BasePrimordials::get(ctx)?.constructor_range_error.clone(),
            "SyntaxError" | "ReferenceError" | "EvalError" | "URIError" => {
                ctx.globals().get(self.name)?
            },
            _ => BasePrimordials::get(ctx)?.constructor_error.clone(),
        };
        let error: rquickjs::Object = ctor.construct((self.message,))?;
        if let Some(code) = self.code {
            error.set("code", code)?;
        }
        if let Some(stack) = self.stack {
            error.prop("stack", Property::from(stack).writable().configurable())?;
        }
        Ok(error)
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

pub fn read_connection_reset<'js>(ctx: &Ctx<'js>, errno: Option<i32>) -> Result<Exception<'js>> {
    let error = system_error(ctx, "read ECONNRESET")?;
    let obj = error.as_object();
    obj.set("code", "ECONNRESET")?;
    obj.set("syscall", "read")?;
    if let Some(errno) = errno {
        obj.set("errno", -errno)?;
    }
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

pub fn describe_argument(value: Option<&Value<'_>>) -> String {
    match value {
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
    }
}

pub fn invalid_arg(
    ctx: &Ctx<'_>,
    name: &str,
    expected: &str,
    value: Option<&Value<'_>>,
) -> rquickjs::Error {
    let target = match value.map(crate::object::proxy_target).transpose() {
        Ok(target) => target,
        Err(err) => return err,
    };
    let received = match target.as_ref() {
        Some(value) if value.is_symbol() => {
            let label = match value.as_symbol().unwrap().description() {
                Ok(label) => label,
                Err(err) => return err,
            };
            let label = label
                .as_string()
                .and_then(|s| s.to_string().ok())
                .unwrap_or_default();
            format!("type symbol (Symbol({label}))")
        },
        Some(value) if value.is_function() => {
            let label: Value = match value.as_object().unwrap().get("name") {
                Ok(label) => label,
                Err(err) => return err,
            };
            let label = label
                .as_string()
                .and_then(|s| s.to_string().ok())
                .unwrap_or_default();
            format!("function {label}")
        },
        other => describe_argument(other),
    };
    let kind = if name.contains('.') {
        "property"
    } else {
        "argument"
    };
    let msg = format!("The \"{name}\" {kind} must be of type {expected}. Received {received}");
    with_code(
        ctx,
        rquickjs::Exception::throw_type(ctx, &msg),
        "ERR_INVALID_ARG_TYPE",
    )
}
