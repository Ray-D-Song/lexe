// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{cell::RefCell, ffi::CString, rc::Rc};

use lexe_utils::result::ResultExt;
use rquickjs::{atom::PredefinedAtom, qjs, Ctx, Module, Object, Result, Value};
use tracing::trace;

use crate::package::loader::prepend_cjs_dirname_filename;

use super::current_module::CurrentModuleGuard;
use super::facade::ModuleFacadeState;
use super::{ModuleCache, ModuleNames, RequireState};

fn is_builtin_import_name(ctx: &Ctx<'_>, import_name: &str) -> bool {
    ctx.userdata::<ModuleNames>()
        .is_some_and(|names| names.is_builtin(import_name.trim_end_matches('/')))
}

fn collect_imported_exports<'js>(
    ctx: &Ctx<'js>,
    import_name: &Rc<str>,
    record: &Object<'js>,
    progress: &Object<'js>,
    imported_object: Object<'js>,
) -> Result<Value<'js>> {
    let binding = ctx.userdata::<RefCell<RequireState>>().unwrap();
    let exports_obj = binding.borrow().exports.get(import_name).cloned();

    let host_exports = exports_obj.is_some();
    if let Some(exports_obj) = exports_obj {
        if exports_obj.type_of() == rquickjs::Type::Object {
            let exports = unsafe { exports_obj.as_object().unwrap_unchecked() };
            for prop in exports
                .own_props::<Value, Value>(rquickjs::Filter::new().private().string().symbol())
            {
                let (key, value) = prop?;
                progress.set(key, value)?;
            }
        } else {
            record.set("exports", exports_obj.clone())?;
            return Ok(exports_obj);
        }
    }

    let props = imported_object.props::<String, Value>();
    let has_default = imported_object.contains_key(PredefinedAtom::Default)?;
    let default_export: Option<Value> = if has_default {
        Some(imported_object.get(PredefinedAtom::Default)?)
    } else {
        None
    };
    let builtin = is_builtin_import_name(ctx, import_name);
    if !builtin && imported_object.contains_key("module.exports")? {
        let exports: Value = imported_object.get("module.exports")?;
        record.set("exports", exports.clone())?;
        return Ok(exports);
    }

    // QuickJS adds the CommonJS marker on a separate live namespace when
    // needed. Never copy ES exports to a plain object or mutate import().
    if !builtin && !host_exports {
        let value = imported_object.into_value();
        record.set("exports", value.clone())?;
        return Ok(value);
    }

    // Built-in modules (e.g. legacy `constants`) expose a designed flat default
    // object as module.exports. Merge missing named exports onto that object,
    // but never attach a synthetic self-referential `default` property — that
    // would fail on frozen defaults and is not how Node surfaces those builtins.
    if builtin {
        if let Some(default_export) = default_export {
            if let Some(default_object) = default_export.as_object() {
                for prop in props {
                    let (key, value) = prop?;
                    if key == "default" {
                        continue;
                    }
                    if !default_object.contains_key(&key)? {
                        default_object.set(key, value)?;
                    }
                }
                let default_object = default_object.clone().into_value();
                record.set("exports", default_object.clone())?;
                return Ok(default_object);
            }
        }
    }

    // Host modules may combine native and JavaScript exports.
    for prop in props {
        let (key, value) = prop?;
        progress.set(key, value)?;
    }
    if has_default && !progress.contains_key("__esModule")? {
        progress.set("__esModule", true)?;
    }

    let value = progress.clone().into_value();
    record.set("exports", value.clone())?;
    Ok(value)
}

pub(super) fn importer(record: &Object<'_>) -> Option<String> {
    super::facade::module_parent(record)
        .and_then(|p| p.get("filename"))
        .ok()
}

