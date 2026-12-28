// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! `WebAssembly.CompileError` / `WebAssembly.LinkError` / `WebAssembly.RuntimeError`
//! and the classification rules that decide, for any failure surfaced while
//! implementing the WebAssembly JS API, which JS error type it becomes:
//!
//! - Illegal JS-level arguments -> `TypeError` / `RangeError` (via the
//!   captured primordial constructors, never a re-read of `globalThis.Error`).
//! - Invalid or unsupported Wasm bytes -> `CompileError`.
//! - Missing imports / import type, realm or signature mismatch -> `LinkError`.
//! - Wasm traps (including a trapping `start` function) -> `RuntimeError`.
//! - A value thrown by a JS import callback is re-thrown as-is (identity
//!   preserved), never wrapped in a `RuntimeError`.

use crate::host_state::{ErrorConstructors, HostState};
use rquickjs::{
    function::Constructor, object::Property, Ctx, Exception, Function, Object, Persistent, Result,
    Value,
};

/// NativeError requires Error's internal slots, including Error.isError,
/// cause and stack capture. Construct via the realm's original Error while
/// preserving new.target for subclasses and ordinary calls without new.
pub fn install<'js>(ctx: &Ctx<'js>, namespace: &Object<'js>) -> Result<ErrorConstructors> {
    let factory: Function = ctx.eval(r#"((Error, construct) => name => {
        function WasmError(message) {
            return construct(Error, arguments, new.target || WasmError);
        }
        Object.setPrototypeOf(WasmError, Error);
        Object.defineProperty(WasmError, "name", { value: name, configurable: true });
        Object.setPrototypeOf(WasmError.prototype, Error.prototype);
        Object.defineProperty(WasmError.prototype, "name", { value: name, writable: true, configurable: true });
        Object.defineProperty(WasmError.prototype, "message", { value: "", writable: true, configurable: true });
        Object.defineProperty(WasmError, "prototype", { writable: false });
        return WasmError;
    })(Error, Reflect.construct)"#)?;
    let install_one = |name: &str| -> Result<_> {
        let ctor: Constructor = factory.call((name,))?;
        namespace.prop(name, Property::from(ctor.clone()).writable().configurable())?;
        Ok(Persistent::save(ctx, ctor))
    };
    Ok(ErrorConstructors {
        compile_error: install_one("CompileError")?,
        link_error: install_one("LinkError")?,
        runtime_error: install_one("RuntimeError")?,
    })
}

impl HostState {
    fn construct_error<'js>(
        &self,
        ctx: &Ctx<'js>,
        ctor: &rquickjs::Persistent<Constructor<'static>>,
        message: impl Into<String>,
    ) -> Result<Value<'js>> {
        let ctor: Constructor = ctor.clone().restore(ctx)?;
        let value: Value = ctor.construct((message.into(),))?;
        Ok(value)
    }

    pub fn compile_error<'js>(
        &self,
        ctx: &Ctx<'js>,
        message: impl Into<String>,
    ) -> Result<Value<'js>> {
        self.construct_error(ctx, &self.errors.compile_error, message)
    }

    pub fn link_error<'js>(
        &self,
        ctx: &Ctx<'js>,
        message: impl Into<String>,
    ) -> Result<Value<'js>> {
        self.construct_error(ctx, &self.errors.link_error, message)
    }

    pub fn runtime_error<'js>(
        &self,
        ctx: &Ctx<'js>,
        message: impl Into<String>,
    ) -> Result<Value<'js>> {
        let mut message = message.into();
        if message == "trap: out of bounds memory access" {
            message = "memory access out of bounds".into();
        }
        self.construct_error(ctx, &self.errors.runtime_error, message)
    }

    pub fn throw_compile_error(
        &self,
        ctx: &Ctx<'_>,
        message: impl Into<String>,
    ) -> rquickjs::Error {
        match self.compile_error(ctx, message) {
            Ok(value) => ctx.throw(value),
            Err(err) => err,
        }
    }

    pub fn throw_link_error(&self, ctx: &Ctx<'_>, message: impl Into<String>) -> rquickjs::Error {
        match self.link_error(ctx, message) {
            Ok(value) => ctx.throw(value),
            Err(err) => err,
        }
    }

    pub fn throw_runtime_error(
        &self,
        ctx: &Ctx<'_>,
        message: impl Into<String>,
    ) -> rquickjs::Error {
        match self.runtime_error(ctx, message) {
            Ok(value) => ctx.throw(value),
            Err(err) => err,
        }
    }

    /// Throws a `TypeError` via QuickJS's own internal `JS_ThrowTypeError`
    /// (through [`rquickjs::Exception::throw_type`]), which constructs the
    /// exception directly against the engine's internal error-class
    /// machinery rather than looking up `globalThis.TypeError` as a property
    /// -- i.e. it is *already* immune to a user replacing that global,
    /// exactly as the plan requires, with no captured `Persistent`
    /// constructor needed.
    pub fn throw_type_error(&self, ctx: &Ctx<'_>, message: impl Into<String>) -> rquickjs::Error {
        Exception::throw_type(ctx, &message.into())
    }

    /// See [`HostState::throw_type_error`]; same rationale for `RangeError`.
    pub fn throw_range_error(&self, ctx: &Ctx<'_>, message: impl Into<String>) -> rquickjs::Error {
        Exception::throw_range(ctx, &message.into())
    }
}

