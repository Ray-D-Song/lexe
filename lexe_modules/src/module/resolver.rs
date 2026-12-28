// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{
    cell::RefCell,
    collections::HashSet,
    path::{Path, PathBuf},
};

use lexe_utils::result::ResultExt;
use rquickjs::{
    function::Constructor,
    loader::{ImportAttributes, Resolver},
    prelude::Func,
    Ctx, Error, Function, Object, Result,
};
use tracing::trace;
use url::Url;

use crate::{
    modules::path, package::resolver::require_resolve_with_options, CJS_IMPORT_PREFIX,
    CJS_LOADER_PREFIX,
};

use super::{facade::unknown_builtin_module, Hook, ModuleHookState, ModuleNames};

#[derive(Debug, Default)]
pub struct ModuleResolver {
    modules: HashSet<String>,
}

impl ModuleResolver {
    #[must_use]
    pub fn add_name<P: Into<String>>(mut self, path: P) -> Self {
        self.modules.insert(path.into());
        self
    }
}

impl Resolver for ModuleResolver {
    fn resolve(
        &mut self,
        ctx: &Ctx<'_>,
        base: &str,
        name: &str,
        attr: Option<ImportAttributes<'_>>,
    ) -> Result<String> {
        #[cfg(feature = "vm")]
        if crate::vm::shadow::is_shadow(ctx) {
            return super::shadow::resolve(ctx, base, name, attr.as_ref());
        }
        let name = name.trim_start_matches(CJS_IMPORT_PREFIX);
        let name = if name
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("data:"))
        {
            name
        } else {
            name.trim_end_matches('/')
        };

        let base = base.trim_start_matches(CJS_IMPORT_PREFIX);

        trace!("Try resolve '{}' from '{}'", name, base);

        let has_hooks = ctx
            .userdata::<RefCell<ModuleHookState>>()
            .is_some_and(|b| !b.borrow().hooks.is_empty());

        if ctx
            .userdata::<super::register_worker::InternalLoader>()
            .is_some()
        {
            if let Some(resolved) = super::register_worker::resolve_nested(ctx, base, name)? {
                if let Some(builtin) = ctx
                    .userdata::<ModuleNames>()
                    .and_then(|names| names.resolve_builtin(&resolved))
                {
                    return Ok(builtin);
                }
                if let Some((file, None)) = file_url_to_path_and_query(&resolved) {
                    validate_import_attributes(ctx, &file, attr.as_ref())?;
                    return Ok(file);
                }
                return Ok(resolved);
            }
        }
        if !has_hooks
            || super::hooks::loading_builtin(ctx, name)
            || self.modules.contains(base)
            || ctx.userdata::<ModuleNames>().is_some_and(|names| {
                names.is_builtin(base) || names.enabled_node_only().contains(base)
            })
        {
            if let Some(resolved) = resolve_native_module_name(name, &self.modules) {
                validate_import_attributes(ctx, &resolved, attr.as_ref())?;
                trace!("+- Resolved by `NativeModule`: {}", resolved);
                return Ok(resolved);
            }
            return Err(Error::new_resolving(base, name));
        }

