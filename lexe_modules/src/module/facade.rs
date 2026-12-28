// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{cell::RefCell, collections::HashSet, ffi::CString};

use lexe_path as path;
use lexe_utils::{ctx::CtxExt, result::ResultExt};
use rquickjs::{
    function::{Constructor, Opt},
    prelude::{Func, This},
    qjs, Array, Ctx, Error, Exception, Function, JsLifetime, Object, Result, Value,
};

use crate::modules::path::resolve_path;
use crate::package::resolver::{node_module_paths, require_resolve_with_options};

use super::{
    extensions::{init_extensions_table, module_compile},
    register_hooks, ModuleNames, RequireState,
};

#[derive(JsLifetime)]
pub struct ModuleFacadeState<'js> {
    pub constructor: Constructor<'js>,
    pub(crate) native_stat: Function<'js>,
    pub(crate) cycle: Function<'js>,
    get_parent: Function<'js>,
    set_parent: Function<'js>,
    pub(crate) make_require: Function<'js>,
    pub(crate) cache_source_map: Function<'js>,
    pub(crate) record_failed_module: Function<'js>,
    pub(crate) global_paths: std::rc::Rc<Vec<String>>,
    pub cache: Object<'js>,
    pub extensions: Object<'js>,
    pub native_js_handler: Function<'js>,
    pub native_json_handler: Function<'js>,
    pub native_node_handler: Function<'js>,
}

#[derive(JsLifetime, Default)]
struct PreloadState(std::cell::Cell<bool>);

fn is_preloading(ctx: Ctx<'_>) -> bool {
    ctx.userdata::<PreloadState>().is_some_and(|s| s.0.get())
}

/// Share the normal loader and cache. Nested requires see isPreloading,
/// including when the same module is later accessed through its exports.
pub fn preload(ctx: &Ctx<'_>, files: &[String]) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let filename = match std::env::current_dir() {
        Ok(dir) => dir.join("[preload]").to_string_lossy().into_owned(),
        Err(_) => canonical_parent_filename(ctx, None)?,
    };
    let parent = module_constructor(ctx.clone(), Opt(Some(filename)), Opt(None))?;
    parent.set("id", "internal/preload")?;
    let _ = ctx.store_userdata(PreloadState::default());
    if let Some(s) = ctx.userdata::<PreloadState>() {
        s.0.set(true);
    }
    let result = files.iter().try_for_each(|file| {
        super::require::require_from_module(ctx.clone(), parent.clone(), file.clone(), true)
            .map(|_| ())
    });
    if let Some(s) = ctx.userdata::<PreloadState>() {
        s.0.set(false);
    }
    result
}

pub fn unknown_builtin_module(ctx: &Ctx<'_>, request: &str) -> Result<()> {
    let message = format!("No such built-in module: {request}");
    let error_ctor: Constructor = ctx.globals().get("Error")?;
    let err: Object = error_ctor.construct((message,))?;
    err.set("code", "ERR_UNKNOWN_BUILTIN_MODULE")?;
    Err(ctx.throw(err.into_value()))
}

pub fn module_not_found(ctx: &Ctx<'_>, request: &str, parent: &str) -> Result<()> {
    let message = format!("Cannot find module '{request}' from '{parent}'");
    let error_ctor: Constructor = ctx.globals().get("Error")?;
    let err: Object = error_ctor.construct((message,))?;
    err.set("code", "MODULE_NOT_FOUND")?;
    Err(ctx.throw(err.into_value()))
}

fn is_builtin_request(ctx: &Ctx<'_>, request: &str) -> bool {
    ctx.userdata::<ModuleNames>()
        .is_some_and(|names| names.is_builtin(request))
}

fn resolve_builtin_request(ctx: &Ctx<'_>, request: &str) -> Option<String> {
    ctx.userdata::<ModuleNames>()?.resolve_builtin(request)
}

fn resolve_builtin_request_for_resolve(ctx: &Ctx<'_>, request: &str) -> Option<String> {
    if request.ends_with('/') {
        return None;
    }
    resolve_builtin_request(ctx, request)
}

fn resolve_require_builtin_request(ctx: &Ctx<'_>, request: &str) -> Option<String> {
    let resolved = resolve_builtin_request_for_resolve(ctx, request)?;
    if request.starts_with("node:") {
        Some(request.to_string())
    } else {
        Some(resolved)
    }
}

pub fn canonical_parent_filename(ctx: &Ctx<'_>, parent: Option<Object<'_>>) -> Result<String> {
    if let Some(parent) = parent {
        if let Ok(filename) = parent.get::<_, String>("filename") {
            return Ok(filename);
        }
        if let Ok(id) = parent.get::<_, String>("id") {
            return Ok(id);
        }
    }

    let name = ctx.get_script_or_module_name()?;
    let name = name.trim_start_matches(super::super::CJS_IMPORT_PREFIX);
    // The current script already has an absolute filename when a file entry
    // completes. On Darwin resolving the cwd here can fail under fd pressure.
    #[cfg(unix)]
    if path::is_absolute(name) {
        return Ok(path::normalize(name));
    }
    match resolve_path([name].iter()) {
        // A shell may have removed its current directory before invoking
        // us. Eval and preloading absolute paths still need a synthetic parent.
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut synthetic = std::env::current_exe()?;
            synthetic.set_file_name("[eval]");
            Ok(synthetic.to_string_lossy().into_owned())
        },
        result => result,
    }
}