fn require_error<'js>(
    ctx: &Ctx<'js>,
    code: &str,
    message: &str,
) -> Result<rquickjs::Exception<'js>> {
    let error = rquickjs::Exception::from_message(ctx.clone(), message)?;
    let object = error.as_object();
    lexe_utils::error::set_code(object, code)?;
    // Native exceptions can start with bare frames. Preserve the code in
    // the heading as well as toString(), without changing error.name.
    if let Some(frames) = object.get::<_, Value>("stack")?.as_string() {
        let frames = frames.to_string()?;
        if frames.starts_with("    at ") {
            object.set("stack", format!("Error [{code}]: {message}\n{frames}"))?;
        }
    }
    Ok(error)
}

pub(crate) fn cycle_error(ctx: &Ctx<'_>, message: &str) -> rquickjs::Error {
    match require_error(ctx, "ERR_REQUIRE_CYCLE_MODULE", message) {
        Ok(error) => error.throw(),
        Err(error) => error,
    }
}

pub(super) fn require_cycle(ctx: &Ctx<'_>, filename: &str, parent: &str) -> rquickjs::Error {
    cycle_error(
        ctx,
        &format!("Cannot require() ES Module {filename} in a cycle. (from {parent})"),
    )
}

fn require_namespace<'js>(
    ctx: &Ctx<'js>,
    specifier: &str,
    meta: Option<Object<'js>>,
    interop: bool,
    record: &Object<'js>,
) -> Result<Object<'js>> {
    let name = CString::new(specifier)?;
    let base = ctx
        .script_or_module_name(1)
        .map(|v| v.to_string())
        .transpose()?
        .unwrap_or_default();
    let base = CString::new(base)?;
    let meta = meta
        .map(Object::into_value)
        .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    // QuickJS owns the resolved graph, including bytecode and circular imports.
    // Refuse async graphs before executing any of their module bodies.
    let namespace = unsafe {
        let raw = qjs::JS_RequireModule(
            ctx.as_raw().as_ptr(),
            base.as_ptr(),
            name.as_ptr(),
            meta.as_raw(),
            interop,
        );
        if qjs::JS_IsException(raw) {
            return Err(rquickjs::Error::Exception);
        }
        Value::from_raw(ctx.clone(), raw)
    };
    if let Some(edge) = namespace.as_array() {
        let spec: String = edge.get(0)?;
        let from: String = edge.get(1)?;
        return Err(cycle_error(
            ctx,
            &format!("Cannot import Module {spec} in a cycle. (from {from})"),
        ));
    }
    if let Some(obj) = namespace.as_object() {
        return Ok(obj.clone());
    }
    let from = importer(record).unwrap_or_else(|| base.to_string_lossy().into_owned());
    if namespace.is_null() {
        return Err(require_cycle(ctx, specifier, &from));
    }
    let code = "ERR_REQUIRE_ASYNC_MODULE";
    let error = require_error(ctx, code, &format!(
        "require() cannot be used on an ESM graph with top-level await. Use import() instead.\n  From {from}\n  Requiring {specifier}"))?;
    Err(error.throw())
}

#[cfg(feature = "process")]
pub(super) fn check_require_esm(
    ctx: &Ctx<'_>,
    record: &Object<'_>,
    filename: &str,
    source: &str,
) -> Result<()> {
    #[cfg(feature = "process")]
    if lexe_process::has_exec_flag("--no-experimental-require-module") {
        let from = importer(record).unwrap_or_default();
        let file = std::path::Path::new(filename)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let mut message = format!("require() of ES Module {filename} from {from} not supported.\n");
        if let Some(package) = crate::package::resolver::find_the_closest_package_scope(filename)
            .filter(|_| {
                filename.ends_with(".js")
                    && super::extensions::can_parse_commonjs(ctx, filename, source).unwrap_or(false)
            })
        {
            message.push_str(&format!("Instead either rename {file} to end in .cjs, change the requiring code to use dynamic import() which is available in all CommonJS modules, or change \"type\": \"module\" to \"type\": \"commonjs\" in {package} to treat all .js files as CommonJS (using .mjs for all ES modules instead).\n"));
        } else {
            message.push_str(&format!("Instead change the require of {file} in {from} to a dynamic import() which is available in all CommonJS modules.\n"));
        }
        let error = rquickjs::Exception::from_message(ctx.clone(), &message)?;
        lexe_utils::error::set_code(error.as_object(), "ERR_REQUIRE_ESM")?;
        return Err(error.throw());
    }
    Ok(())
}

