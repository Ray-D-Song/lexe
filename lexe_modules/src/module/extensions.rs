// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{cell::RefCell, fs, rc::Rc};

use lexe_json::parse::json_parse;
use lexe_path as path;
use lexe_utils::{io::SUPPORTED_EXTENSIONS, result::ResultExt};
use rquickjs::{function::Opt, function::This, Ctx, Exception, Function, Object, Result, Value};

use super::compile_cache::compile_cjs_with_cache;
use super::current_module::CurrentModuleGuard;
use super::facade::ModuleFacadeState;
use super::import_load::load_source_via_import;
use super::ts_strip::{is_typescript_filename, strip_file};
use super::RequireState;
use crate::package::resolver::detect_file_format;

/// Build a Node-style `require` closed over this Module instance so free
/// `require` always uses the correct parent (including lazy webpack external
/// factories after CurrentModuleGuard is dropped).
pub(super) fn make_module_require<'js>(
    ctx: &Ctx<'js>,
    module: &Object<'js>,
    filename: &str,
) -> Result<Function<'js>> {
    let maker = ctx
        .userdata::<RefCell<ModuleFacadeState>>()
        .or_throw(ctx)?
        .borrow()
        .make_require
        .clone();
    maker.call((module.clone(), filename, super::hooks::from_esm(module)))
}

pub fn extensions_object<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let facade = ctx.userdata::<RefCell<ModuleFacadeState>>().or_throw(ctx)?;
    let extensions = facade.borrow().extensions.clone();
    Ok(extensions)
}

pub fn static_extension_candidates() -> Vec<String> {
    SUPPORTED_EXTENSIONS
        .iter()
        .map(|ext| (*ext).to_string())
        .collect()
}

pub fn resolve_extension_candidates<'js>(ctx: &Ctx<'js>) -> Result<Vec<String>> {
    let extensions = extensions_object(ctx)?;
    let mut candidates = Vec::new();

    for entry in extensions.props::<String, Value>() {
        let (ext, value) = entry?;
        if value.is_function() {
            candidates.push(ext);
        }
    }

    // Explicit .mjs and .cjs paths are supported, but Node does not probe
    // them for extensionless require() unless the application registered one.
    candidates.push(lexe_utils::io::BYTECODE_FILE_EXT.to_string());

    Ok(candidates)
}

pub fn find_longest_registered_extension<'js>(ctx: &Ctx<'js>, filename: &str) -> Result<String> {
    let extensions = extensions_object(ctx)?;
    let basename = path::basename(filename.to_string(), Opt(None));
    let bytes = basename.as_bytes();

    let mut start = 0usize;

    while start < bytes.len() {
        let Some(relative) = bytes[start..].iter().position(|&b| b == b'.') else {
            break;
        };
        let index = start + relative;
        if index == 0 {
            start = index + 1;
            continue;
        }

        let ext = std::str::from_utf8(&bytes[index..]).or_throw(ctx)?;
        if extensions
            .get::<_, Value>(ext)
            .ok()
            .is_some_and(|v| v.is_function())
        {
            return Ok(ext.to_string());
        }
        start = index + 1;
    }

    Ok(".js".to_string())
}

fn strip_shebang(code: &str) -> &str {
    if code.starts_with("#!") {
        code.split_once('\n').map(|(_, rest)| rest).unwrap_or("")
    } else {
        code
    }
}

/// A CLI entry can be compiled from inside QuickJS's dynamic import job.
/// A successful CommonJS wrapper still ends a host turn. ESM evaluation
/// and nested require() calls remain in their enclosing checkpoint.
#[derive(rquickjs::JsLifetime)]
pub struct EntryPath(pub String);