fn build_search_paths(ctx: &Ctx<'_>, options: Opt<Object<'_>>) -> Result<Option<Vec<String>>> {
    let options = match options.0 {
        Some(options) => options,
        None => return Ok(None),
    };

    if !options.contains_key("paths")? {
        return Ok(None);
    }

    let paths_value: Value = options.get("paths")?;
    if paths_value.is_undefined() {
        return Ok(None);
    }
    let paths_array = paths_value.as_array().ok_or_else(|| {
        lexe_utils::error::with_code(
            ctx,
            Exception::throw_type(ctx, "The argument 'options.paths' must be an array"),
            "ERR_INVALID_ARG_VALUE",
        )
    })?;
    let length = paths_array.len();
    let mut paths = Vec::with_capacity(length);
    // Node 24.3: every entry (including sparse-array holes → undefined) must be a string.
    for index in 0..length {
        let value: Value = paths_array.get(index)?;
        let path = value.as_string().ok_or_else(|| {
            lexe_utils::error::invalid_arg(ctx, &format!("paths[{index}]"), "string", Some(&value))
        })?;
        paths.push(path.to_string()?);
    }

    Ok(Some(paths))
}

pub fn default_resolve_filename(
    ctx: Ctx<'_>,
    request: String,
    parent: Opt<Value<'_>>,
    _is_main: Opt<bool>,
    options: Opt<Object<'_>>,
) -> Result<String> {
    let parent_object = match parent.0 {
        Some(value) if value.is_null() || value.is_undefined() => None,
        Some(value) => value.as_object().cloned(),
        None => None,
    };

    let trimmed = request.trim_end_matches('/');
    if let Some(names) = ctx.userdata::<ModuleNames>() {
        if let Some(builtin_request) = names.disabled_node_builtin_error_request(trimmed) {
            return unknown_builtin_module(&ctx, &builtin_request).map(|_| String::new());
        }
    }

    if let Some(resolved) = resolve_builtin_request_for_resolve(&ctx, &request) {
        return Ok(resolved);
    }

    let parent_filename = canonical_parent_filename(&ctx, parent_object)?;
    let search_paths = build_search_paths(&ctx, options)?;
    let globals = ctx.globals();
    let hooked_fn: Option<Function> = globals.get("__require_hook").ok();

    match require_resolve_with_options(
        &ctx,
        &request,
        &parent_filename,
        hooked_fn,
        false,
        search_paths,
    ) {
        Ok(resolved) => Ok(resolved.into_owned()),
        Err(err) if err.is_resolving() => {
            module_not_found(&ctx, &request, &parent_filename).map(|_| unreachable!())
        },
        Err(err) => Err(err),
    }
}

pub fn call_resolve_filename<'js>(
    ctx: &Ctx<'js>,
    request: &str,
    parent: Option<Object<'js>>,
    options: Option<Object<'js>>,
) -> Result<String> {
    let facade = ctx.userdata::<RefCell<ModuleFacadeState>>().or_throw(ctx)?;
    let constructor = facade.borrow().constructor.clone();
    let resolve_fn: Function = constructor.get("_resolveFilename")?;

    let request = request.to_string();
    let options = match options {
        Some(options) => options.into_value(),
        None => Object::new(ctx.clone())?.into_value(),
    };
    let parent_value = match parent {
        Some(parent) => parent.into_value(),
        None => Value::new_null(ctx.clone()),
    };

    resolve_fn.call((request, parent_value, false, options))
}

fn populate_module_instance<'js>(
    ctx: &Ctx<'js>,
    module: &Object<'js>,
    id: &str,
    filename: &str,
    parent: Option<Object<'js>>,
) -> Result<()> {
    let dir = path::dirname(filename);
    let node_paths = node_module_paths(&dir).unwrap_or_default();
    let paths = Array::new(ctx.clone())?;
    for (index, entry) in node_paths.into_iter().enumerate() {
        paths.set(index, entry)?;
    }
    let exports = Object::new(ctx.clone())?;
    let children = Array::new(ctx.clone())?;

    module.set("id", id)?;
    module.set("filename", filename)?;
    module.set("path", dir)?;
    module.set("paths", paths)?;
    module.prop(
        "exports",
        rquickjs::object::Property::from(exports)
            .writable()
            .enumerable()
            .configurable(),
    )?;
    module.set("loaded", false)?;
    module.set("children", children)?;
    set_module_parent(module, parent)
}

// Internal graph maintenance bypasses the deprecated public accessors.
pub(super) fn set_module_parent<'js>(
    module: &Object<'js>,
    parent: Option<Object<'js>>,
) -> Result<()> {
    let ctx = module.ctx();
    let set = ctx
        .userdata::<RefCell<ModuleFacadeState>>()
        .or_throw(ctx)?
        .borrow()
        .set_parent
        .clone();
    let value = parent
        .map(Object::into_value)
        .unwrap_or_else(|| Value::new_null(ctx.clone()));
    set.call((module.clone(), value))
}

pub(super) fn module_parent<'js>(module: &Object<'js>) -> Result<Object<'js>> {
    let ctx = module.ctx();
    let get = ctx
        .userdata::<RefCell<ModuleFacadeState>>()
        .or_throw(ctx)?
        .borrow()
        .get_parent
        .clone();
    get.call((module.clone(),))
}

// Custom require receivers can omit children. For a cached module, preserve
// its first parent and add at most one edge to each subsequent parent.
pub(super) fn link_child_to_parent<'js>(
    parent: &Object<'js>,
    child: &Object<'js>,
    cached: bool,
) -> Result<()> {
    let Some(children) = parent.get::<_, Option<Array>>("children")? else {
        return Ok(());
    };
    if cached {
        for entry in children.iter::<Value>() {
            if entry?.as_object() == Some(child) {
                return Ok(());
            }
        }
    }
    children.set(children.len(), child.clone())
}