        let parent_url = path_or_url_to_file_url(base);
        let hooks = ctx
            .userdata::<RefCell<ModuleHookState>>()
            .or_throw(ctx)?
            .borrow()
            .hooks
            .clone();
        let entry = ctx
            .userdata::<super::extensions::EntryPath>()
            .is_some_and(|e| e.0 == name);
        let request = if entry && path::is_absolute(name) {
            path_or_url_to_file_url(name)
        } else {
            name.to_string()
        };
        let result = resolve_hooks_with_attrs(
            ctx,
            &hooks,
            &request,
            if entry { "" } else { &parent_url },
            false,
            attr.as_ref(),
        )?;
        let short_circuit = result
            .get::<_, Option<bool>>("shortCircuit")?
            .unwrap_or(false);
        let next_resolve = !short_circuit;
        let x: String = result.get("url")?;
        let builtin = resolve_native_module_name(&x, &self.modules).or_else(|| {
            // An embedded JS module must have the same QuickJS cache key
            // as EmbeddedResolver gives it before the first hook is installed.
            ctx.userdata::<ModuleNames>()
                .and_then(|names| names.resolve_builtin(&x))
                .map(|id| id.trim_start_matches("node:").to_owned())
        });
        // A load hook can provide source for a node: URL returned by a
        // resolve hook. Check unknown builtins only after the load chain.
        // QuickJS calls the loader with the normalized name (e.g. "zlib"
        // for "node:zlib"). Remember user resolutions even without a hint.
        let format = result
            .get::<_, Option<String>>("format")?
            .or_else(|| builtin.as_ref().map(|_| "builtin".to_owned()));
        if let (Some(format), Some(cache)) = (format, ctx.userdata::<RefCell<super::ModuleCache>>())
        {
            cache
                .borrow_mut()
                .hook_formats
                .insert(builtin.as_ref().unwrap_or(&x).clone(), format);
        }

        if next_resolve {
            trace!("|  Determined as `nextResolve`: {}", x);
        } else {
            trace!("|  Determined as `NormalCircuit`: {}", x);
        }

        if let Some(resolved) = builtin {
            trace!("+- Resolved by `NativeModule`: {}", resolved);
            return Ok(resolved);
        }

        if let Some((path, None)) = file_url_to_path_and_query(&x) {
            // Hooks can be installed after the entry graph was linked. The
            // file URL and the existing normalized filename share one module.
            if crate::package::loader::get_live_cached_module(ctx, &path, &path).is_some() {
                validate_import_attributes(ctx, &path, attr.as_ref())?;
                return Ok(path);
            }
        }
        if short_circuit || x.starts_with("file://") || x.starts_with("node:") || x.contains(':') {
            trace!("+- Resolved by hook/URL: {}", x);
            return Ok(x);
        }

        Err(Error::new_resolving(base, x))
    }
}

pub fn path_or_url_to_file_url(input: &str) -> String {
    let input = input
        .strip_prefix(CJS_LOADER_PREFIX)
        .or_else(|| input.strip_prefix(CJS_IMPORT_PREFIX))
        .unwrap_or(input);
    if input.contains("://")
        || input.starts_with("node:")
        || input.starts_with("data:")
        || input.starts_with("opencode:")
    {
        return input.to_string();
    }
    let candidate = if input.is_empty() || input == "eval_script" {
        if let Ok(cwd) = std::env::current_dir() {
            cwd.join(if input.is_empty() { "index.js" } else { input })
        } else {
            PathBuf::from(input)
        }
    } else if path::is_absolute(input) {
        PathBuf::from(input)
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(input)
    } else {
        PathBuf::from(input)
    };
    Url::from_file_path(&candidate)
        .map(String::from)
        .unwrap_or_else(|()| {
            #[cfg(windows)]
            {
                format!("file:///{}", candidate.to_string_lossy().replace('\\', "/"))
            }
            #[cfg(not(windows))]
            {
                format!("file://{}", candidate.to_string_lossy())
            }
        })
}

pub fn file_url_to_path_and_query(input: &str) -> Option<(String, Option<String>)> {
    if !input.starts_with("file://") {
        return None;
    }
    let parsed = Url::parse(input).ok()?;
    let suffix = &parsed[url::Position::AfterPath..];
    let query = (!suffix.is_empty()).then(|| suffix.to_owned());
    let fs_path = parsed.to_file_path().ok()?;
    Some((fs_path.to_string_lossy().replace('\\', "/"), query))
}

