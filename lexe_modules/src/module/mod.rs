// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    marker::PhantomData,
    rc::Rc,
};

use lexe_utils::{ctx::CtxExt, module::ModuleInfo, result::ResultExt};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    object::Accessor,
    prelude::Func,
    qjs, Ctx, Error, Exception, Function, JsLifetime, Module, Object, Result, Value,
};

/// The CLI's watch child reports loaded files. Embedders install no observer.
static LOADED: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

pub fn observe_loaded_files(observer: fn(&str)) {
    let _ = LOADED.set(observer);
}

fn file_loaded(specifier: &str) {
    if let Some(observer) = LOADED.get() {
        observer(
            specifier
                .trim_start_matches(crate::CJS_IMPORT_PREFIX)
                .trim_start_matches(crate::CJS_LOADER_PREFIX),
        );
    }
}

pub mod compile_cache;
mod current_module;
pub mod extensions;
pub mod facade;
pub(crate) mod hooks;
pub mod import_load;
pub mod loader;
pub mod register_worker;
mod require;
pub mod resolver;
#[cfg(feature = "vm")]
mod shadow;
pub mod ts_strip;

use crate::CJS_IMPORT_PREFIX;

pub use facade::attach_process_get_builtin_module;
use facade::init_global_require;
use facade::init_module_facade;

#[derive(JsLifetime)]
pub struct ModuleNames<'js> {
    ordinary: HashSet<String>,
    enabled_node_only: HashSet<String>,
    disabled_node_only: HashSet<String>,
    _marker: PhantomData<&'js ()>,
}

impl ModuleNames<'_> {
    pub fn new(
        ordinary: HashSet<String>,
        enabled_node_only: HashSet<String>,
        disabled_node_only: HashSet<String>,
    ) -> Self {
        Self {
            ordinary,
            enabled_node_only,
            disabled_node_only,
            _marker: PhantomData,
        }
    }

    pub fn ordinary(&self) -> &HashSet<String> {
        &self.ordinary
    }

    pub fn enabled_node_only(&self) -> &HashSet<String> {
        &self.enabled_node_only
    }

    pub fn disabled_node_only(&self) -> &HashSet<String> {
        &self.disabled_node_only
    }

    pub fn get_list(&self) -> HashSet<String> {
        let mut list = self.ordinary.clone();
        if list.contains("util") {
            list.insert("sys".into());
        }
        for name in &self.enabled_node_only {
            list.insert(format!("node:{name}"));
        }
        for name in &self.disabled_node_only {
            list.insert(format!("node:{name}"));
        }
        list
    }

    pub fn is_builtin(&self, request: &str) -> bool {
        if matches!(request, "sys" | "node:sys") {
            return self.ordinary.contains("util");
        }
        let request = request.trim_end_matches('/');
        if let Some(bare) = request.strip_prefix("node:") {
            if self.disabled_node_only.contains(bare) {
                return false;
            }
            if self.enabled_node_only.contains(bare) {
                return true;
            }
            return self.ordinary.contains(bare);
        }
        self.ordinary.contains(request) && !self.enabled_node_only.contains(request)
    }

    pub fn is_known_disabled(&self, request: &str) -> bool {
        let request = request.trim_end_matches('/');
        if let Some(bare) = request.strip_prefix("node:") {
            return self.disabled_node_only.contains(bare);
        }
        self.disabled_node_only.contains(request)
    }

    pub fn disabled_node_builtin_error_request(&self, request: &str) -> Option<String> {
        let request = request.trim_end_matches('/');
        let bare = request.strip_prefix("node:")?;
        if self.disabled_node_only.contains(bare) {
            Some(request.to_string())
        } else {
            None
        }
    }

    pub fn resolve_builtin(&self, request: &str) -> Option<String> {
        if matches!(request, "sys" | "node:sys") && self.ordinary.contains("util") {
            return Some("util".into());
        }
        let request = request.trim_end_matches('/');
        if let Some(bare) = request.strip_prefix("node:") {
            if self.disabled_node_only.contains(bare) {
                return None;
            }
            if self.enabled_node_only.contains(bare) {
                return Some(format!("node:{bare}"));
            }
            if self.ordinary.contains(bare) {
                return Some(bare.to_string());
            }
            return None;
        }
        if self.disabled_node_only.contains(request) {
            return None;
        }
        if self.ordinary.contains(request) && !self.enabled_node_only.contains(request) {
            return Some(request.to_string());
        }
        None
    }
}