pub(super) fn module_constructor<'js>(
    ctx: Ctx<'js>,
    id: Opt<String>,
    parent: Opt<Value<'js>>,
) -> Result<Object<'js>> {
    let parent_object = match parent.0 {
        Some(value) if value.is_null() || value.is_undefined() => None,
        Some(value) => Some(value.into_object().ok_or_else(|| {
            Exception::throw_type(
                &ctx,
                "The \"parent\" argument must be an instance of Module",
            )
        })?),
        None => None,
    };
    let id = id.0.unwrap_or_default();
    let filename = if path::is_absolute(&id) {
        path::replace_backslash(id)
    } else {
        match resolve_path([id.as_str()].iter()) {
            Ok(filename) => filename,
            // A cold require creates a cache record even for a builtin.
            // Its synthetic filename must not require another descriptor
            // when getcwd fails on Darwin under worker startup pressure.
            Err(Error::Io(_)) if is_builtin_request(&ctx, &id) => id,
            Err(error) => return Err(error),
        }
    };
    let module = Object::new(ctx.clone())?;
    let constructor = ctx
        .userdata::<RefCell<ModuleFacadeState>>()
        .or_throw(&ctx)?
        .borrow()
        .constructor
        .clone();
    module.set_prototype(Some(&constructor.get("prototype")?))?;
    populate_module_instance(&ctx, &module, &filename, &filename, parent_object)?;
    Ok(module)
}

/// Clear a pending QuickJS exception left by nested resolve attempts when the
/// overall operation still succeeded. Without this, JS callers observe a
/// phantom `ReferenceError: Error resolving module ...` after a successful
/// `require()` (seen with Next's app-page-turbo load-manifest externals).
fn clear_spurious_resolving_exception(ctx: &Ctx<'_>) {
    if !ctx.has_exception() {
        return;
    }
    let pending = ctx.catch();
    // Intentionally drop. Successful module load is authoritative.
    let _ = pending;
}

fn string_request(ctx: &Ctx<'_>, name: &str, value: Opt<Value<'_>>) -> Result<String> {
    let Some(text) = value.0.as_ref().and_then(Value::as_string) else {
        return Err(lexe_utils::error::invalid_arg(
            ctx,
            name,
            "string",
            value.0.as_ref(),
        ));
    };
    let request = text.to_string()?;
    if name == "id" && request.is_empty() {
        return Err(lexe_utils::error::with_code(
            ctx,
            Exception::throw_type(
                ctx,
                "The argument 'id' must be a non-empty string. Received ''",
            ),
            "ERR_INVALID_ARG_VALUE",
        ));
    }
    Ok(request)
}

fn module_prototype_load<'js>(
    ctx: Ctx<'js>,
    This(module): This<Object<'js>>,
    filename: Opt<Value<'js>>,
) -> Result<()> {
    if module.get::<_, Option<bool>>("loaded")?.unwrap_or(false) {
        return Err(lexe_utils::error::with_code(
            &ctx,
            Exception::throw_message(&ctx, "Module has already been loaded"),
            "ERR_INTERNAL_ASSERTION",
        ));
    }
    let filename = string_request(&ctx, "filename", filename)?;
    // A public Module instance may be created with just an id. Cache
    // records already have a filename and their lookup paths set up.
    if module.get::<_, Option<String>>("filename")?.as_deref() != Some(&filename) {
        let dir = path::dirname(&filename);
        module.set("filename", filename.as_str())?;
        module.set("path", &dir)?;
        module.set("paths", node_module_paths(&dir)?)?;
    }
    lexe_utils::ctx::with_host_frame(
        &ctx,
        c"node:internal/modules/cjs/loader",
        c"Module.load",
        || super::extensions::call_extension_handler(&ctx, &module, &filename),
    )?;
    module.set("loaded", true)
}

fn module_prototype_require<'js>(
    ctx: Ctx<'js>,
    this: This<Object<'js>>,
    request: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let request = string_request(&ctx, "id", request)?;
    let result = super::require::require_from_module(ctx.clone(), this.0.clone(), request, true);
    if result.is_ok() {
        clear_spurious_resolving_exception(&ctx);
    }
    result
}

fn node_module_paths_fn(_ctx: Ctx<'_>, from: String) -> Result<Vec<String>> {
    let from = if from.is_empty() {
        ".".to_string()
    } else {
        from
    };
    node_module_paths(&from)
}

fn require_resolve_fn<'js>(
    ctx: Ctx<'js>,
    request: String,
    options: Opt<Object<'js>>,
    parent: Opt<Value<'js>>,
) -> Result<String> {
    let parent_object = match parent.0 {
        Some(value) if value.is_null() || value.is_undefined() => None,
        Some(value) => value.as_object().cloned(),
        None => None,
    };
    call_resolve_filename(&ctx, &request, parent_object, options.0)
}

// A builtin lookup from eval or embedded code does not require a cwd.
// Retain the normal resolver and hooks when a synthetic parent cannot be built.
fn global_require_parent<'js>(ctx: &Ctx<'js>, request: &str) -> Result<Object<'js>> {
    match canonical_parent_filename(ctx, None) {
        Ok(filename) => get_or_create_module_record(ctx, &filename, None),
        Err(Error::Io(_)) if is_builtin_request(ctx, request) => Object::new(ctx.clone()),
        Err(err) => Err(err),
    }
}

fn global_require_impl<'js>(ctx: Ctx<'js>, request: String) -> Result<Value<'js>> {
    let current_module = ctx
        .userdata::<RefCell<RequireState>>()
        .or_throw(&ctx)?
        .borrow()
        .current_module
        .clone();
    let result = if let Some(current) = current_module {
        super::require::require_from_module(ctx.clone(), current, request, true)
    } else {
        let parent = global_require_parent(&ctx, &request)?;
        super::require::require_from_module(ctx.clone(), parent, request, false)
    };
    if result.is_ok() {
        clear_spurious_resolving_exception(&ctx);
    }
    result
}