/// Classifies a `wasmz::Error` into Compile / Link / Runtime or unwraps a
/// preserved pending JS exception thrown inside a host import callback.
pub fn throw_wasmz_error(ctx: &Ctx<'_>, host: &HostState, error: wasmz::Error) -> rquickjs::Error {
    if matches!(error.kind(), wasmz::ErrorKind::HostTrap) {
        if let Some(value) = host.take_pending_exception(ctx) {
            return ctx.throw(value);
        }
    }
    match error.kind() {
        wasmz::ErrorKind::Compile => host.throw_compile_error(ctx, error.message()),
        wasmz::ErrorKind::Link => host.throw_link_error(ctx, error.message()),
        wasmz::ErrorKind::Runtime | wasmz::ErrorKind::HostTrap | wasmz::ErrorKind::Unknown => {
            host.throw_runtime_error(ctx, error.message())
        },
    }
}

/// Captures any live JS exception from `err` onto `host` and returns a sentinel
/// message for `wasmz::TrappableHostFunc`.
pub fn capture_js_error_for_wasmz(ctx: &Ctx<'_>, host: &HostState, err: rquickjs::Error) -> String {
    if err.is_exception() {
        host.set_pending_exception(ctx.catch());
        return crate::host_state::JS_EXCEPTION_SENTINEL.to_string();
    }
    err.to_string()
}

#[cfg(test)]
mod tests {
    use lexe_test::test_sync_with;

    /// Regression test for the reviewed bug: `new
    /// WebAssembly.CompileError(message)` (and `LinkError`/`RuntimeError`)
    /// must `ToString`-coerce `message` like every built-in `Error`
    /// subclass constructor, not require it to already be a JS string --
    /// an omitted argument or explicit `undefined` yields `""`, and every
    /// other value (including `null`, which stringifies to `"null"`) goes
    /// through ordinary JS `ToString`.
    #[tokio::test]
    async fn error_constructor_message_uses_to_string_coercion() {
        test_sync_with(|ctx| {
            crate::init(&ctx)?;
            let ok: bool = ctx.eval(
                r#"
                (() => {
                    if (new WebAssembly.CompileError(123).message !== "123") return false;
                    if (new WebAssembly.CompileError(null).message !== "null") return false;
                    if (new WebAssembly.CompileError(undefined).message !== "") return false;
                    if (new WebAssembly.CompileError().message !== "") return false;
                    if (new WebAssembly.CompileError("hi").message !== "hi") return false;
                    return true;
                })()
                "#,
            )?;
            assert!(ok);
            Ok(())
        })
        .await;
    }

    /// A `toString()`/`valueOf()` that itself throws must propagate with
    /// its exact original identity, not get swallowed or replaced by a
    /// synthetic `TypeError`.
    #[tokio::test]
    async fn error_constructor_message_thrown_value_identity_is_preserved() {
        test_sync_with(|ctx| {
            crate::init(&ctx)?;
            let ok: bool = ctx.eval(
                r#"
                (() => {
                    const thrown = {};
                    const message = { toString() { throw thrown; } };
                    try {
                        new WebAssembly.CompileError(message);
                        return false;
                    } catch (e) {
                        return e === thrown;
                    }
                })()
                "#,
            )?;
            assert!(ok);
            Ok(())
        })
        .await;
    }
}