/// Resolve URL syntax before turning it into a filesystem path. Bare package
/// names (including #imports) must still go through package resolution.
pub(crate) fn file_specifier_url(spec: &str, parent: &str) -> Option<Url> {
    if spec.starts_with("file:") {
        return Url::parse(spec).ok();
    }
    if !spec.starts_with("./") && !spec.starts_with("../") && !spec.starts_with('/') {
        return None;
    }
    let parent = Url::parse(&path_or_url_to_file_url(parent)).ok()?;
    let url = parent.join(spec).ok()?;
    (url.scheme() == "file").then_some(url)
}

/// Check at resolution time, before QuickJS can reuse an already loaded module.
pub fn validate_import_attributes(
    ctx: &Ctx<'_>,
    path: &str,
    attributes: Option<&ImportAttributes<'_>>,
) -> Result<()> {
    let reject = |code: &str, message: String| -> Result<()> {
        let ctor: Constructor = ctx.globals().get("TypeError")?;
        let err: Object = ctor.construct((message,))?;
        err.set("code", code)?;
        Err(ctx.throw(err.into_value()))
    };
    let ty = attributes
        .map(|attrs| attrs.get_type())
        .transpose()?
        .flatten();
    let json = if lexe_utils::string::is_data_url(path) {
        let mime = path[5..].split([';', ',']).next().unwrap_or("").trim();
        match mime.to_ascii_lowercase().as_str() {
            "application/json" => true,
            "text/javascript"
            | "application/javascript"
            | "text/ecmascript"
            | "application/ecmascript"
            | "text/jscript" => false,
            _ if ty.is_none() && attributes.is_some_and(|attrs| attrs.keys().next().is_some()) => {
                return reject(
                    "ERR_IMPORT_ATTRIBUTE_UNSUPPORTED",
                    "Unsupported import attribute".to_string(),
                )
            },
            _ => {
                return reject(
                    "ERR_UNKNOWN_MODULE_FORMAT",
                    format!("Unknown module format: {mime} for URL {path}"),
                )
            },
        }
    } else {
        path.ends_with(".json")
    };
    match (json, ty.as_deref()) {
        (true, None) => {
            return reject(
                "ERR_IMPORT_ATTRIBUTE_MISSING",
                format!("Module \"{path}\" needs an import attribute of \"type: json\""),
            )
        },
        (false, Some("json")) => {
            return reject(
                "ERR_IMPORT_ATTRIBUTE_TYPE_INCOMPATIBLE",
                format!("Module \"{path}\" is not of type \"json\""),
            )
        },
        (_, Some(value)) if value != "json" => {
            return reject(
                "ERR_IMPORT_ATTRIBUTE_UNSUPPORTED",
                format!("Import attribute \"type\" of value \"{value}\" is not supported"),
            )
        },
        _ => {},
    }
    if let Some(attrs) = attributes {
        for key in attrs.keys() {
            let key = key?;
            if key != "type" {
                return reject(
                    "ERR_IMPORT_ATTRIBUTE_UNSUPPORTED",
                    format!("Import attribute \"{key}\" is not supported"),
                );
            }
        }
    }
    Ok(())
}

fn url_or_path_to_fs_path(input: &str) -> String {
    if let Some((fs_path, _)) = file_url_to_path_and_query(input) {
        return fs_path;
    }
    if input.is_empty() || input == "eval_script" {
        if let Ok(cwd) = std::env::current_dir() {
            return cwd
                .join(if input.is_empty() { "index.js" } else { input })
                .to_string_lossy()
                .replace('\\', "/");
        }
    }
    input.to_string()
}

fn module_not_found_esm(ctx: &Ctx<'_>, spec: &str, parent: &str) -> Result<String> {
    let message = format!("Cannot find module '{spec}' imported from {parent}");
    let err_ctor: Constructor = ctx.globals().get("Error")?;
    let err: Object = err_ctor.construct((message,))?;
    err.set("code", "ERR_MODULE_NOT_FOUND")?;
    Err(ctx.throw(err.into_value()))
}