fn global_require_resolve_impl<'js>(
    ctx: Ctx<'js>,
    request: Opt<Value<'js>>,
    options: Opt<Object<'js>>,
) -> Result<String> {
    let request = string_request(&ctx, "request", request)?;
    if let Some(resolved) = resolve_require_builtin_request(&ctx, &request) {
        return Ok(resolved);
    }
    require_resolve_fn(ctx, request, options, Opt(None))
}

fn resolve_from_module<'js>(
    ctx: Ctx<'js>,
    parent: Object<'js>,
    request: Opt<Value<'js>>,
    options: Opt<Object<'js>>,
) -> Result<String> {
    let request = string_request(&ctx, "request", request)?;
    if super::hooks::from_esm(&parent) {
        let parent_file = canonical_parent_filename(&ctx, Some(parent.clone()))?;
        let specifier = super::require::imported_specifier(&ctx, &parent, &request)?;
        let (_, _, url) = super::resolver::module_hook_resolve(
            &ctx,
            &specifier,
            &super::resolver::path_or_url_to_file_url(&parent_file),
        )?;
        return Ok(super::resolver::file_url_to_path_and_query(&url)
            .map(|(p, _)| p)
            .unwrap_or_else(|| url.trim_start_matches("node:").to_owned()));
    }
    if let Some(resolved) = resolve_require_builtin_request(&ctx, &request) {
        return Ok(resolved);
    }
    call_resolve_filename(&ctx, &request, Some(parent), options.0)
}

fn require_lookup_paths<'js>(
    ctx: Ctx<'js>,
    parent: Object<'js>,
    request: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let request = string_request(&ctx, "request", request)?;
    module_resolve_lookup_paths(ctx, request, Opt(Some(parent.into_value())))
}

fn global_lookup_paths<'js>(ctx: Ctx<'js>, request: Opt<Value<'js>>) -> Result<Value<'js>> {
    let parent = ctx
        .userdata::<RefCell<RequireState>>()
        .and_then(|state| state.borrow().current_module.clone());
    let parent = match parent {
        Some(parent) => parent,
        None => global_require_parent(&ctx, "")?,
    };
    require_lookup_paths(ctx, parent, request)
}

fn create_require_filename_from_value<'js>(ctx: &Ctx<'js>, filename: Value<'js>) -> Result<String> {
    let raw = if let Some(s) = filename.as_string() {
        Some(s.to_string()?)
    } else if let Some(obj) = filename.as_object() {
        obj.get::<_, Option<String>>("href")?
    } else {
        None
    };
    if let Some(name) = raw {
        if let Some((path, _)) = super::resolver::file_url_to_path_and_query(&name) {
            return Ok(path);
        }
        if path::is_absolute(&name) {
            return Ok(path::replace_backslash(name));
        }
    }
    let ctor: Constructor = ctx.globals().get("TypeError")?;
    let describe: Function = ctx.eval(r#"(x => require("node:util").inspect(x))"#)?;
    let received: String = describe.call((filename,))?;
    let err: Object = ctor.construct((format!(
        "The argument 'filename' must be a file URL object, file URL string, or absolute path string. Received {received}"),
    ))?;
    err.set("code", "ERR_INVALID_ARG_VALUE")?;
    Err(ctx.throw(err.into_value()))
}

fn create_require_impl<'js>(ctx: Ctx<'js>, filename: Value<'js>) -> Result<Value<'js>> {
    let filename = create_require_filename_from_value(&ctx, filename)?;

    let filename = if filename.ends_with('/') {
        format!("{filename}noop.js")
    } else {
        filename
    };
    let module = module_constructor(ctx.clone(), Opt(Some(filename.clone())), Opt(None))?;
    Ok(super::extensions::make_module_require(&ctx, &module, &filename)?.into_value())
}

pub fn get_or_create_module_record<'js>(
    ctx: &Ctx<'js>,
    filename: &str,
    parent: Option<Object<'js>>,
) -> Result<Object<'js>> {
    let facade = ctx.userdata::<RefCell<ModuleFacadeState>>().or_throw(ctx)?;
    let cache = facade.borrow().cache.clone();

    if let Ok(record) = cache.get::<_, Object>(filename) {
        return Ok(record);
    }

    let record = module_constructor(
        ctx.clone(),
        Opt(Some(filename.to_string())),
        Opt(parent.clone().map(|p| p.into_value())),
    )?;
    cache.set(filename, record.clone())?;

    if let Some(parent) = parent {
        link_child_to_parent(&parent, &record, false)?;
    }

    Ok(record)
}

/// Names implemented in `module_extras.js` and exported from `node:module`.
pub(super) const MODULE_EXTRA_EXPORTS: [&str; 10] = [
    "SourceMap",
    "findSourceMap",
    "getSourceMapsSupport",
    "setSourceMapsSupport",
    "findPackageJSON",
    "enableCompileCache",
    "flushCompileCache",
    "getCompileCacheDir",
    "constants",
    "syncBuiltinESMExports",
];

const MODULE_EXTRAS_JS: &str = include_str!("module_extras.js");

