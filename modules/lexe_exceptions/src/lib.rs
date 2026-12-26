// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_utils::primordials::{BasePrimordials, Primordial};
use rquickjs::{atom::PredefinedAtom, object::Property, qjs, Ctx, Error, IntoJs, Result, Value};

/// Use the engine's intrinsic class, including for exceptions created by
/// native APIs. Looking up a writable global here would change the brand
/// when user code replaces the constructor.
pub struct DOMException;

impl DOMException {
    pub fn new_with_name<'js>(
        ctx: &Ctx<'js>,
        name: DOMExceptionName,
        message: String,
    ) -> Result<Value<'js>> {
        new_dom_exception(ctx, &message, name.as_str())
    }
}

fn new_dom_exception<'js>(ctx: &Ctx<'js>, message: &str, name: &str) -> Result<Value<'js>> {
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

macro_rules! create_dom_exception {
    ($name:ident, $($variant:ident),+ $(,)?) => {
        #[derive(Debug)]
        pub enum $name {
            $(
                $variant,
            )+
            Other(String),
        }

        impl $name {
            pub fn as_str(&self) -> &str {
                match self {
                    $(
                        Self::$variant => stringify!($variant),
                    )+
                    Self::Other(value) => value,
                }
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                match value.as_str() {
                    $(
                        stringify!($variant) => Self::$variant,
                    )+
                    _ => Self::Other(value),
                }
            }
        }
    };
}

// https://webidl.spec.whatwg.org/#dfn-error-names-table
create_dom_exception!(
    DOMExceptionName,
    IndexSizeError,
    HierarchyRequestError,
    WrongDocumentError,
    InvalidCharacterError,
    NoModificationAllowedError,
    NotFoundError,
    NotSupportedError,
    InUseAttributeError,
    InvalidStateError,
    SyntaxError,
    InvalidModificationError,
    NamespaceError,
    InvalidAccessError,
    TypeMismatchError,
    SecurityError,
    NetworkError,
    AbortError,
    URLMismatchError,
    QuotaExceededError,
    TimeoutError,
    InvalidNodeTypeError,
    DataCloneError,
    EncodingError,
    NotReadableError,
    UnknownError,
    ConstraintError,
    DataError,
    TransactionInactiveError,
    ReadOnlyError,
    VersionError,
    OperationError,
    NotAllowedError,
    Error,
);

/// QuickJS CallSite only implements a subset of V8's API. Libraries such as
/// `depd` (pulled in by Next's `send`) call `isEval()` / `getEvalOrigin()` and
/// crash if they are missing. Patch the prototype once at startup.
const CALLSITE_POLYFILL_JS: &str = r#"(function () {
  if (typeof Error.captureStackTrace !== "function") {
    return;
  }
  const prev = Error.prepareStackTrace;
  Error.prepareStackTrace = function (_err, stack) {
    return stack;
  };
  try {
    const holder = {};
    Error.captureStackTrace(holder);
    const cs = holder.stack && holder.stack[0];
    if (!cs) {
      return;
    }
    const proto = Object.getPrototypeOf(cs);
    if (!proto || proto.__lexeCallSitePolyfill) {
      return;
    }
    const stubFalse = function () {
      return false;
    };
    const stubNull = function () {
      return null;
    };
    const stubUndef = function () {
      return undefined;
    };
    if (typeof proto.isEval !== "function") proto.isEval = stubFalse;
    if (typeof proto.isNative !== "function") proto.isNative = stubFalse;
    if (typeof proto.isConstructor !== "function") proto.isConstructor = stubFalse;
    if (typeof proto.isToplevel !== "function") proto.isToplevel = stubFalse;
    if (typeof proto.getEvalOrigin !== "function") proto.getEvalOrigin = stubUndef;
    if (typeof proto.getMethodName !== "function") proto.getMethodName = stubNull;
    if (typeof proto.getTypeName !== "function") proto.getTypeName = stubNull;
    if (typeof proto.getThis !== "function") proto.getThis = stubUndef;
    // V8 CallSite#toString — without this, stacks print as "at [object CallSite]".
    if (typeof proto.toString !== "function" || proto.toString === Object.prototype.toString) {
      proto.toString = function () {
        const fn = (typeof this.getFunctionName === "function" && this.getFunctionName()) || "";
        const file = (typeof this.getFileName === "function" && this.getFileName()) || "<anonymous>";
        const line = typeof this.getLineNumber === "function" ? this.getLineNumber() : null;
        const col = typeof this.getColumnNumber === "function" ? this.getColumnNumber() : null;
        const loc =
          line != null ? file + ":" + line + (col != null ? ":" + col : "") : file;
        return fn ? fn + " (" + loc + ")" : loc;
      };
    }
    proto.__lexeCallSitePolyfill = true;
  } finally {
    Error.prepareStackTrace = prev;
  }
})()"#;

#[derive(Clone)]
struct ClonedDomException {
    name: String,
    message: String,
    stack: String,
}

fn extract_dom_exception_handle(
    _ctx: &Ctx<'_>,
    value: &Value<'_>,
    _for_wire: bool,
) -> Result<Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>> {
    let mut message = qjs::JS_UNDEFINED;
    let mut name = qjs::JS_UNDEFINED;
    if !unsafe { qjs::JS_GetDOMExceptionInfo(value.as_raw(), &mut message, &mut name) } {
        return Ok(None);
    }
    // GetDOMExceptionInfo returns two owned string references.
    let message = unsafe { Value::from_raw(value.ctx().clone(), message) };
    let name = unsafe { Value::from_raw(value.ctx().clone(), name) };
    let cls = value.as_object().unwrap();
    let stack = cls
        .get::<_, Value>(PredefinedAtom::Stack)?
        .as_string()
        .map(|s| s.to_string())
        .transpose()?
        .unwrap_or_default();
    Ok(Some(std::sync::Arc::new(ClonedDomException {
        name: name.get::<String>()?,
        message: message.get::<String>()?,
        stack,
    })))
}

fn rebuild_dom_exception_value<'js>(
    ctx: &Ctx<'js>,
    handle: &std::sync::Arc<dyn std::any::Any + Send + Sync>,
) -> Result<Option<Value<'js>>> {
    let Some(cloned) = handle.downcast_ref::<ClonedDomException>() else {
        return Ok(None);
    };
    let ex = new_dom_exception(ctx, &cloned.message, &cloned.name)?;
    ex.as_object().unwrap().prop(
        PredefinedAtom::Stack,
        Property::from(cloned.stack.as_str())
            .writable()
            .configurable(),
    )?;
    Ok(Some(ex))
}

pub fn init(ctx: &Ctx<'_>) -> Result<()> {
    lexe_utils::clone_wire::register_native_codec(lexe_utils::clone_wire::NativeCloneCodec {
        name: "DOMException",
        transfer_only: false,
        try_extract: extract_dom_exception_handle,
        try_rebuild: rebuild_dom_exception_value,
    });

    let globals = ctx.globals();
    let init_marker = rquickjs::Symbol::new_global(ctx.clone(), "lexe.exceptions.initialized")?;
    if globals.contains_key(init_marker.clone())? {
        return Ok(());
    }
    globals.prop(init_marker, Property::from(true))?;

    BasePrimordials::init(ctx)?;

    if unsafe { qjs::JS_AddIntrinsicDOMException(ctx.as_raw().as_ptr()) } < 0 {
        return Err(Error::Exception);
    }
    let _: () = ctx.eval(CALLSITE_POLYFILL_JS)?;

    Ok(())
}