pub fn default_esm_resolve(ctx: &Ctx<'_>, spec: &str, parent_url_or_path: &str) -> Result<String> {
    if spec.is_empty() {
        return module_not_found_esm(ctx, spec, parent_url_or_path);
    }
    if !spec.ends_with('/') {
        if let Some(names) = ctx.userdata::<ModuleNames>() {
            if let Some(builtin_request) = names.disabled_node_builtin_error_request(spec) {
                unknown_builtin_module(ctx, &builtin_request)?;
                unreachable!();
            }
            if names.resolve_builtin(spec).is_some() {
                let bare = spec.strip_prefix("node:").unwrap_or(spec);
                return Ok(format!("node:{bare}"));
            }
        }

        if let Ok(hooked_fn) = ctx.globals().get::<_, Function>("__require_hook") {
            let embedded_spec = spec.strip_prefix("node:").unwrap_or(spec);
            if hooked_fn
                .call::<_, String>((embedded_spec, parent_url_or_path))
                .is_ok()
            {
                return Ok(format!("node:{embedded_spec}"));
            }
        }
    }
    if !spec.starts_with("file:") && !path::is_absolute(spec) {
        if let Ok(url) = Url::parse(spec) {
            return Ok(url.into());
        }
    }
    if spec.starts_with('/') || crate::package::resolver::is_relative(spec) {
        if let Ok(parent) = Url::parse(parent_url_or_path) {
            if !parent.cannot_be_a_base() && parent.scheme() != "file" {
                if let Ok(url) = parent.join(spec) {
                    return Ok(url.into());
                }
            }
        }
    }

    if !spec.starts_with("file:") && !path::is_absolute(parent_url_or_path) {
        if let Ok(base) = Url::parse(parent_url_or_path) {
            if base.cannot_be_a_base() {
                let err = rquickjs::Exception::throw_type(ctx, &format!(
                    "Failed to resolve module specifier \"{spec}\" from \"{base}\": Invalid relative URL or base scheme is not hierarchical."
                ));
                return Err(lexe_utils::error::with_code(
                    ctx,
                    err,
                    "ERR_UNSUPPORTED_RESOLVE_REQUEST",
                ));
            }
            if base.scheme() != "file" {
                let err = rquickjs::Exception::throw_type(ctx, "Invalid URL");
                return Err(lexe_utils::error::with_code(ctx, err, "ERR_INVALID_URL"));
            }
        }
    }
    let parent_fs = url_or_path_to_fs_path(parent_url_or_path);

    if let Some(url) = file_specifier_url(spec, parent_url_or_path) {
        return Ok(url.into());
    }

    match require_resolve_with_options(ctx, spec, &parent_fs, None, true, None) {
        Ok(resolved) => {
            if ctx
                .userdata::<ModuleNames>()
                .is_some_and(|names| names.resolve_builtin(&resolved).is_some())
            {
                return Ok(format!("node:{}", resolved.trim_start_matches("node:")));
            }
            let mut url = path_or_url_to_file_url(&resolved);
            if spec.ends_with('/') && !url.ends_with('/') {
                url.push('/');
            }
            Ok(url)
        },
        Err(err) if err.is_resolving() => module_not_found_esm(ctx, spec, parent_url_or_path),
        Err(err) => Err(err),
    }
}