fn install_module_extras<'js>(
    ctx: &Ctx<'js>,
    module_ctor: &Constructor<'js>,
) -> Result<(Function<'js>, Function<'js>)> {
    super::compile_cache::init_from_env();
    let install: Function = ctx.eval(MODULE_EXTRAS_JS)?;
    // Loading node:fs here would re-enter the module loader during ESM
    // declaration. Diagnostics only consume regular, readable local files.
    fn read_map_source(ctx: Ctx<'_>, name: String) -> Result<Option<String>> {
        use lexe_utils::permissions::{ensure_fs_read, ensure_read_target};
        use std::io::Read;
        ensure_fs_read(&ctx, &name)?;
        let Ok(target) = std::fs::canonicalize(&name) else {
            return Ok(None);
        };
        ensure_read_target(&ctx, &name, &target)?;
        if !target.is_file() {
            return Ok(None);
        }
        let Ok(file) = std::fs::File::open(target) else {
            return Ok(None);
        };
        const LIMIT: u64 = 64 * 1024 * 1024;
        let mut text = String::new();
        match file.take(LIMIT + 1).read_to_string(&mut text) {
            Ok(n) if n <= LIMIT as usize => Ok(Some(text)),
            _ => Ok(None),
        }
    }
    let extras: Object = install.call((
        Func::from(|source: String| {
            let (name, map) = lexe_utils::js_lexer::parse_source_directives(&source);
            vec![name, map]
        }),
        Func::from(read_map_source),
        lexe_utils::ctx::host_data(ctx)?,
    ))?;
    for name in MODULE_EXTRA_EXPORTS {
        if matches!(
            name,
            "syncBuiltinESMExports"
                | "enableCompileCache"
                | "flushCompileCache"
                | "getCompileCacheDir"
        ) {
            continue;
        }
        module_ctor.set(name, extras.get::<_, Value>(name)?)?;
    }
    module_ctor.set(
        "syncBuiltinESMExports",
        Function::new(ctx.clone(), sync_builtin_esm_exports)?.with_name("syncBuiltinESMExports")?,
    )?;
    module_ctor.set(
        "enableCompileCache",
        Func::from(super::compile_cache::enable_compile_cache),
    )?;
    module_ctor.set(
        "flushCompileCache",
        Func::from(super::compile_cache::flush_compile_cache),
    )?;
    module_ctor.set(
        "getCompileCacheDir",
        Func::from(super::compile_cache::get_compile_cache_dir),
    )?;
    module_ctor.set(
        "stripTypeScriptTypes",
        Func::from(super::ts_strip::strip_typescript_types),
    )?;
    module_ctor.set("register", Func::from(super::register_worker::register))?;
    let define_prop: Function = ctx.eval(
        r#"(function(ctor) {
            Object.defineProperty(ctor, "name", { value: "Module", configurable: true });
            Object.defineProperty(ctor, "length", { value: 0, configurable: true });
        })"#,
    )?;
    define_prop.call::<_, ()>((module_ctor.clone(),))?;
    #[cfg(feature = "process")]
    let _ = ctx.store_userdata(lexe_process::FailedModuleLookup(
        extras.get("failedModule")?,
    ));
    Ok((
        extras.get("cacheSourceMap")?,
        extras.get("recordFailedModule")?,
    ))
}

pub(crate) fn register_source_map<'js>(
    ctx: &Ctx<'js>,
    filename: &str,
    source: &str,
    owner: Option<&Object<'js>>,
) -> Result<()> {
    if !source.contains("sourceMappingURL=") {
        return Ok(());
    }
    // Avoid copying a potentially large bundle into JS when maps are off.
    #[cfg(feature = "process")]
    if let Some(process) = ctx
        .globals()
        .get::<_, Option<Object>>(rquickjs::Symbol::new_global(ctx.clone(), "lexe.process")?)?
    {
        let key = rquickjs::Symbol::new_global(ctx.clone(), "lexe.sourceMapsSupport")?;
        if let Some(support) = process.get::<_, Option<Object>>(key)? {
            if !support.get::<_, bool>("enabled")? {
                return Ok(());
            }
        }
    }
    let cache = ctx
        .userdata::<RefCell<ModuleFacadeState>>()
        .map(|state| state.borrow().cache_source_map.clone());
    if let Some(cache) = cache {
        let url = super::resolver::path_or_url_to_file_url(filename);
        cache.call::<_, ()>((url, rquickjs::Undefined, source, owner.cloned()))?;
    }
    Ok(())
}

fn module_static_load<'js>(
    ctx: Ctx<'js>,
    request: String,
    parent: Opt<Value<'js>>,
    is_main: Opt<bool>,
) -> Result<Value<'js>> {
    let parent_obj = match parent.0 {
        Some(v) if !v.is_null() && !v.is_undefined() => v.as_object().cloned(),
        _ => None,
    };
    let link_parent = parent_obj.is_some();
    let parent_record = if let Some(p) = parent_obj {
        p
    } else {
        global_require_parent(&ctx, &request)?
    };
    let result = super::require::require_from_module(
        ctx.clone(),
        parent_record,
        request,
        link_parent && !is_main.0.unwrap_or(false),
    );
    if result.is_ok() {
        clear_spurious_resolving_exception(&ctx);
    }
    result
}

fn module_static_stat(_ctx: Ctx<'_>, filename: String) -> i32 {
    let p = std::path::Path::new(&filename);
    match std::fs::metadata(p) {
        Ok(m) if m.is_dir() => 1,
        Ok(_) => 0,
        Err(_) => -1,
    }
}

fn module_resolve_lookup_paths<'js>(
    ctx: Ctx<'js>,
    request: String,
    parent: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    if is_builtin_request(&ctx, &request) {
        return Ok(Value::new_null(ctx));
    }
    let parent = parent.0.and_then(Value::into_object);
    let paths = Array::new(ctx.clone())?;
    if crate::package::resolver::is_relative(&request) {
        let dir = parent
            .and_then(|obj| obj.get::<_, String>("filename").ok())
            .map(|s| path::dirname(&s))
            .unwrap_or_else(|| ".".to_string());
        paths.set(0, dir)?;
    } else {
        if let Some(search) = parent.and_then(|obj| obj.get::<_, Array>("paths").ok()) {
            for entry in search.iter::<Value>() {
                paths.set(paths.len(), entry?)?;
            }
        }
        for dir in crate::package::resolver::global_paths(&ctx).iter() {
            paths.set(paths.len(), dir.as_str())?;
        }
    }
    Ok(paths.into_value())
}