/// Report syntax detection once for each package. Dependency packages
/// and files outside a package are silent, just like explicitly typed input.
pub(crate) fn warn_typeless(ctx: &Ctx<'_>, path: &str) -> Result<()> {
    if !path.ends_with(".js") || path.split(['/', '\\']).any(|s| s == "node_modules") {
        return Ok(());
    }
    let Some(package) = crate::package::resolver::find_the_closest_package_scope(path) else {
        return Ok(());
    };
    let first = ctx
        .userdata::<RefCell<RequireState>>()
        .is_some_and(|state| state.borrow_mut().warned_typeless.insert(package.clone()));
    if first {
        let Some(process) = ctx.globals().get::<_, Option<Object>>("process")? else {
            return Ok(());
        };
        let emit: Function = process.get("emitWarning")?;
        let message = format!(
            "Module type of {path} is not specified and it doesn't parse as CommonJS.\n\
             Reparsing as ES module because module syntax was detected. \
             To eliminate this warning, add \"type\": \"module\" to {package}."
        );
        emit.call::<_, ()>((
            This(process),
            message,
            "Warning",
            "MODULE_TYPELESS_PACKAGE_JSON",
        ))?;
    }
    Ok(())
}

/// For --check, use exactly the same package scope as the file loader.
pub fn syntax_formats(ctx: &Ctx<'_>, path: &str) -> Result<(bool, bool)> {
    let format = detect_file_format(path).map_err(|e| e.throw(ctx))?;
    Ok((format.is_cjs(), format.allow_esm_loader_fallback()))
}

pub fn can_parse_commonjs(ctx: &Ctx<'_>, filename: &str, code: &str) -> Result<bool> {
    let wrapped =
        format!("(function(exports, require, module, __filename, __dirname) {{ {code}\n}})");
    can_parse_wrapper(ctx, filename, &wrapped)
}

/// Parse a script or module without executing it, resolving imports or
/// populating the CommonJS cache. Used by --check and eval grammar selection.
pub fn compile_syntax(
    ctx: &Ctx<'_>,
    filename: &str,
    mut input: Vec<u8>,
    module: bool,
) -> Result<()> {
    use rquickjs::qjs;
    // QuickJS expects a NUL after the specified byte range. NO_RESOLVE
    // keeps syntax checking independent of the import graph and I/O.
    input.push(0);
    let name = std::ffi::CString::new(filename)
        .map_err(|_| Exception::throw_type(ctx, "Invalid filename"))?;
    let mut options = qjs::JSEvalOptions {
        version: qjs::JS_EVAL_OPTIONS_VERSION as i32,
        eval_flags: (qjs::JS_EVAL_FLAG_COMPILE_ONLY
            | qjs::JS_EVAL_FLAG_NO_RESOLVE
            | if module {
                qjs::JS_EVAL_TYPE_MODULE
            } else {
                qjs::JS_EVAL_TYPE_GLOBAL
            }) as i32,
        filename: name.as_ptr(),
        line_num: 1,
    };
    let raw = ctx.as_raw().as_ptr();
    unsafe {
        let compiled = qjs::JS_Eval2(
            raw,
            input.as_ptr().cast(),
            (input.len() - 1) as _,
            &mut options,
        );
        if qjs::JS_IsException(compiled) {
            Err(rquickjs::Error::Exception)
        } else {
            qjs::JS_FreeValue(raw, compiled);
            Ok(())
        }
    }
}

pub(super) fn parses_as(ctx: &Ctx<'_>, code: &str, module: bool) -> Result<bool> {
    syntax_result(
        ctx,
        compile_syntax(ctx, "[eval]", code.as_bytes().to_vec(), module),
    )
}

/// Worker eval runs in script scope. CommonJS wrapper parameters would
/// erroneously reject lexical declarations such as const __filename.
pub fn can_parse_eval(ctx: &Ctx<'_>, code: &str) -> Result<bool> {
    can_parse_wrapper(ctx, "[worker eval]", &format!("(function() {{ {code}\n}})"))
}

fn can_parse_wrapper(ctx: &Ctx<'_>, filename: &str, wrapped: &str) -> Result<bool> {
    syntax_result(ctx, compile_cjs_with_cache(ctx, wrapped, filename))
}