#[derive(Default)]
pub struct RequireState<'js> {
    pub cache: HashMap<Rc<str>, Value<'js>>,
    pub exports: HashMap<Rc<str>, Value<'js>>,
    pub progress: HashMap<Rc<str>, Object<'js>>,
    pub current_module: Option<Object<'js>>,
    pub requiring_esm: HashSet<Rc<str>>,
    #[cfg(feature = "process")]
    pub(super) warned_typescript: [bool; 2],
    pub(super) warned_typeless: HashSet<Box<str>>,
    pub(crate) warned_trailing_maps: HashSet<(Box<str>, Box<str>)>,
}

unsafe impl<'js> JsLifetime<'js> for RequireState<'js> {
    type Changed<'to> = RequireState<'to>;
}

#[derive(Clone, JsLifetime)]
struct Hook<'js> {
    resolve: Option<Function<'js>>,
    load: Option<Function<'js>>,
}

#[derive(JsLifetime)]
pub struct ModuleHookState<'js> {
    next_id: u64,
    dispatch: Option<Function<'js>>,
    hook_ids: Vec<u64>,
    initializing_builtin: bool,
    hooks: Vec<Hook<'js>>,
    imported_cjs: Option<rquickjs::Symbol<'js>>,
    pub worker: Option<register_worker::HooksWorkerClient>,
}

impl Default for ModuleHookState<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl ModuleHookState<'_> {
    fn new() -> Self {
        Self {
            next_id: 1,
            dispatch: None,
            hook_ids: Vec::new(),
            initializing_builtin: false,
            hooks: Vec::new(),
            imported_cjs: None,
            worker: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct ModuleCache<'js> {
    pub(crate) esm: HashMap<Rc<str>, Module<'js>>,
    pub(crate) next_inline: u64,
    pub(crate) hook_formats: HashMap<String, String>,
    // Successful file resolutions are scoped to the requesting module.
    pub(crate) esm_resolutions: HashMap<Box<str>, HashMap<Box<str>, Rc<str>>>,
    pub(crate) load_errors: HashMap<Rc<str>, Value<'js>>,
    pub(crate) cjs_lexer: Option<Function<'js>>,
}

unsafe impl<'js> JsLifetime<'js> for ModuleCache<'js> {
    type Changed<'to> = ModuleCache<'to>;
}

pub struct ModuleModule;

fn is_builtin(ctx: Ctx<'_>, name: rquickjs::function::Opt<Value<'_>>) -> Result<bool> {
    let Some(name) = name.0.as_ref().and_then(Value::as_string) else {
        return Ok(false);
    };
    let name = name.to_string()?;
    let module_names = ctx
        .userdata::<ModuleNames>()
        .ok_or_else(|| Exception::throw_reference(&ctx, "is_builtin is not supported"))?;

    Ok(module_names.is_builtin(name.trim_end_matches('/')))
}