fn module_find_path<'js>(
    ctx: Ctx<'js>,
    request: String,
    paths: Opt<Value<'js>>,
    is_main: Opt<bool>,
) -> Result<Value<'js>> {
    let opts = Object::new(ctx.clone())?;
    if let Some(p) = paths.0 {
        if !p.is_undefined() && !p.is_null() {
            opts.set("paths", p)?;
        }
    }
    match default_resolve_filename(ctx.clone(), request, Opt(None), is_main, Opt(Some(opts))) {
        Ok(resolved) => Ok(rquickjs::String::from_str(ctx, &resolved)?.into_value()),
        Err(_) => {
            if ctx.has_exception() {
                let _ = ctx.catch();
            }
            Ok(Value::new_bool(ctx, false))
        },
    }
}

pub(crate) fn virtual_file(ctx: &Ctx<'_>, name: &str) -> Result<bool> {
    let Some(state) = ctx.userdata::<RefCell<ModuleFacadeState>>() else {
        return Ok(false);
    };
    let (ctor, native) = {
        let state = state.borrow();
        (state.constructor.clone(), state.native_stat.clone())
    };
    drop(state);
    let stat: Function = ctor.get("_stat")?;
    if stat == native {
        return Ok(false);
    }
    Ok(stat.call::<_, Option<i32>>((name,))? == Some(0))
}

