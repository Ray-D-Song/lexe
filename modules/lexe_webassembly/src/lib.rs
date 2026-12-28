// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! `lexe_webassembly`: the core WebAssembly JavaScript API and `node:wasi`,
//! backed by `wasmz`.

mod buffer_source;
mod descriptor;
mod engine;
mod errors;
pub mod esm;
mod func_wrapper;
mod global;
mod host_state;
mod instance;
mod memory;
mod module;
mod realm;
mod store_access;
mod table;
mod top_level;
mod value_conv;
pub mod wasi;

use std::{any::Any, sync::Arc};

use rquickjs::{
    atom::PredefinedAtom, class::Class, object::Property, Ctx, IntoJs, Object, Result, Value,
};

use global::WasmGlobal;
use instance::WasmInstance;
use memory::WasmMemory;
use module::WasmModule;
use table::WasmTable;

/// Registers native class `C` (JS-visible name `C::NAME`, e.g. `"Module"`) as
/// a non-enumerable, writable, configurable data property on `namespace`,
/// matching Node's own property descriptors for these constructors (and the
/// pattern already used for `CompileError`/`LinkError`/`RuntimeError` in
/// [`errors::install`]) rather than `Class::define`'s plain (enumerable)
/// assignment.
fn install_class<'js, C: rquickjs::class::JsClass<'js> + 'js>(
    ctx: &Ctx<'js>,
    namespace: &Object<'js>,
) -> Result<()> {
    let ctor = Class::<C>::create_constructor(ctx)?
        .expect("WebAssembly native classes always define a constructor");
    if let Some(prototype) = Class::<C>::prototype(ctx)? {
        lexe_utils::class::enumerable_members(&prototype)?;
    }
    if C::NAME == "Module" {
        for method in ["imports", "exports", "customSections"] {
            ctor.prop(method, lexe_utils::class::Enumerable)?;
        }
    }
    namespace.prop(C::NAME, Property::from(ctor).writable().configurable())?;
    Ok(())
}

/// Installs a fresh `WebAssembly` global (namespace object, native classes,
/// error subclasses, and top-level methods) plus this realm's private
/// `wasmi::Store` state (see [`realm::install`]) on `ctx`.
///
/// Must be called at most once per QuickJS context. Every `Instance`/
/// `Memory`/`Table`/`Global`/exported-function/callback object created
/// through the resulting `WebAssembly` is scoped to (and only usable
/// within) this one context; using one from a *different* context throws a
/// `LinkError` (see `realm::WasmRealm`'s per-object `realm_id` checks).
fn extract_wasm_module_handle(
    _ctx: &Ctx<'_>,
    value: &Value<'_>,
    _for_wire: bool,
) -> Result<Option<Arc<dyn Any + Send + Sync>>> {
    let Ok(cls) = Class::<WasmModule>::from_value(value) else {
        return Ok(None);
    };
    let borrow = cls.borrow();
    Ok(Some(Arc::new((
        Arc::clone(&borrow.bytes),
        Arc::clone(&borrow.metadata),
    ))))
}

fn rebuild_wasm_module_value<'js>(
    ctx: &Ctx<'js>,
    handle: &Arc<dyn Any + Send + Sync>,
) -> Result<Option<Value<'js>>> {
    let Some(pair) = handle.downcast_ref::<(Arc<Vec<u8>>, Arc<module::ModuleMetadata>)>() else {
        return Ok(None);
    };
    let realm = realm::realm(ctx)?;
    let inner = wasmz::Module::compile(&realm.engine, &pair.0)
        .map_err(|err| realm.state.throw_compile_error(ctx, err.to_string()))?;
    let instance = Class::instance(
        ctx.clone(),
        WasmModule {
            inner: std::rc::Rc::new(inner),
            bytes: Arc::clone(&pair.0),
            metadata: Arc::clone(&pair.1),
        },
    )?;
    Ok(Some(instance.into_js(ctx)?))
}

fn is_exported_function<'js>(ctx: Ctx<'js>, value: Value<'js>) -> Result<bool> {
    Ok(realm::realm(&ctx)?.state.unwrap_func_key(&value).is_some())
}

pub fn init(ctx: &Ctx<'_>) -> Result<()> {
    lexe_utils::clone_wire::register_native_codec(lexe_utils::clone_wire::NativeCloneCodec {
        name: "WasmModule",
        transfer_only: false,
        try_extract: extract_wasm_module_handle,
        try_rebuild: rebuild_wasm_module_value,
    });
    lexe_utils::clone_wire::register_native_codec(lexe_utils::clone_wire::NativeCloneCodec {
        name: "WasmSharedMemory",
        transfer_only: false,
        try_extract: memory::extract_shared_memory,
        try_rebuild: memory::rebuild_shared_memory,
    });

    let namespace = Object::new(ctx.clone())?;

    let error_constructors = errors::install(ctx, &namespace)?;
    let _realm = realm::install(ctx, error_constructors)?;

    install_class::<WasmModule>(ctx, &namespace)?;
    install_class::<WasmInstance<'_>>(ctx, &namespace)?;
    install_class::<WasmMemory>(ctx, &namespace)?;
    install_class::<WasmTable>(ctx, &namespace)?;
    install_class::<WasmGlobal>(ctx, &namespace)?;
    let tags: rquickjs::Function = ctx.eval(include_str!("tags.js"))?;
    let resolver: rquickjs::Function = tags.call((
        namespace.clone(),
        rquickjs::prelude::Func::from(is_exported_function),
    ))?;
    realm::realm_data(ctx)?.prop("resolveWasmTag", Property::from(resolver))?;

    namespace.prop(
        PredefinedAtom::SymbolToStringTag,
        Property::from("WebAssembly").configurable(),
    )?;

    top_level::install(ctx, &namespace)?;
    ctx.globals().set("WebAssembly", namespace)?;
    Ok(())
}