pub fn load_source_via_import<'js>(
    ctx: Ctx<'js>,
    import_name: Rc<str>,
    filename: &str,
    source: String,
    record: Object<'js>,
) -> Result<Value<'js>> {
    trace!("Require loading inline source for: {}", filename);

    let _current_module_guard = CurrentModuleGuard::push(ctx.clone(), record.clone())?;

    let progress = Object::new(ctx.clone())?;

    // A direct new Module(...)._compile(source, path) can supply different
    // source for a path already in the ESM cache. Only the record currently
    // loading that file through require() shares the file's module identity.
    let from_require = ctx
        .userdata::<RefCell<RequireState>>()
        .is_some_and(|state| state.borrow().progress.get(filename) == Some(&record));
    #[cfg(feature = "process")]
    if from_require {
        check_require_esm(&ctx, &record, filename, &source)?;
        if let Some(mode) = lexe_process::exec_option("--trace-require-module") {
            if let Some(from) = importer(&record) {
                let dependency = std::path::Path::new(&from)
                    .components()
                    .any(|part| part.as_os_str() == "node_modules");
                if mode == "all" || !dependency {
                    let process: Object = ctx.globals().get("process")?;
                    let emit: rquickjs::Function = process.get("emitWarning")?;
                    let warning = format!(
                        "CommonJS module {from} is loading ES Module {filename} using require().\n\
                         Support for loading ES Module in require() is an experimental feature and might change at any time"
                    );
                    emit.call::<_, ()>((
                        rquickjs::prelude::This(process),
                        warning,
                        "ExperimentalWarning",
                    ))?;
                }
            }
        }
    }
    let cached = if from_require {
        crate::package::loader::get_live_cached_module(&ctx, filename, filename)
    } else {
        None
    };
    let module = if let Some(module) = cached {
        module
    } else {
        let declared_source = if from_require {
            source
        } else {
            prepend_cjs_dirname_filename(filename, source.as_bytes())?
        };
        let url = super::resolver::path_or_url_to_file_url(filename);
        let name = if from_require {
            filename.to_string()
        } else {
            // QuickJS also caches declarations by name. Keep inline modules
            // isolated there while preserving the original import.meta.url.
            let cache = ctx.userdata::<RefCell<ModuleCache>>().or_throw(&ctx)?;
            let mut cache = cache.borrow_mut();
            cache.next_inline += 1;
            format!("{url}#lexe-compile-{}", cache.next_inline)
        };
        let module = if from_require {
            super::compile_cache::declare_esm_with_cache(&ctx, &name, declared_source.as_bytes())?
        } else {
            Module::declare(ctx.clone(), name, declared_source)?
        };
        super::resolver::populate_import_meta(&ctx, &module.meta()?, &url)?;
        if from_require {
            if let Some(binding) = ctx.userdata::<RefCell<ModuleCache>>() {
                binding
                    .borrow_mut()
                    .esm
                    .insert(filename.into(), module.clone());
            }
        }
        module
    };
    let meta = module.meta()?;
    if from_require {
        ctx.userdata::<RefCell<RequireState>>()
            .or_throw(&ctx)?
            .borrow_mut()
            .requiring_esm
            .insert(import_name.clone());
    }
    let result = require_namespace(
        &ctx,
        filename,
        Some(meta),
        !is_builtin_import_name(&ctx, &import_name),
        &record,
    );
    if from_require {
        ctx.userdata::<RefCell<RequireState>>()
            .or_throw(&ctx)?
            .borrow_mut()
            .requiring_esm
            .remove(filename);
    }
    let imported_object = match result {
        Ok(obj) => obj,
        #[cfg(feature = "process")]
        Err(e)
            if e.is_exception()
                && lexe_process::has_exec_flag("--experimental-print-required-tla") =>
        {
            let err = ctx.catch();
            if err
                .as_object()
                .and_then(|e| e.get::<_, String>("code").ok())
                .as_deref()
                == Some("ERR_REQUIRE_ASYNC_MODULE")
            {
                if let Ok((_, promise)) = module.eval() {
                    unsafe {
                        qjs::JS_MarkPromiseHandled(
                            ctx.as_raw().as_ptr(),
                            promise.as_value().as_raw(),
                        );
                    }
                    let mut line = 0;
                    let pending = unsafe {
                        Value::from_raw(
                            ctx.clone(),
                            qjs::JS_GetPendingModuleName(ctx.as_raw().as_ptr(), &mut line),
                        )
                    };
                    if let Some(file) = pending.as_string().and_then(|s| s.to_string().ok()) {
                        let excerpt = std::fs::read_to_string(&file)
                            .ok()
                            .and_then(|s| {
                                s.lines()
                                    .nth(line.saturating_sub(1) as usize)
                                    .map(str::to_owned)
                            })
                            .unwrap_or_default();
                        eprintln!("Error: unexpected top-level await at {file}:{line}\n{excerpt}");
                    }
                } else if ctx.has_exception() {
                    let _ = ctx.catch();
                }
            }
            return Err(ctx.throw(err));
        },
        Err(e) => return Err(e),
    };
    collect_imported_exports(&ctx, &import_name, &record, &progress, imported_object)
}