pub fn register_hooks<'js>(ctx: Ctx<'js>, hooks_obj: Value<'js>) -> Result<Object<'js>> {
    let hooks_obj = hooks_obj
        .as_object()
        .ok_or_else(|| Exception::throw_type(&ctx, "The \"hooks\" argument must be an object"))?;

    let resolve_val: Value<'js> = hooks_obj.get("resolve")?;
    let resolve = if resolve_val.is_undefined() {
        None
    } else {
        Some(
            resolve_val
                .into_function()
                .ok_or_else(|| Exception::throw_type(&ctx, "hooks.resolve must be a function"))?,
        )
    };

    let load_val: Value<'js> = hooks_obj.get("load")?;
    let load = if load_val.is_undefined() {
        None
    } else {
        Some(
            load_val
                .into_function()
                .ok_or_else(|| Exception::throw_type(&ctx, "hooks.load must be a function"))?,
        )
    };

    let id = {
        let binding = ctx.userdata::<RefCell<ModuleHookState>>().or_throw(&ctx)?;
        let mut state = binding.borrow_mut();
        let id = state.next_id;
        state.next_id = state.next_id.saturating_add(1);
        // Keep `hooks` and `hook_ids` aligned when registered via `registerHooks`.
        let hooks_len = state.hooks.len();
        if state.hook_ids.len() != hooks_len {
            state.hook_ids.resize(hooks_len, 0);
        }
        // Node executes registerHooks in LIFO order: most recently registered runs first.
        state.hook_ids.insert(0, id);
        state.hooks.insert(0, Hook { resolve, load });
        id
    };

    let handle = Object::new(ctx.clone())?;
    handle.set(
        "deregister",
        Func::from(move |ctx: Ctx<'_>| -> Result<()> {
            if let Some(binding) = ctx.userdata::<RefCell<ModuleHookState>>() {
                let mut state = binding.borrow_mut();
                if let Some(pos) = state.hook_ids.iter().position(|&x| x == id) {
                    state.hook_ids.remove(pos);
                    if pos < state.hooks.len() {
                        state.hooks.remove(pos);
                    }
                }
            }
            Ok(())
        }),
    )?;

    Ok(handle)
}

impl ModuleDef for ModuleModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("Module")?;
        declare.declare("builtinModules")?;
        declare.declare("createRequire")?;
        declare.declare("isBuiltin")?;
        declare.declare("register")?;
        declare.declare("registerHooks")?;
        declare.declare("stripTypeScriptTypes")?;
        declare.declare("_nodeModulePaths")?;
        declare.declare("_resolveFilename")?;
        declare.declare("_resolveLookupPaths")?;
        declare.declare("_load")?;
        declare.declare("_findPath")?;
        declare.declare("_initPaths")?;
        declare.declare("_stat")?;
        declare.declare("_debug")?;
        declare.declare("_pathCache")?;
        declare.declare("_preloadModules")?;
        declare.declare("_readPackage")?;
        declare.declare("globalPaths")?;
        declare.declare("runMain")?;
        declare.declare("_cache")?;
        declare.declare("_extensions")?;
        for name in facade::MODULE_EXTRA_EXPORTS {
            declare.declare(name)?;
        }
        declare.declare("default")?;

        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let module_list = ctx
            .userdata::<ModuleNames>()
            .map_or_else(HashSet::new, |v| v.get_list());

        let module_ctor = if let Some(facade) = ctx.userdata::<RefCell<facade::ModuleFacadeState>>()
        {
            facade.borrow().constructor.clone()
        } else {
            init_module_facade(ctx, module_list.clone())?
        };

        exports.export("default", module_ctor.clone())?;
        // Named `Module` is the same constructor as `default` / `require("module").Module`.
        exports.export("Module", module_ctor.clone())?;
        exports.export(
            "builtinModules",
            module_ctor.get::<_, Value>("builtinModules")?,
        )?;
        exports.export(
            "createRequire",
            module_ctor.get::<_, Value>("createRequire")?,
        )?;
        exports.export("isBuiltin", Func::from(is_builtin))?;
        exports.export("register", module_ctor.get::<_, Value>("register")?)?;
        exports.export("registerHooks", Func::from(register_hooks))?;
        exports.export(
            "stripTypeScriptTypes",
            module_ctor.get::<_, Value>("stripTypeScriptTypes")?,
        )?;
        exports.export(
            "_nodeModulePaths",
            module_ctor.get::<_, Value>("_nodeModulePaths")?,
        )?;
        exports.export(
            "_resolveFilename",
            module_ctor.get::<_, Value>("_resolveFilename")?,
        )?;
        exports.export(
            "_resolveLookupPaths",
            module_ctor.get::<_, Value>("_resolveLookupPaths")?,
        )?;
        exports.export("_load", module_ctor.get::<_, Value>("_load")?)?;
        exports.export("_findPath", module_ctor.get::<_, Value>("_findPath")?)?;
        exports.export("_initPaths", module_ctor.get::<_, Value>("_initPaths")?)?;
        exports.export("_stat", module_ctor.get::<_, Value>("_stat")?)?;
        exports.export("_debug", module_ctor.get::<_, Value>("_debug")?)?;
        exports.export("_pathCache", module_ctor.get::<_, Value>("_pathCache")?)?;
        exports.export(
            "_preloadModules",
            module_ctor.get::<_, Value>("_preloadModules")?,
        )?;
        exports.export("_readPackage", module_ctor.get::<_, Value>("_readPackage")?)?;
        exports.export("globalPaths", module_ctor.get::<_, Value>("globalPaths")?)?;
        exports.export("runMain", module_ctor.get::<_, Value>("runMain")?)?;
        exports.export("_cache", module_ctor.get::<_, Value>("_cache")?)?;
        exports.export("_extensions", module_ctor.get::<_, Value>("_extensions")?)?;
        for name in facade::MODULE_EXTRA_EXPORTS {
            exports.export(name, module_ctor.get::<_, Value>(name)?)?;
        }

        Ok(())
    }
}