fn syntax_result<T>(ctx: &Ctx<'_>, result: Result<T>) -> Result<bool> {
    match result {
        Ok(_) => Ok(true),
        Err(e) if e.is_exception() => {
            let exception = ctx.catch();
            if exception
                .as_object()
                .and_then(|obj| obj.get::<_, String>("name").ok())
                .as_deref()
                == Some("SyntaxError")
            {
                Ok(false)
            } else {
                Err(ctx.throw(exception))
            }
        },
        Err(e) => Err(e),
    }
}

pub fn module_compile<'js>(
    ctx: Ctx<'js>,
    this: This<Object<'js>>,
    code: String,
    filename: String,
    format_hint: Opt<Option<String>>,
) -> Result<()> {
    let format_hint = format_hint.0.flatten();
    let module = this.0;
    let dirname = path::dirname(&filename);
    let exports: Object = module.get("exports")?;
    let entry = ctx.userdata::<EntryPath>().is_some_and(|p| {
        p.0 == filename || p.0 == super::resolver::path_or_url_to_file_url(&filename)
    });
    let _guard = CurrentModuleGuard::push(ctx.clone(), module.clone())?;

    // An explicit ESM extension is known before reading TypeScript syntax.
    // A disabled require(esm) takes precedence over dependency stripping.
    #[cfg(feature = "process")]
    if filename.ends_with(".mts")
        && !entry
        && ctx
            .userdata::<RefCell<RequireState>>()
            .is_some_and(|state| state.borrow().progress.get(filename.as_str()) == Some(&module))
    {
        super::import_load::check_require_esm(&ctx, &module, &filename, &code)?;
    }

    // Match Node: shebang is not part of the CJS wrapper body.
    let stripped_owned;
    let code = if format_hint.as_deref() == Some("commonjs-typescript")
        || (format_hint.is_none() && is_typescript_filename(&filename))
    {
        let stripped = strip_file(&ctx, &filename, strip_shebang(&code))?;
        stripped_owned = stripped;
        stripped_owned.as_str()
    } else {
        strip_shebang(&code)
    };

    // After a CJS wrapper parse failure:
    // - explicit ESM (`.mjs` / `type: "module"`) → hand off to the ESM loader
    // - ambiguous typeless/no-scope → allow detect-module ESM fallback
    // - explicit CommonJS (`.cjs` / `type: "commonjs"`) → keep the CJS error
    // Custom extension handlers explicitly call _compile with CommonJS.
    let ext = crate::package::resolver::file_extname(&filename);
    let format = if matches!(
        format_hint.as_deref(),
        Some("commonjs" | "commonjs-typescript")
    ) || !matches!(ext, "" | ".js" | ".ts" | ".mjs" | ".mts" | ".cjs" | ".cts")
    {
        crate::package::resolver::DetectedFormat::Cjs {
            allow_esm_detect: false,
        }
    } else {
        detect_file_format(&filename).map_err(|err| err.throw(&ctx))?
    };
    if !format.is_cjs() {
        return load_esm_source_via_import(&ctx, module, &filename, code.to_string());
    }

    super::facade::register_source_map(&ctx, &filename, code, Some(&module))?;
    if code.starts_with('\0') {
        return Err(rquickjs::Exception::throw_syntax(
            &ctx,
            "Invalid or unexpected token",
        ));
    }

    let ctor = ctx
        .userdata::<RefCell<ModuleFacadeState>>()
        .or_throw(&ctx)?
        .borrow()
        .constructor
        .clone();
    let wrap: Function = ctor.get("wrap")?;
    let wrapped: String = wrap.call((This(ctor), code))?;
    match compile_cjs_with_cache(&ctx, &wrapped, &filename) {
        Ok(compiled) => {
            // Requiring the ESM entry from a dependency also goes through
            // _compile. Only commit the CommonJS main after parsing succeeds.
            if entry {
                module.set("id", ".")?;
                super::facade::set_module_parent(&module, None)?;
                if let Ok(process) = ctx.globals().get::<_, Object>("process") {
                    process.set("mainModule", module.clone())?;
                }
            }
            // make_module_require takes a snapshot of process.mainModule.
            // Construct it only after the entry parsed as CommonJS.
            let require = make_module_require(&ctx, &module, &filename)?;
            compiled.call::<_, ()>((
                This(exports.clone()),
                exports,
                require,
                module.clone(),
                filename,
                dirname,
            ))?;
            if entry {
                unsafe { rquickjs::qjs::JS_EndHostCallback(ctx.as_raw().as_ptr()) };
            }
            Ok(())
        },
        Err(cjs_err) => {
            // Disabling require(esm) does not disable syntax detection for
            // the process entry. An ambiguous required file stays CommonJS.
            #[cfg(feature = "process")]
            if !entry
                && format.allow_esm_loader_fallback()
                && lexe_process::has_exec_flag("--no-experimental-require-module")
            {
                return Err(cjs_err);
            }
            if !format.allow_esm_loader_fallback() {
                if !cjs_err.is_exception() {
                    return Err(cjs_err);
                }
                let original = ctx.catch();
                // Only offer the ESM hint on wrapper parse errors for input
                // that parses as a module. Never execute or resolve it here.
                if original
                    .as_exception()
                    .is_some_and(|e| e.get::<_, String>("name").is_ok_and(|n| n == "SyntaxError"))
                    && std::ffi::CString::new(code).is_ok_and(|s| unsafe {
                        rquickjs::qjs::JS_DetectModule(s.as_ptr(), code.len() as _)
                    })
                {
                    #[cfg(feature="process")]
                    lexe_process::emit_warning_sync(&ctx,&format!("Failed to load the ES module: {filename}. Make sure to set \"type\": \"module\" in the nearest package.json file or use the .mjs extension."))?;
                }
                return Err(ctx.throw(original));
            }
            if cjs_err.is_exception() {
                let _ = ctx.catch();
            }
            load_esm_source_via_import(&ctx, module, &filename, code.to_string())?;
            warn_typeless(&ctx, &filename)
        },
    }
}

