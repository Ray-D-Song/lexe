// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use rquickjs::{
    object::Property, qjs, CatchResultExt, CaughtError, Ctx, Error, Exception, IntoJs, Result,
    Value,
};

/// Create the intrinsic exception in the provided realm, even when its
/// global constructor is hidden or has been replaced.
pub fn new_dom_exception<'js>(ctx: &Ctx<'js>, message: &str, name: &str) -> Result<Value<'js>> {
    let message = message.into_js(ctx)?;
    let name = name.into_js(ctx)?;
    let raw =
        unsafe { qjs::JS_NewDOMException(ctx.as_raw().as_ptr(), message.as_raw(), name.as_raw()) };
    let value = unsafe { Value::from_raw(ctx.clone(), raw) };
    if value.is_exception() {
        return Err(Error::Exception);
    }
    Ok(value)
}

/// Internal JS validators, evaluated in the calling realm.
pub fn validators<'js>(ctx: &Ctx<'js>) -> Result<rquickjs::Object<'js>> {
    ctx.eval(include_str!("validators.js"))
}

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
    pub fn out_of_memory() -> Self {
        Self {
            name: "Error".into(),
            message: "Worker terminated due to reaching memory limit: JS heap out of memory".into(),
            code: Some("ERR_WORKER_OUT_OF_MEMORY".into()),
            ..Self::default()
        }
    }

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
                ctx.globals().get(self.name.as_str())?
            },
            _ => BasePrimordials::get(ctx)?.constructor_error.clone(),
        };
        let error: rquickjs::Object = ctor.construct((self.message,))?;
        // The exception may be an Error with a custom name, e.g. a
        // DeprecationWarning promoted to an exception in a worker.
        if !self.name.is_empty()
            && error.get::<_, String>("name").ok().as_deref() != Some(&self.name)
        {
            error.prop("name", Property::from(self.name).writable().configurable())?;
        }
        if let Some(code) = self.code {
            error.set("code", code)?;
        }
        // Never substitute a parent-thread stack if the worker getter threw.
        let stack = match self.stack {
            Some(stack) => stack.into_js(ctx)?,
            None => Value::new_undefined(ctx.clone()),
        };
        error.prop("stack", Property::from(stack).writable().configurable())?;
        Ok(error)
    }
}

/// Return a native error with the same message descriptor as new Error().
pub fn system_error<'js>(ctx: &Ctx<'js>, message: &str) -> Result<Exception<'js>> {
    Exception::from_message(ctx.clone(), message)
}

/// Carry endpoint information through asynchronous connect/listen failures.
/// Node uses libuv's symbolic code, a negative errno and the original address.
pub fn socket_error<'js>(
    ctx: &Ctx<'js>,
    syscall: &str,
    err: &std::io::Error,
    address: &str,
    port: Option<u16>,
    local: Option<std::net::SocketAddr>,
) -> Result<Exception<'js>> {
    use std::io::ErrorKind;
    let (code, description) = match err.kind() {
        ErrorKind::AddrInUse => ("EADDRINUSE", "address already in use"),
        ErrorKind::AddrNotAvailable => ("EADDRNOTAVAIL", "address not available"),
        ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
        ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        ErrorKind::ConnectionRefused => ("ECONNREFUSED", "connection refused"),
        ErrorKind::ConnectionReset => ("ECONNRESET", "connection reset by peer"),
        ErrorKind::ConnectionAborted => ("ECONNABORTED", "software caused connection abort"),
        ErrorKind::NetworkUnreachable => ("ENETUNREACH", "network is unreachable"),
        ErrorKind::HostUnreachable => ("EHOSTUNREACH", "host is unreachable"),
        ErrorKind::TimedOut => ("ETIMEDOUT", "connection timed out"),
        ErrorKind::BrokenPipe => ("EPIPE", "broken pipe"),
        ErrorKind::Unsupported => ("ENOTSUP", "operation not supported on socket"),
        #[cfg(unix)]
        _ if err.raw_os_error() == Some(libc::ENOTSOCK) => {
            ("ENOTSOCK", "socket operation on non-socket")
        },
        #[cfg(unix)]
        _ if err.raw_os_error() == Some(libc::EBADF) => ("EBADF", "bad file descriptor"),
        #[cfg(unix)]
        _ if err.raw_os_error() == Some(libc::EAFNOSUPPORT) => {
            ("EAFNOSUPPORT", "address family not supported")
        },
        #[cfg(unix)]
        _ if err.raw_os_error() == Some(libc::EMSGSIZE) => ("EMSGSIZE", "message too long"),
        #[cfg(unix)]
        _ if err.raw_os_error() == Some(libc::EMFILE) => ("EMFILE", "too many open files"),
        #[cfg(unix)]
        _ if err.raw_os_error() == Some(libc::EPERM) => ("EPERM", "operation not permitted"),
        _ => ("EINVAL", "invalid argument"),
    };
    let mut message = format!("{syscall} {code}");
    if syscall == "listen" {
        message.push_str(&format!(": {description}"));
    }
    if !address.is_empty() {
        message.push_str(&format!(" {address}"));
    }
    if let Some(port) = port {
        message.push_str(&format!(":{port}"));
    }
    if let Some(addr) = local {
        message.push_str(&format!(" - Local ({}:{})", addr.ip(), addr.port()));
    }
    let error = system_error(ctx, &message)?;
    let obj = error.as_object();
    obj.set("syscall", syscall)?;
    obj.set("code", code)?;
    if let Some(errno) = err.raw_os_error() {
        obj.set("errno", -errno)?;
    }
    if !address.is_empty() {
        obj.set("address", address)?;
    }
    if let Some(port) = port {
        obj.set("port", port)?;
    }
    if let Some(addr) = local {
        obj.set("localAddress", addr.ip().to_string())?;
        obj.set("localPort", addr.port())?;
    }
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
/// Node keeps the original error name and renders its code only in toString.
pub fn set_code<'js>(error: &rquickjs::Object<'js>, code: &str) -> Result<()> {
    error.set("code", code)?;
    let format: rquickjs::Function = error.ctx().eval(
        "(function toString(){return this.name + ' [' + this.code + ']: ' + this.message;})",
    )?;
    error.prop(
        "toString",
        rquickjs::object::Property::from(format)
            .configurable()
            .writable(),
    )
}

pub fn with_code(ctx: &Ctx<'_>, thrown: Error, code: &str) -> Error {
    if !thrown.is_exception() {
        return thrown;
    }
    let value = ctx.catch();
    if let Some(error) = value.as_object() {
        if let Err(err) = set_code(error, code) {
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
        Some(v) if v.is_number() || v.is_big_int() => {
            let text = v
                .get::<rquickjs::convert::Coerced<String>>()
                .map(|s| s.0)
                .unwrap_or_default();
            if v.is_big_int() {
                format!("type bigint ({text}n)")
            } else {
                format!("type number ({text})")
            }
        },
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
    invalid_arg_with_expectation(ctx, name, &format!("of type {expected}"), value)
}

pub fn invalid_arg_with_expectation(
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
    let msg = format!("The \"{name}\" {kind} must be {expected}. Received {received}");
    with_code(
        ctx,
        rquickjs::Exception::throw_type(ctx, &msg),
        "ERR_INVALID_ARG_TYPE",
    )
}