fn init_global_paths(ctx: &Ctx<'_>) -> Result<std::rc::Rc<Vec<String>>> {
    let env = ctx
        .globals()
        .get::<_, Object>("process")
        .ok()
        .and_then(|p| p.get::<_, Object>("env").ok());
    let get = |name: &str| {
        if let Some(env) = &env {
            env.get::<_, String>(name).ok()
        } else {
            std::env::var(name).ok()
        }
    };
    let mut paths = Vec::new();
    if let Some(node_path) = get("NODE_PATH") {
        let separator = if cfg!(windows) { ';' } else { ':' };
        paths.extend(
            node_path
                .split(separator)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        );
    }
    if let Some(home) =
        get(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).filter(|home| !home.is_empty())
    {
        for subdir in [".node_modules", ".node_libraries"] {
            paths.push(
                std::path::Path::new(&home)
                    .join(subdir)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(prefix) = exe.parent().and_then(|bin| {
            if cfg!(windows) {
                Some(bin)
            } else {
                bin.parent()
            }
        }) {
            paths.push(
                prefix
                    .join("lib")
                    .join("node")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    Ok(std::rc::Rc::new(paths))
}

/// Use the same entry mechanism for ordinary files, preloaded launchers
/// overriding Module.runMain and programmatic entry points.
fn module_run_main<'js>(ctx: Ctx<'js>, main: Opt<String>) -> Result<Value<'js>> {
    let main = match main.0 {
        Some(main) => main,
        None => ctx
            .globals()
            .get::<_, Object>("process")?
            .get::<_, Array>("argv")?
            .get(1)?,
    };
    let path = if path::is_absolute(&main) || main.contains(':') {
        main
    } else {
        resolve_path([main].iter())?
    };
    let path = if std::path::Path::new(&path).is_dir() {
        let require: Function = ctx.globals().get("require")?;
        let resolve: Function = require.get("resolve")?;
        resolve.call((path,))?
    } else {
        path
    };
    ctx.store_userdata(super::extensions::EntryPath(path.clone()))?;
    // Normal CommonJS entries finish in the current host turn. Going
    // through import() for these files materializes a second, synthetic
    // module namespace after user code, leaking loader jobs to async_hooks.
    let hooks = ctx
        .userdata::<RefCell<super::ModuleHookState>>()
        .is_some_and(|h| !h.borrow().hooks.is_empty());
    if !hooks
        && path::is_absolute(&path)
        && matches!(
            crate::package::resolver::file_extname(&path),
            ".js" | ".cjs" | ".cts" | ".ts" | ""
        )
        && crate::package::resolver::detect_file_format(&path)
            .map_err(|e| e.throw(&ctx))?
            .is_cjs()
    {
        let parent = global_require_parent(&ctx, &path)?;
        let result = lexe_utils::ctx::with_host_frame(
            &ctx,
            c"node:internal/modules/run_main",
            c"Function.runMain",
            || super::require::require_from_module(ctx.clone(), parent, path.clone(), false),
        );
        match result {
            Ok(_) => return Ok(Value::new_undefined(ctx)),
            Err(err) if err.is_exception() => {
                // A typeless .js can turn out to be an async ES module.
                // Continue evaluation of its existing declaration exactly once.
                let cause = ctx.catch();
                let code = cause
                    .as_object()
                    .and_then(|e| e.get::<_, String>("code").ok());
                if !matches!(
                    code.as_deref(),
                    Some("ERR_REQUIRE_ASYNC_MODULE" | "ERR_REQUIRE_CYCLE_MODULE")
                ) || crate::package::loader::get_live_cached_module(&ctx, &path, &path).is_none()
                {
                    return Err(ctx.throw(cause));
                }
            },
            Err(err) => return Err(err),
        }
    }
    // Enter ESM through a dynamic import job. Module evaluation and
    // subsequent dynamic imports run inside the same microtask checkpoint.
    let load: Function = ctx.eval("(path => import(path))")?;
    load.call((path,))
}

pub fn run_entry<'js>(ctx: &Ctx<'js>, entry: &str) -> Result<Value<'js>> {
    let ctor = ctx
        .userdata::<RefCell<ModuleFacadeState>>()
        .or_throw(ctx)?
        .borrow()
        .constructor
        .clone();
    let run: Function = ctor.get("runMain")?;
    lexe_utils::ctx::with_host_frame(
        ctx,
        c"node:internal/main/run_main_module",
        c"runEntry",
        || run.call((This(ctor), entry)),
    )
}

/// Copy the live properties of each loaded builtin's `module.exports` back into
/// its ES module named bindings, so an override made through `require()` is
/// visible to `import { x } from "node:fs"`.
fn sync_builtin_esm_exports(ctx: Ctx<'_>) -> Result<()> {
    let names: Vec<String> = match ctx.userdata::<ModuleNames>() {
        Some(names) => names
            .ordinary()
            .iter()
            .filter(|name| names.is_builtin(name))
            .cloned()
            .collect(),
        None => Vec::new(),
    };

    extern "C" {
        fn JS_SyncModuleExportsFromDefault(
            ctx: *mut qjs::JSContext,
            module_name: *const std::os::raw::c_char,
        ) -> std::os::raw::c_int;
    }

    for name in names {
        for key in [name.clone(), format!("node:{name}")] {
            let Ok(c_name) = CString::new(key) else {
                continue;
            };
            let written =
                unsafe { JS_SyncModuleExportsFromDefault(ctx.as_raw().as_ptr(), c_name.as_ptr()) };
            if written < 0 {
                return Err(Error::Exception);
            }
        }
    }
    Ok(())
}

pub fn init_module_facade<'js>(
    ctx: &Ctx<'js>,
    module_list: HashSet<String>,
) -> Result<Constructor<'js>> {
    let prototype = Object::new(ctx.clone())?;
    prototype.set("require", Func::from(module_prototype_require))?;
    prototype.set("load", Func::from(module_prototype_load))?;
    prototype.prop(
        "isPreloading",
        rquickjs::object::Accessor::from(is_preloading),
    )?;
    let mut options = rquickjs::context::EvalOptions::default();
    options.filename = Some("node:internal/modules/cjs/loader".to_string());
    let make_compile:Function=ctx.eval_with_options(
        "(compile => function _compile(source, filename, format = undefined) { Reflect.apply(compile, this, [source, filename, format]) })",
        options,
    )?;
    prototype.set(
        "_compile",
        make_compile.call::<_, Function>((Func::from(module_compile),))?,
    )?;

    let module_ctor = Constructor::new_prototype(ctx, prototype, module_constructor)?;

    let builtin_modules = Array::new(ctx.clone())?;
    let mut sorted_modules: Vec<_> = module_list.iter().collect();
    sorted_modules.sort_unstable();
    for (index, name) in sorted_modules.into_iter().enumerate() {
        builtin_modules.set(index, name.as_str())?;
    }

    let cache = Object::new(ctx.clone())?;
    let (extensions, native_js_handler, native_json_handler, native_node_handler) =
        init_extensions_table(ctx)?;
    module_ctor.set("_cache", cache.clone())?;
    module_ctor.set("_extensions", extensions.clone())?;
    module_ctor.set("_nodeModulePaths", Func::from(node_module_paths_fn))?;
    module_ctor.set("_resolveFilename", Func::from(default_resolve_filename))?;
    module_ctor.set(
        "_resolveLookupPaths",
        Func::from(module_resolve_lookup_paths),
    )?;
    module_ctor.set("_load", Func::from(module_static_load))?;
    module_ctor.set("_findPath", Func::from(module_find_path))?;
    let native_stat = Function::new(ctx.clone(), module_static_stat)?;
    let setup: Function = ctx.eval(include_str!("loader_state.js"))?;
    #[cfg(feature = "process")]
    let pending = lexe_process::pending_deprecation(ctx);
    #[cfg(not(feature = "process"))]
    let pending = false;
    let state: Object = setup.call((module_ctor.clone(), native_stat.clone(), pending))?;
    let cycle = state.get("circularExports")?;
    let get_parent = state.get("getParent")?;
    let set_parent = state.get("setParent")?;
    module_ctor.set("_pathCache", ctx.eval::<Value, _>("Object.create(null)")?)?;
    module_ctor.set("_debug", Func::from(|| ()))?;
    module_ctor.set("_preloadModules", Func::from(|| ()))?;
    module_ctor.set("_readPackage", Func::from(|| ()))?;
    let global_paths = init_global_paths(ctx)?;
    module_ctor.set("globalPaths", global_paths.as_ref().clone())?;
    module_ctor.set(
        "_initPaths",
        Func::from(|ctx: Ctx<'_>| -> Result<()> {
            if let Some(facade) = ctx.userdata::<RefCell<ModuleFacadeState>>() {
                let ctor = facade.borrow().constructor.clone();
                let paths = init_global_paths(&ctx)?;
                facade.borrow_mut().global_paths = paths.clone();
                ctor.set("globalPaths", paths.as_ref().clone())?;
            }
            Ok(())
        }),
    )?;
    module_ctor.set("runMain", Func::from(module_run_main))?;
    let wrapper = Array::new(ctx.clone())?;
    wrapper.set(0, super::compile_cache::CJS_PREFIX)?;
    wrapper.set(1, "\n});")?;
    module_ctor.set("wrapper", wrapper)?;
    module_ctor.set("builtinModules", builtin_modules.clone())?;
    module_ctor.set("createRequire", Func::from(create_require_impl))?;
    module_ctor.set("isBuiltin", Func::from(super::is_builtin))?;
    module_ctor.set("registerHooks", Func::from(register_hooks))?;
    module_ctor.set("Module", module_ctor.clone())?;
    let (cache_source_map, record_failed_module) = install_module_extras(ctx, &module_ctor)?;

    let mut options = rquickjs::context::EvalOptions::default();
    options.filename = Some("node:internal/modules/helpers".into());
    let maker: Function = ctx.eval_with_options(include_str!("require.js"), options)?;
    let make_require: Function = maker.call((
        Func::from(resolve_from_module),
        Func::from(require_lookup_paths),
        cache.clone(),
        extensions.clone(),
    ))?;

    ctx.store_userdata(RefCell::new(ModuleFacadeState {
        constructor: module_ctor.clone(),
        cache_source_map,
        record_failed_module,
        native_stat,
        get_parent,
        set_parent,
        cycle,
        global_paths,
        make_require,
        cache,
        extensions,
        native_js_handler,
        native_json_handler,
        native_node_handler,
    }))?;

    Ok(module_ctor)
}

