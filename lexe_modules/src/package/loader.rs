// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::cell::RefCell;

use lexe_json::escape::escape_json_string;
use lexe_utils::result::ResultExt;
use rquickjs::{
    loader::{ImportAttributes, Loader},
    qjs, Ctx, Error, Function, Module, Object, Result, Value,
};

// Imports can detect Wasm in a module or ambiguous package scope. A
// CommonJS entry still goes through its script parser before ESM fallback.
#[cfg(all(feature = "webassembly", feature = "process"))]
pub(crate) fn extensionless_wasm(ctx: &Ctx<'_>, path: &str) -> Result<bool> {
    use std::io::Read;
    if !crate::package::resolver::file_extname(path).is_empty() {
        return Ok(false);
    }
    lexe_utils::permissions::ensure_fs_read(ctx, path)?;
    let format = detect_file_format(path).map_err(|e| e.throw(ctx))?;
    if format.is_cjs() && !format.allow_esm_loader_fallback() {
        return Ok(false);
    }
    let mut magic = [0u8; 4];
    let mut file = std::fs::File::open(path)?;
    Ok(file.read_exact(&mut magic).is_ok() && magic == *b"\0asm")
}

extern "C" {
    fn JS_IsLoadedModuleByName(
        ctx: *mut qjs::JSContext,
        name: *const std::os::raw::c_char,
    ) -> std::os::raw::c_int;
}

fn is_module_name_loaded(ctx: &Ctx<'_>, name: &str) -> bool {
    let Ok(c_name) = std::ffi::CString::new(name) else {
        return false;
    };
    unsafe { JS_IsLoadedModuleByName(ctx.as_raw().as_ptr(), c_name.as_ptr()) != 0 }
}

pub(crate) fn get_live_cached_module<'js>(
    ctx: &Ctx<'js>,
    cache_key: &str,
    declared_name: &str,
) -> Option<Module<'js>> {
    let binding = ctx.userdata::<RefCell<ModuleCache>>()?;
    let cached = binding.borrow().esm.get(cache_key).cloned()?;
    if is_module_name_loaded(ctx, declared_name) || is_module_name_loaded(ctx, cache_key) {
        Some(cached)
    } else {
        binding.borrow_mut().esm.remove(cache_key);
        None
    }
}

use tracing::trace;

use crate::module::{
    compile_cache::declare_esm_with_cache,
    ts_strip::{is_typescript_filename, strip_file},
    ModuleCache,
};
use crate::modules::path::{self, replace_backslash};
use crate::package::resolver::detect_file_format;
use crate::{CJS_IMPORT_PREFIX, CJS_LOADER_PREFIX};

pub(crate) fn prepend_cjs_dirname_filename(filename: &str, source: &[u8]) -> Result<String> {
    let filename = replace_backslash(filename);
    let dirname = replace_backslash(path::dirname(&filename));
    let source = std::str::from_utf8(source).map_err(|_| {
        Error::new_loading_message(filename.as_str(), "invalid UTF-8 in CommonJS module")
    })?;

    let mut result = String::with_capacity(source.len() + filename.len() + dirname.len() + 48);
    result.push_str("var __filename=\"");
    escape_json_string(&mut result, filename.as_bytes());
    result.push_str("\";var __dirname=\"");
    escape_json_string(&mut result, dirname.as_bytes());
    result.push_str("\";\n");
    result.push_str(source);
    Ok(result)
}

#[derive(Debug, Default)]
pub struct PackageLoader;