// The default resolver supplied to a loader validates its file target.
// import.meta.resolve itself can still describe a nonexistent file URL.
pub fn default_hook_resolve(
    ctx: &Ctx<'_>,
    spec: &str,
    parent: &str,
    conditions: Option<Vec<String>>,
) -> Result<String> {
    let url = crate::package::resolver::with_hook_conditions(conditions, || {
        default_esm_resolve(ctx, spec, parent)
    })?;
    if let Some((path, _)) = file_url_to_path_and_query(&url) {
        lexe_utils::permissions::ensure_fs_read(ctx, &path)?;
        let file = Path::new(&path);
        if !file.is_file() {
            let directory = file.is_dir();
            let (code, message) = if directory {
                ("ERR_UNSUPPORTED_DIR_IMPORT", format!("Directory import '{path}' is not supported resolving ES modules imported from {parent}"))
            } else {
                (
                    "ERR_MODULE_NOT_FOUND",
                    format!("Cannot find module '{path}' imported from {parent}"),
                )
            };
            let error = rquickjs::Exception::from_message(ctx.clone(), &message)?;
            error.set("code", code)?;
            error.set("url", url)?;
            return Err(error.throw());
        }
    }
    Ok(url)
}

pub fn resolve_import_meta(ctx: &Ctx<'_>, parent_url: &str, spec: &str) -> Result<String> {
    let has_hooks = ctx
        .userdata::<RefCell<ModuleHookState>>()
        .is_some_and(|b| !b.borrow().hooks.is_empty());
    if has_hooks {
        let resolved = match module_hook_resolve(ctx, spec, parent_url) {
            Ok((_, _, resolved)) => resolved,
            Err(e) if e.is_exception() => {
                // The hook receives the same validation errors as import().
                // import.meta.resolve can still return their resolved URL.
                let err = ctx.catch();
                if let Some(obj) = err.as_object() {
                    if matches!(
                        obj.get::<_, String>("code").as_deref(),
                        Ok("ERR_MODULE_NOT_FOUND" | "ERR_UNSUPPORTED_DIR_IMPORT")
                    ) {
                        if let Ok(url) = obj.get::<_, String>("url") {
                            return Ok(url);
                        }
                    }
                }
                return Err(ctx.throw(err));
            },
            Err(e) => return Err(e),
        };
        if resolved.contains("://")
            || resolved.starts_with("node:")
            || resolved.starts_with("data:")
        {
            Ok(resolved)
        } else {
            default_esm_resolve(ctx, &resolved, parent_url)
        }
    } else {
        default_esm_resolve(ctx, spec, parent_url)
    }
}

#[cfg(feature = "process")]
fn import_meta_parent(ctx: &Ctx<'_>, value: &rquickjs::Value<'_>) -> Result<String> {
    if let Some(name) = value.as_string() {
        return name.to_string();
    }
    #[cfg(feature = "url")]
    if let Ok(url) = rquickjs::Class::<lexe_url::url_class::URL>::from_value(value) {
        return Ok(url.try_borrow()?.href());
    }
    Err(lexe_utils::error::invalid_arg(
        ctx,
        "parentURL",
        "string or an instance of URL",
        Some(value),
    ))
}

pub fn populate_import_meta<'js>(ctx: &Ctx<'js>, meta: &Object<'js>, url: &str) -> Result<()> {
    let main = ctx
        .userdata::<super::extensions::EntryPath>()
        .is_some_and(|entry| entry.0 == url || path_or_url_to_file_url(&entry.0) == url);
    if let Some((fs_path, _)) = file_url_to_path_and_query(url) {
        let dirname = path::dirname(&fs_path);
        meta.set("dirname", dirname)?;
        meta.set("filename", fs_path)?;
    } else if std::path::Path::new(url).is_absolute() {
        if let Some(parent) = Path::new(url).parent() {
            meta.set("dirname", parent.to_string_lossy().as_ref())?;
        }
        meta.set("filename", url)?;
    }

    meta.set("main", main)?;
    if ctx
        .userdata::<super::register_worker::InternalLoader>()
        .is_some()
    {
        meta.set("url", url)?;
        return Ok(());
    }
    let parent_url = path_or_url_to_file_url(url);
    meta.set(
        "resolve",
        Func::from(
            move |ctx: Ctx<'_>,
                  spec: rquickjs::Coerced<String>,
                  parent: rquickjs::function::Opt<rquickjs::Value>|
                  -> Result<String> {
                #[cfg(feature = "process")]
                if lexe_process::has_exec_flag("--experimental-import-meta-resolve") {
                    if let Some(value) = parent.0.filter(|v| !v.is_undefined()) {
                        let base = import_meta_parent(&ctx, &value)?;
                        return resolve_import_meta(&ctx, &base, &spec.0);
                    }
                }
                #[cfg(not(feature = "process"))]
                let _ = parent;
                resolve_import_meta(&ctx, &parent_url, &spec.0)
            },
        ),
    )?;
    meta.set("url", url)?;
    Ok(())
}