fn load_esm_source_via_import<'js>(
    ctx: &Ctx<'js>,
    module: Object<'js>,
    filename: &str,
    source: String,
) -> Result<()> {
    let import_name: Rc<str> = filename.into();
    let exports =
        load_source_via_import(ctx.clone(), import_name, filename, source, module.clone())?;
    module.set("exports", exports)?;
    Ok(())
}

fn read_js_source<'js>(ctx: Ctx<'js>, filename: String) -> Result<String> {
    lexe_utils::permissions::ensure_fs_read(&ctx, &filename)?;
    let source: String = if super::facade::virtual_file(&ctx, &filename)? {
        let require: Function = ctx.globals().get("require")?;
        let fs: Object = require.call(("node:fs",))?;
        let read: Function = fs.get("readFileSync")?;
        read.call((This(fs), filename.as_str(), "utf8"))?
    } else {
        fs::read_to_string(&filename)?
    };
    Ok(source)
}

fn parse_json_module<'js>(ctx: &Ctx<'js>, path: &str, source: &str) -> Result<Value<'js>> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    json_parse(ctx, source).map_err(|err| {
        if !err.is_exception() {
            return err;
        }
        let thrown = ctx.catch();
        if let Some(obj) = thrown.as_object() {
            if let Ok(message) = obj.get::<_, String>("message") {
                let _ = obj.set("message", format!("{path}: {message}"));
            }
        }
        ctx.throw(thrown)
    })
}

fn default_json_handler<'js>(ctx: Ctx<'js>, module: Object<'js>, filename: String) -> Result<()> {
    lexe_utils::permissions::ensure_fs_read(&ctx, &filename)?;
    let json = fs::read_to_string(&filename)?;
    let parsed = parse_json_module(&ctx, &filename, &json)?;
    module.set("exports", parsed)?;
    Ok(())
}