impl PackageLoader {
    fn load_cjs_module<'js>(name: &str, ctx: Ctx<'js>) -> Result<Module<'js>> {
        let require: Function = ctx.globals().get("require")?;
        // Use the same resolution require() will use so cache keys align.
        let resolve: Function = require.get("resolve")?;
        let resolved: String = resolve.call((name,))?;
        let name = resolved.as_str();

        if let Some(module) = get_live_cached_module(&ctx, name, name) {
            return Ok(module);
        }

        // Preload through the normal CJS `_compile` path (CJS-first, ESM-syntax fallback)
        // rather than declaring the source as ESM via `__cjs:`.
        let export_object: Value = match require.call((name,)) {
            Ok(value) => value,
            Err(err) if err.is_exception() => {
                let cause = ctx.catch();
                // The CJS-first path can discover ESM while its parent is
                // still resolving a cycle. Return the declaration to the
                // outer import so QuickJS can link the completed graph.
                let code = cause
                    .as_object()
                    .and_then(|e| e.get::<_, String>("code").ok());
                if matches!(
                    code.as_deref(),
                    Some("ERR_REQUIRE_ASYNC_MODULE" | "ERR_REQUIRE_CYCLE_MODULE")
                ) {
                    if let Some(module) = get_live_cached_module(&ctx, name, name) {
                        return Ok(module);
                    }
                }
                return Err(ctx.throw(cause));
            },
            Err(err) => return Err(err),
        };

        // If require already instantiated this path as ESM (syntax fallback), reuse it.
        if let Some(module) = get_live_cached_module(&ctx, name, name) {
            return Ok(module);
        }

        // The CLI entry has already run. Nested CommonJS imports are
        // handled by the static namespace builder before reaching this path.
        let module = Module::declare(
            ctx.clone(),
            name,
            "const v=import.meta.value;export {v as default,v as \"module.exports\"};",
        )?;
        module.meta()?.set("value", export_object)?;
        if let Some(binding) = ctx.userdata::<RefCell<ModuleCache>>() {
            binding.borrow_mut().esm.insert(name.into(), module.clone());
        }
        Ok(module)
    }

    fn normalize_name(name: &str) -> (bool, bool, &str, &str) {
        if !name.starts_with("__") {
            // If name doesn’t start with "__", return defaults
            return (false, false, name, name);
        }

        if let Some(cjs_path) = name.strip_prefix(CJS_IMPORT_PREFIX) {
            // If it starts with CJS_IMPORT_PREFIX, mark as from_cjs_import
            return (true, false, name, cjs_path);
        }

        if let Some(cjs_path) = name.strip_prefix(CJS_LOADER_PREFIX) {
            // If it starts with CJS_LOADER_PREFIX, mark as is_cjs
            return (false, true, cjs_path, cjs_path);
        }

        // Default return if no prefixes match
        (false, false, name, name)
    }

    fn load_module<'js>(
        ctx: &Ctx<'js>,
        name: &str,
        attr: &Option<ImportAttributes<'js>>,
    ) -> Result<(Module<'js>, Option<String>)> {
        let ctx = ctx.clone();

        let (from_cjs_import, is_cjs, normalized_name, raw_path) = Self::normalize_name(name);

        let url_path = crate::module::resolver::file_url_to_path_and_query(raw_path);
        let fs_path_owned;
        let path: &str = match &url_path {
            Some((fs_path, _)) => {
                fs_path_owned = fs_path.clone();
                fs_path_owned.as_str()
            },
            None => raw_path,
        };

        lexe_utils::permissions::ensure_fs_read(&ctx, path)?;
        //json files can never be from CJS imports as they are handled by require
        if !from_cjs_import {
            #[cfg(all(feature = "webassembly", feature = "process"))]
            if lexe_process::has_exec_flag("--experimental-wasm-modules")
                && (path.ends_with(".wasm") || extensionless_wasm(&ctx, path)?)
            {
                crate::module::resolver::validate_import_attributes(&ctx, path, attr.as_ref())?;
                let url = crate::module::resolver::path_or_url_to_file_url(raw_path);
                let wasm = crate::webassembly::esm::declare(&ctx, normalized_name, &url, path)?;
                return Ok((wasm, Some(url)));
            }
            if path.ends_with(".json") {
                crate::module::resolver::validate_import_attributes(&ctx, path, attr.as_ref())?;
                let mut json = String::new();
                if url_path
                    .as_ref()
                    .is_some_and(|(_, suffix)| suffix.is_some())
                {
                    let contents = std::fs::read(path)?;
                    json.push_str("export default JSON.parse(\"");
                    escape_json_string(&mut json, &contents);
                } else {
                    // Share the CommonJS cache in either load order. Query and
                    // fragment variants have independent ESM identities.
                    json.push_str("export default require(\"");
                    escape_json_string(&mut json, path.as_bytes());
                }
                json.push_str("\");");
                return Ok((Module::declare(ctx, normalized_name, json)?, None));
            }
            // .mjs → ESM; .cjs → CJS; .js / extensionless follow package "type"
            // (and `__cjsm:` always forces the CJS facade).
            let format = if is_cjs {
                crate::package::resolver::DetectedFormat::Cjs {
                    allow_esm_detect: false,
                }
            } else {
                detect_file_format(path).map_err(|err| err.throw(&ctx))?
            };
            if format.is_cjs() {
                let url = if url_path.is_some() {
                    raw_path.to_string()
                } else {
                    crate::module::resolver::path_or_url_to_file_url(path)
                };
                trace!("+- Loading cjs module: {}\n", normalized_name);
                let entry = ctx
                    .userdata::<crate::module::extensions::EntryPath>()
                    .is_some_and(|p| p.0 == path || p.0 == url);
                if entry || path.ends_with(".node") {
                    return Ok((Self::load_cjs_module(path, ctx)?, Some(url)));
                }
                if let Some(module) = get_live_cached_module(&ctx, path, path) {
                    return Ok((module, Some(url)));
                }
                lexe_utils::permissions::ensure_fs_read(&ctx, path)?;
                let raw = std::fs::read_to_string(path)?;
                let source = if is_typescript_filename(path) {
                    strip_file(&ctx, path, &raw)?
                } else {
                    raw
                };
                let source = source.strip_prefix('\u{feff}').unwrap_or(&source);
                let source = if source.starts_with("#!") {
                    source.find('\n').map_or("", |idx| &source[idx..])
                } else {
                    source
                };
                let esm = format.allow_esm_loader_fallback()
                    && ["import", "export", "await"]
                        .iter()
                        .any(|token| source.contains(token))
                    && !crate::module::extensions::can_parse_commonjs(&ctx, path, source)?;
                let module = if esm {
                    let module = declare_esm_with_cache(&ctx, path, source.as_bytes())?;
                    crate::module::extensions::warn_typeless(&ctx, path)?;
                    module
                } else {
                    super::cjs::declare(&ctx, path, source)?
                };
                let state = ctx.userdata::<RefCell<ModuleCache>>().or_throw(&ctx)?;
                state.borrow_mut().esm.insert(path.into(), module.clone());
                return Ok((module, Some(url)));
            }
        }

        let resolved_fs = path::resolve_path([path].iter())?;
        let cache_key = if url_path.is_some() {
            raw_path
        } else {
            resolved_fs.as_str()
        };

        let binding = ctx.userdata::<RefCell<ModuleCache>>().or_throw(&ctx)?;

        let module = if let Some(module) = get_live_cached_module(&ctx, cache_key, normalized_name)
        {
            trace!("+- Loading esm module via cache: {}\n", cache_key);
            (module, None)
        } else {
            let bytes = std::fs::read(&resolved_fs)?;
            let module = if from_cjs_import {
                trace!("+- Loading cjs module via import: {}\n", resolved_fs);
                let stripped_bytes = if is_typescript_filename(&resolved_fs) {
                    let s = std::str::from_utf8(&bytes).map_err(|_| {
                        Error::new_loading_message(
                            &resolved_fs,
                            "invalid UTF-8 in TypeScript module",
                        )
                    })?;
                    strip_file(&ctx, &resolved_fs, s)?.into_bytes()
                } else {
                    bytes
                };
                let source = prepend_cjs_dirname_filename(&resolved_fs, &stripped_bytes)?;
                declare_esm_with_cache(&ctx, normalized_name, source.as_bytes())?
            } else {
                let mut source: &[u8] = &bytes;

                if source.starts_with(b"#!") {
                    source = source.splitn(2, |&c| c == b'\n').nth(1).unwrap_or(source);
                }

                let stripped_bytes;
                if is_typescript_filename(&resolved_fs) {
                    let s = std::str::from_utf8(source).map_err(|_| {
                        Error::new_loading_message(
                            &resolved_fs,
                            "invalid UTF-8 in TypeScript module",
                        )
                    })?;
                    stripped_bytes = strip_file(&ctx, &resolved_fs, s)?.into_bytes();
                    source = &stripped_bytes;
                }

                trace!("+- Loading esm module: {}\n", resolved_fs);
                declare_esm_with_cache(&ctx, normalized_name, source)?
            };
            {
                let mut cache = binding.borrow_mut();
                cache.esm.insert(cache_key.into(), module.clone());
            }

            let url = if url_path.is_some() {
                raw_path.to_string()
            } else {
                crate::module::resolver::path_or_url_to_file_url(&resolved_fs)
            };
            (module, Some(url))
        };

        Ok(module)
    }
}