fn resolve_native_module_name(name: &str, modules: &HashSet<String>) -> Option<String> {
    if matches!(name, "sys" | "node:sys") && modules.contains("util") {
        return Some("util".into());
    }
    if modules.contains(name) {
        return Some(name.to_string());
    }

    if let Some(bare) = name.strip_prefix("node:") {
        if modules.contains(bare) {
            return Some(bare.to_string());
        }
    }

    None
}

pub fn module_hook_resolve<'js>(ctx: &Ctx<'js>, x: &str, y: &str) -> Result<(bool, bool, String)> {
    trace!("|  module_hook_resolve(x, y):({}, {})", x, y);

    let hooks = ctx
        .userdata::<RefCell<ModuleHookState>>()
        .or_throw(ctx)?
        .borrow()
        .hooks
        .clone();
    if hooks.is_empty() {
        return Ok((false, false, x.into()));
    }
    let result = resolve_hooks(ctx, &hooks, x, y, false)?;
    let short = result
        .get::<_, Option<bool>>("shortCircuit")?
        .unwrap_or(false);
    Ok((short, !short, result.get("url")?))
}

pub(super) fn resolve_hooks<'js>(
    ctx: &Ctx<'js>,
    hooks: &[Hook<'js>],
    spec: &str,
    parent: &str,
    require: bool,
) -> Result<Object<'js>> {
    resolve_hooks_with_attrs(ctx, hooks, spec, parent, require, None)
}

fn resolve_hooks_with_attrs<'js>(
    ctx: &Ctx<'js>,
    hooks: &[Hook<'js>],
    spec: &str,
    parent: &str,
    require: bool,
    attrs: Option<&ImportAttributes<'_>>,
) -> Result<Object<'js>> {
    let context = super::hooks::context(ctx, require)?;
    if let Some(ty) = attrs.map(|a| a.get_type()).transpose()?.flatten() {
        context
            .get::<_, Object>("importAttributes")?
            .set("type", ty)?;
    }
    if !parent.is_empty() {
        context.set("parentURL", path_or_url_to_file_url(parent))?;
    }
    let fallback = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, spec: String, context: Object<'js>| -> Result<Object<'js>> {
            let parent = context
                .get::<_, Option<String>>("parentURL")?
                .unwrap_or_else(|| path_or_url_to_file_url(""));
            let url = if require {
                let obj = Object::new(ctx.clone())?;
                obj.set("filename", url_or_path_to_fs_path(&parent))?;
                let resolved = crate::package::resolver::with_hook_conditions(
                    context.get("conditions")?,
                    || super::facade::call_resolve_filename(&ctx, &spec, Some(obj), None),
                )?;
                if ctx
                    .userdata::<ModuleNames>()
                    .is_some_and(|names| names.resolve_builtin(&resolved).is_some())
                {
                    format!("node:{}", resolved.trim_start_matches("node:"))
                } else {
                    path_or_url_to_file_url(&resolved)
                }
            } else {
                default_hook_resolve(&ctx, &spec, &parent, context.get("conditions")?)?
            };
            let obj = Object::new(ctx)?;
            super::loader::set_resolve_format(&obj, &url, require)?;
            obj.set("url", url)?;
            Ok(obj)
        },
    )?;
    super::hooks::run(ctx, hooks, "resolve", spec, context, fallback)
}