impl From<ModuleModule> for ModuleInfo<ModuleModule> {
    fn from(val: ModuleModule) -> Self {
        ModuleInfo {
            name: "module",
            module: val,
        }
    }
}

/// Tear down module-related context userdata before V8/context shutdown.
///
/// Clears JS `require.cache` and removes Rust userdata holding `Value`/`Object`/`Module`
/// references so QuickJS GC does not retain `JS_CONTEXT` roots after drop.
pub fn shutdown_context_state<'js>(ctx: &Ctx<'js>) -> Result<()> {
    // Drop ESM module environments (and their locals like `db`) before tearing down
    // the CJS require graph that native addons may still reference.
    unsafe {
        extern "C" {
            fn JS_FreeAllModules(ctx: *mut qjs::JSContext);
        }
        JS_FreeAllModules(ctx.as_raw().as_ptr());
    }
    {
        let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        for _ in 0..4 {
            ctx.run_gc();
            unsafe {
                qjs::JS_RunGC(rt);
            }
        }
    }

    // Only the module tables are ours. Never walk or mutate user exports
    // during teardown. Their properties may be accessors or proxy traps, and
    // the application can replace require, Object.keys or iterator methods.
    if let Some(binding) = ctx.userdata::<RefCell<facade::ModuleFacadeState>>() {
        let tables = {
            let state = binding.borrow();
            [state.cache.clone(), state.extensions.clone()]
        };
        for table in tables {
            let keys: Vec<_> = table.keys::<rquickjs::Atom>().collect::<Result<_>>()?;
            for key in keys {
                if table.remove(key).is_err() {
                    // A non-configurable property is released with the table.
                    ctx.catch();
                }
            }
        }
    }
    let global = ctx.globals();
    for key in ["require", "module", "exports"] {
        if global.remove(key).is_err() {
            ctx.catch();
        }
    }

    if let Some(binding) = ctx.userdata::<RefCell<RequireState>>() {
        let mut state = binding.borrow_mut();
        state.cache.clear();
        state.exports.clear();
        state.progress.clear();
        state.requiring_esm.clear();
        state.current_module = None;
    }

    if let Some(binding) = ctx.userdata::<RefCell<ModuleCache>>() {
        *binding.borrow_mut() = ModuleCache::default();
    }

    compile_cache::flush_dirty_to_disk(false);

    if let Some(binding) = ctx.userdata::<RefCell<ModuleHookState>>() {
        let worker_opt = {
            let mut state = binding.borrow_mut();
            state.dispatch = None;
            state.hook_ids.clear();
            state.hooks.clear();
            state.worker.take()
        };
        if let Some(worker) = worker_opt {
            worker.shutdown();
        }
    }

    unsafe {
        extern "C" {
            fn JS_ReleaseContextClassProtos(ctx: *mut qjs::JSContext);
            fn JS_FreeAllModules(ctx: *mut qjs::JSContext);
        }
        JS_FreeAllModules(ctx.as_raw().as_ptr());
        JS_ReleaseContextClassProtos(ctx.as_raw().as_ptr());
    }
    {
        let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        for _ in 0..8 {
            ctx.run_gc();
            unsafe {
                qjs::JS_RunGC(rt);
            }
        }
    }

    if ctx.userdata::<RefCell<RequireState>>().is_some() {
        ctx.remove_userdata::<RefCell<RequireState>>()
            .map_err(|_| Error::Unknown)?;
        if ctx.userdata::<RefCell<RequireState>>().is_some() {
            return Err(Error::Unknown);
        }
    }
    if ctx.userdata::<RefCell<ModuleCache>>().is_some() {
        ctx.remove_userdata::<RefCell<ModuleCache>>()
            .map_err(|_| Error::Unknown)?;
        if ctx.userdata::<RefCell<ModuleCache>>().is_some() {
            return Err(Error::Unknown);
        }
    }
    if ctx.userdata::<RefCell<ModuleHookState>>().is_some() {
        ctx.remove_userdata::<RefCell<ModuleHookState>>()
            .map_err(|_| Error::Unknown)?;
        if ctx.userdata::<RefCell<ModuleHookState>>().is_some() {
            return Err(Error::Unknown);
        }
    }
    if ctx
        .userdata::<RefCell<facade::ModuleFacadeState>>()
        .is_some()
    {
        ctx.remove_userdata::<RefCell<facade::ModuleFacadeState>>()
            .map_err(|_| Error::Unknown)?;
        if ctx
            .userdata::<RefCell<facade::ModuleFacadeState>>()
            .is_some()
        {
            return Err(Error::Unknown);
        }
    }

    Ok(())
}