impl Loader for PackageLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        attr: Option<ImportAttributes<'js>>,
    ) -> Result<Module<'js>> {
        trace!("Try load '{}'", name);
        if let Some(error) = ctx
            .userdata::<RefCell<ModuleCache>>()
            .and_then(|cache| cache.borrow().load_errors.get(name).cloned())
        {
            return Err(ctx.throw(error));
        }
        let (module, url) = match Self::load_module(ctx, name, &attr) {
            Ok(value) => value,
            Err(e) if e.is_exception() => {
                let error = ctx.catch();
                // ESM memoizes a failed parse by URL. A resolver miss is not
                // cached, so imports can see files created after the miss.
                if error
                    .as_object()
                    .is_some_and(|o| o.get::<_, String>("name").is_ok_and(|v| v == "SyntaxError"))
                {
                    if let Some(cache) = ctx.userdata::<RefCell<ModuleCache>>() {
                        cache
                            .borrow_mut()
                            .load_errors
                            .insert(name.into(), error.clone());
                    }
                }
                return Err(ctx.throw(error));
            },
            Err(e) => return Err(e),
        };
        if let Some(url) = url {
            let meta: Object = module.meta()?;
            crate::module::resolver::populate_import_meta(ctx, &meta, &url)?;
        }

        Ok(module)
    }
}