pub fn attach_process_get_builtin_module(ctx: &Ctx<'_>) -> Result<()> {
    if let Ok(process) = ctx.globals().get::<_, Object>("process") {
        process.set("getBuiltinModule", Func::from(get_builtin_module_impl))?;
    }
    Ok(())
}

fn get_builtin_module_impl<'js>(
    ctx: Ctx<'js>,
    id: rquickjs::prelude::Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let Some(name_str) = id.0.as_ref().and_then(Value::as_string) else {
        return Err(lexe_utils::error::invalid_arg(
            &ctx,
            "id",
            "string",
            id.0.as_ref(),
        ));
    };
    let name = name_str.to_string()?;
    if !is_builtin_request(&ctx, &name) {
        return Ok(Value::new_undefined(ctx));
    }
    super::require::require_builtin(ctx, name)
}

pub fn init_global_require(ctx: &Ctx<'_>) -> Result<()> {
    let facade = ctx.userdata::<RefCell<ModuleFacadeState>>().or_throw(ctx)?;
    let cache = facade.borrow().cache.clone();
    let extensions = facade.borrow().extensions.clone();

    let require_fn = Function::new(ctx.clone(), global_require_impl)?;
    let resolve_fn = Function::new(ctx.clone(), global_require_resolve_impl)?;
    resolve_fn.set("paths", Func::from(global_lookup_paths))?;
    require_fn.set("resolve", resolve_fn)?;
    require_fn.set("cache", cache.clone())?;
    require_fn.prop("extensions", extensions.clone())?;

    let prototype: Object = facade.borrow().constructor.get("prototype")?;
    let module_require: Function = prototype.get("require")?;
    module_require.set("cache", cache)?;
    module_require.prop("extensions", extensions)?;

    ctx.globals().set("require", require_fn)?;
    attach_process_get_builtin_module(ctx)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lexe_test::test_async_with;
    use rquickjs::{Array, CatchResultExt, Object};

    #[tokio::test]
    async fn build_search_paths_valid_strings() {
        test_async_with(|ctx| {
            Box::pin(async move {
                let opts = Object::new(ctx.clone()).unwrap();
                let arr = Array::new(ctx.clone()).unwrap();
                arr.set(0, "/a").unwrap();
                arr.set(1, "/b").unwrap();
                opts.set("paths", arr).unwrap();
                let result = build_search_paths(&ctx, Opt(Some(opts))).unwrap();
                assert_eq!(result, Some(vec!["/a".to_string(), "/b".to_string()]));
            })
        })
        .await;
    }

    #[tokio::test]
    async fn build_search_paths_rejects_non_array() {
        test_async_with(|ctx| {
            Box::pin(async move {
                let opts = Object::new(ctx.clone()).unwrap();
                opts.set("paths", "not-an-array").unwrap();
                let err = build_search_paths(&ctx, Opt(Some(opts)))
                    .catch(&ctx)
                    .unwrap_err();
                let msg = err.to_string();
                assert!(
                    msg.contains("paths") || msg.contains("array") || msg.contains("string"),
                    "unexpected: {msg}"
                );
            })
        })
        .await;
    }

    #[tokio::test]
    async fn build_search_paths_rejects_number_null_undefined() {
        test_async_with(|ctx| {
            Box::pin(async move {
                for (index, bad) in [
                    (0usize, Value::new_int(ctx.clone(), 1)),
                    (0, Value::new_null(ctx.clone())),
                    (0, Value::new_undefined(ctx.clone())),
                ] {
                    let opts = Object::new(ctx.clone()).unwrap();
                    let arr = Array::new(ctx.clone()).unwrap();
                    arr.set(0, bad).unwrap();
                    opts.set("paths", arr).unwrap();
                    let err = build_search_paths(&ctx, Opt(Some(opts)))
                        .catch(&ctx)
                        .unwrap_err();
                    let msg = err.to_string();
                    assert!(
                        msg.contains(&format!("paths[{index}]")),
                        "expected paths[{index}] in: {msg}"
                    );
                }
            })
        })
        .await;
    }

    #[tokio::test]
    async fn build_search_paths_sparse_array_hole_is_type_error() {
        test_async_with(|ctx| {
            Box::pin(async move {
                let opts = Object::new(ctx.clone()).unwrap();
                // Sparse array: length 2, only index 1 set → hole at 0 is undefined.
                let arr: Array = ctx
                    .eval::<Array, _>("(() => { const a = []; a[1] = '/tmp'; return a; })()")
                    .unwrap();
                opts.set("paths", arr).unwrap();
                let err = build_search_paths(&ctx, Opt(Some(opts)))
                    .catch(&ctx)
                    .unwrap_err();
                let msg = err.to_string();
                assert!(
                    msg.contains("paths[0]"),
                    "sparse hole should report paths[0]: {msg}"
                );
            })
        })
        .await;
    }

    #[tokio::test]
    async fn build_search_paths_error_message_exact_index() {
        test_async_with(|ctx| {
            Box::pin(async move {
                let opts = Object::new(ctx.clone()).unwrap();
                let arr = Array::new(ctx.clone()).unwrap();
                arr.set(0, "/ok").unwrap();
                arr.set(1, 42).unwrap();
                opts.set("paths", arr).unwrap();
                let err = build_search_paths(&ctx, Opt(Some(opts)))
                    .catch(&ctx)
                    .unwrap_err();
                let msg = err.to_string();
                assert!(
                    msg.contains("paths[1]"),
                    "error should include exact index: {msg}"
                );
                assert!(
                    msg.contains("must be of type string"),
                    "error should match Node-style message: {msg}"
                );
            })
        })
        .await;
    }
}