pub fn init(ctx: &Ctx) -> Result<()> {
    let globals = ctx.globals();

    ctx.store_userdata(RefCell::new(RequireState::default()))?;
    ctx.store_userdata(RefCell::new(ModuleHookState::default()))?;
    ctx.store_userdata(RefCell::new(ModuleCache::default()))?;

    let module_list = ctx
        .userdata::<ModuleNames>()
        .map_or_else(HashSet::new, |v| v.get_list());
    init_module_facade(ctx, module_list)?;

    let exports_accessor = Accessor::new(
        |ctx| {
            struct Args<'js>(Ctx<'js>);
            let Args(ctx) = Args(ctx);
            let name = ctx.get_script_or_module_name()?;
            let name = name.trim_start_matches(CJS_IMPORT_PREFIX);

            let binding = ctx.userdata::<RefCell<RequireState>>().unwrap();
            let mut state = binding.borrow_mut();

            if let Some(value) = state.exports.get(name) {
                Ok::<_, Error>(value.clone())
            } else {
                let obj = Object::new(ctx.clone())?.into_value();
                state.exports.insert(name.into(), obj.clone());
                Ok::<_, Error>(obj)
            }
        },
        |ctx, exports| {
            struct Args<'js>(Ctx<'js>, Value<'js>);
            let Args(ctx, exports) = Args(ctx, exports);
            let name = ctx.get_script_or_module_name()?;
            let name = name.trim_start_matches(CJS_IMPORT_PREFIX);
            let binding = ctx.userdata::<RefCell<RequireState>>().unwrap();
            let mut state = binding.borrow_mut();
            state.exports.insert(name.into(), exports);
            Ok::<_, Error>(())
        },
    )
    .configurable()
    .enumerable();

    init_global_require(ctx)?;

    let module_instance = facade::get_or_create_module_record(
        ctx,
        &facade::canonical_parent_filename(ctx, None)?,
        None,
    )?;
    module_instance.prop("exports", exports_accessor)?;
    // Script-level lexical declarations may shadow the CommonJS globals.
    globals.prop(
        "module",
        rquickjs::object::Property::from(module_instance)
            .configurable()
            .writable(),
    )?;
    globals.prop("exports", exports_accessor)?;

    Ok(())
}