#[cfg(test)]
mod tests {
    use super::prepend_cjs_dirname_filename;

    #[test]
    fn prepend_cjs_dirname_filename_escapes_special_characters() {
        let source = b"module.exports = __filename;";
        let result =
            prepend_cjs_dirname_filename(r#"C:\proj\quote"path\file.cjs"#, source).unwrap();
        assert!(result.starts_with("var __filename=\""));
        assert!(result.contains("quote\\\"path"));
        assert!(result.contains("var __dirname="));
        assert!(!result.contains("const __filename"));
        assert!(!result.contains("const __dirname"));
        assert!(result.ends_with("module.exports = __filename;"));
    }

    #[test]
    fn prepend_cjs_dirname_filename_uses_forward_slashes() {
        let source = b"module.exports = { __filename, __dirname };";
        let result = prepend_cjs_dirname_filename("/a/b/module.cjs", source).unwrap();
        assert!(result.contains("var __filename=\"/a/b/module.cjs\""));
        assert!(result.contains("var __dirname=\"/a/b\""));
    }

    #[test]
    fn prepend_cjs_dirname_filename_uses_var_bindings() {
        let source = b"__dirname = '/mutated';";
        let result = prepend_cjs_dirname_filename("/a/b/module.cjs", source).unwrap();
        assert!(result.starts_with("var __filename="));
        assert!(result.contains(";var __dirname="));
    }
}