pub fn load_file_via_import<'js>(
    ctx: Ctx<'js>,
    import_name: Rc<str>,
    import_specifier: Rc<str>,
    record: Object<'js>,
) -> Result<Value<'js>> {
    trace!("Require loading: {}", import_specifier);

    let _current_module_guard = CurrentModuleGuard::push(ctx.clone(), record.clone())?;

    let progress = Object::new(ctx.clone())?;

    let imported_object = require_namespace(
        &ctx,
        &import_specifier,
        None,
        !is_builtin_import_name(&ctx, &import_name),
        &record,
    )?;
    collect_imported_exports(&ctx, &import_name, &record, &progress, imported_object)
}

fn rollback_failed_import<'js>(ctx: &Ctx<'js>, import_name: &str) -> Result<()> {
    let facade = ctx.userdata::<RefCell<ModuleFacadeState>>().or_throw(ctx)?;
    let js_cache = facade.borrow().cache.clone();
    let _ = js_cache.remove(import_name);

    let binding = ctx.userdata::<RefCell<RequireState>>().or_throw(ctx)?;
    let mut state = binding.borrow_mut();
    state.progress.remove(import_name);
    state.cache.remove(import_name);
    Ok(())
}

pub fn load_via_import<'js>(
    ctx: Ctx<'js>,
    import_name: Rc<str>,
    import_specifier: Rc<str>,
    record: Object<'js>,
) -> Result<Value<'js>> {
    let binding = ctx.userdata::<RefCell<RequireState>>().unwrap();
    let obj = Object::new(ctx.clone())?;
    binding
        .borrow_mut()
        .progress
        .insert(import_name.clone(), obj.clone());
    drop(binding);

    let load_result = load_file_via_import(
        ctx.clone(),
        import_name.clone(),
        import_specifier,
        record.clone(),
    );

    match load_result {
        Ok(value) => {
            record.set("loaded", true)?;

            let binding = ctx.userdata::<RefCell<RequireState>>().unwrap();
            let mut state = binding.borrow_mut();
            state.progress.remove(import_name.as_ref());
            state.cache.insert(import_name, value.clone());
            Ok(value)
        },
        Err(err) => {
            let _ = rollback_failed_import(&ctx, import_name.as_ref());
            Err(err)
        },
    }
}