#[cfg(feature = "napi")]
fn default_node_handler<'js>(ctx: Ctx<'js>, module: Object<'js>, filename: String) -> Result<()> {
    lexe_process::ensure_addon(&ctx)?;
    let ctx_ptr = ctx.as_raw();
    let exports: Object = module.get("exports")?;
    let exports_val = exports.clone().into_value().as_raw();

    let new_exports = lexe_napi::dlopen::process_dlopen(ctx_ptr, exports_val, &filename, 0)
        .map_err(|e| lexe_napi::dlopen::throw_dlopen_error(&ctx, &e))?;
    unsafe {
        let module_val = module.clone().into_value().as_raw();
        rquickjs::qjs::JS_SetPropertyStr(
            ctx_ptr.as_ptr(),
            module_val,
            c"exports".as_ptr(),
            new_exports,
        );
    }

    Ok(())
}

#[cfg(not(feature = "napi"))]
fn default_node_handler_unsupported<'js>(
    ctx: Ctx<'js>,
    _module: Object<'js>,
    filename: String,
) -> Result<()> {
    Err(Exception::throw_message(
        &ctx,
        &format!(
            "Native addon loading is not supported (build lexe with --features napi): {}",
            filename
        ),
    ))
}

pub fn init_extensions_table<'js>(
    ctx: &Ctx<'js>,
) -> Result<(Object<'js>, Function<'js>, Function<'js>, Function<'js>)> {
    let extensions: Object = ctx.eval("Object.create(null)")?;
    let mut opts = rquickjs::context::EvalOptions::default();
    opts.filename = Some("node:internal/modules/cjs/loader".to_string());
    let factory: Function = ctx.eval_with_options(
        "(read => function loadJS(module, filename) { module._compile(read(filename), filename) })",
        opts,
    )?;
    let js_handler: Function = factory.call((rquickjs::function::Func::from(read_js_source),))?;
    let json_handler = Function::new(ctx.clone(), default_json_handler)?;
    extensions.set(".js", js_handler.clone())?;
    extensions.set(".json", json_handler.clone())?;
    #[cfg(feature = "napi")]
    {
        let node_handler = Function::new(ctx.clone(), default_node_handler)?;
        extensions.set(".node", node_handler.clone())?;
        Ok((extensions, js_handler, json_handler, node_handler))
    }
    #[cfg(not(feature = "napi"))]
    {
        let node_handler = Function::new(ctx.clone(), default_node_handler_unsupported)?;
        Ok((extensions, js_handler, json_handler, node_handler))
    }
}

fn resolve_extension_handler<'js>(ctx: &Ctx<'js>, extension: &str) -> Result<Function<'js>> {
    let facade = ctx.userdata::<RefCell<ModuleFacadeState>>().or_throw(ctx)?;
    let facade = facade.borrow();
    let extensions = facade.extensions.clone();

    if let Ok(value) = extensions.get::<_, Value>(extension) {
        if let Some(handler) = value.as_function() {
            return Ok(handler.clone());
        }
    }

    match extension {
        // Lexe keeps native handlers when an extension entry is deleted so bare
        // `.js`/`.json` resolution still works; Node leaves the slot empty instead.
        ".js" => Ok(facade.native_js_handler.clone()),
        ".json" => Ok(facade.native_json_handler.clone()),
        ".node" => Ok(facade.native_node_handler.clone()),
        _ => Err(Exception::throw_type(
            ctx,
            "require.extensions handler must be a function",
        )),
    }
}

pub fn call_extension_handler<'js>(
    ctx: &Ctx<'js>,
    module: &Object<'js>,
    filename: &str,
) -> Result<()> {
    let extension = find_longest_registered_extension(ctx, filename)?;
    let handler = resolve_extension_handler(ctx, &extension)?;
    handler.call::<_, ()>((module.clone(), filename.to_string()))?;
    Ok(())
}

fn rollback_failed_load<'js>(ctx: &Ctx<'js>, import_name: &str) -> Result<()> {
    let facade = ctx.userdata::<RefCell<ModuleFacadeState>>().or_throw(ctx)?;
    let js_cache = facade.borrow().cache.clone();
    // A failed require is absent from both the cache and its parent's
    // dependency list. Keep the original exception while undoing the link.
    if let Ok(child) = js_cache.get::<_, Object>(import_name) {
        if let Ok(parent) = super::facade::module_parent(&child) {
            if let Ok(children) = parent.get::<_, rquickjs::Array>("children") {
                if let Some(index) = children
                    .iter::<Value>()
                    .position(|entry| entry.is_ok_and(|v| v == child.as_value().clone()))
                {
                    let splice: Function = children.as_object().get("splice")?;
                    splice.call::<_, ()>((This(children), index, 1))?;
                }
            }
        }
    }
    let _ = js_cache.remove(import_name);

    let binding = ctx.userdata::<RefCell<RequireState>>().or_throw(ctx)?;
    let mut state = binding.borrow_mut();
    state.progress.remove(import_name);
    state.cache.remove(import_name);
    Ok(())
}

pub fn load_via_extensions<'js>(
    ctx: Ctx<'js>,
    import_name: Rc<str>,
    record: Object<'js>,
    replacement: Option<(Option<String>, String)>,
) -> Result<Value<'js>> {
    let facade = ctx
        .userdata::<RefCell<ModuleFacadeState>>()
        .or_throw(&ctx)?;
    let js_cache = facade.borrow().cache.clone();

    if record.get::<_, bool>("loaded").unwrap_or(false) {
        return record.get("exports");
    }

    let binding = ctx.userdata::<RefCell<RequireState>>().or_throw(&ctx)?;
    let mut state = binding.borrow_mut();

    if let Some(cached_value) = state.cache.get(import_name.as_ref()) {
        if js_cache.get::<_, Object>(import_name.as_ref()).is_err() {
            state.cache.remove(import_name.as_ref());
        } else {
            return Ok(cached_value.clone());
        }
    }

    if state.progress.contains_key(import_name.as_ref()) {
        return record.get("exports");
    }

    record.set("loaded", false)?;
    state.progress.insert(import_name.clone(), record.clone());
    drop(state);
    // Nested require() calls may install context-local state during evaluation.
    drop(binding);
    drop(facade);

    super::file_loaded(&import_name);
    let load = || -> Result<()> {
        let Some((format, source)) = replacement else {
            let load: Function = record.get("load")?;
            return lexe_utils::ctx::with_host_frame(
                &ctx,
                c"node:internal/modules/cjs/loader",
                c"loadViaExtensions",
                || load.call((This(record.clone()), import_name.as_ref())),
            );
        };
        match format.as_deref() {
            Some("json") => record.set("exports", parse_json_module(&ctx, &import_name, &source)?),
            Some("module" | "module-typescript") => {
                let source = if format.as_deref() == Some("module-typescript") {
                    strip_file(&ctx, &import_name, &source)?
                } else {
                    source
                };
                load_esm_source_via_import(&ctx, record.clone(), &import_name, source)
            },
            _ => {
                let compile: Function = record.get("_compile")?;
                compile.call((
                    This(record.clone()),
                    source,
                    import_name.as_ref(),
                    format.as_deref(),
                ))
            },
        }
    };
    if let Err(err) = load() {
        let error = err.is_exception().then(|| ctx.catch());
        if let Some(thrown) = error.as_ref().filter(|v| v.is_object()) {
            let track = ctx
                .userdata::<RefCell<ModuleFacadeState>>()
                .map(|state| state.borrow().record_failed_module.clone());
            if let Some(track) = track {
                if track
                    .call::<_, ()>((thrown.clone(), import_name.as_ref(), record.clone()))
                    .is_err()
                    && ctx.has_exception()
                {
                    let _ = ctx.catch();
                }
            }
        }
        if rollback_failed_load(&ctx, import_name.as_ref()).is_err() && ctx.has_exception() {
            let _ = ctx.catch();
        }
        return Err(error.map_or(err, |e| ctx.throw(e)));
    }

    let exports: Value = record.get("exports")?;
    super::require::circular_exports(&ctx, &exports, false)?;
    record.set("loaded", true)?;

    let binding = ctx.userdata::<RefCell<RequireState>>().or_throw(&ctx)?;
    let mut state = binding.borrow_mut();
    state.progress.remove(import_name.as_ref());
    state.cache.insert(import_name.clone(), exports.clone());

    Ok(exports)
}
