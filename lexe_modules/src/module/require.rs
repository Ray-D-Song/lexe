// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{cell::RefCell, rc::Rc};

use lexe_utils::{
    io::BYTECODE_FILE_EXT,
    trace_events::{self as events, json},
};
use rquickjs::{Ctx, Object, Result, Value};
use tracing::trace;

use crate::CJS_IMPORT_PREFIX;

use super::extensions::load_via_extensions;
use super::facade::{call_resolve_filename, get_or_create_module_record};
use super::import_load::load_via_import;
use super::{ModuleNames, RequireState};

pub(super) fn circular_exports<'js>(
    ctx: &Ctx<'js>,
    exports: &Value<'js>,
    begin: bool,
) -> Result<()> {
    if !exports.is_object() || unsafe { rquickjs::qjs::JS_IsProxy(exports.as_raw()) } {
        return Ok(());
    }
    let cycle = ctx
        .userdata::<RefCell<super::facade::ModuleFacadeState>>()
        .unwrap()
        .borrow()
        .cycle
        .clone();
    cycle.call((exports.clone(), begin))
}

/// A CommonJS source explicitly supplied by an asynchronous loader still
/// uses the CJS filename search before handing the URL to the ESM loader.
pub(super) fn imported_specifier<'js>(
    ctx: &Ctx<'js>,
    parent: &Object<'js>,
    request: &str,
) -> Result<String> {
    if ctx
        .userdata::<ModuleNames>()
        .is_some_and(|names| names.is_builtin(request))
    {
        return Ok(request.to_owned());
    }
    let path = call_resolve_filename(ctx, request, Some(parent.clone()), None)?;
    Ok(super::resolver::path_or_url_to_file_url(&path))
}

fn debug_module_timer() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("NODE_DEBUG").is_ok_and(|flags| {
            flags.to_ascii_lowercase().split(',').any(|pattern| {
                let mut pieces = pattern.trim().split('*');
                let Some(mut rest) = "module_timer".strip_prefix(pieces.next().unwrap()) else {
                    return false;
                };
                let Some(tail) = pieces.next_back() else {
                    return rest.is_empty();
                };
                let Some(middle) = rest.strip_suffix(tail) else {
                    return false;
                };
                rest = middle;
                for part in pieces {
                    let Some((_, after)) = rest.split_once(part) else {
                        return false;
                    };
                    rest = after;
                }
                true
            })
        })
    })
}

pub fn require_from_module<'js>(
    ctx: Ctx<'js>,
    parent: Object<'js>,
    specifier: String,
    link_parent: bool,
) -> Result<Value<'js>> {
    const GROUP: &str = "node,node.module_timer";
    let _event = if events::enabled(GROUP) {
        events::Span::begin(GROUP, format!("require('{specifier}')"), || json!({}))
    } else {
        None
    };
    let debug = debug_module_timer().then(|| (std::time::Instant::now(), specifier.clone()));
    let result = lexe_utils::ctx::with_host_frame(
        &ctx,
        c"node:internal/modules/cjs/loader",
        c"wrapModuleLoad",
        || require_impl(ctx.clone(), parent, specifier, link_parent, false),
    );
    if let Some((start, name)) = debug {
        eprintln!(
            "MODULE_TIMER {}: [{name}]: {:.3}ms",
            std::process::id(),
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
    result
}

// process.getBuiltinModule always looks up the real builtin, even if a
// require hook redirects requests or the application modifies require.cache.
pub(super) fn require_builtin<'js>(ctx: Ctx<'js>, name: String) -> Result<Value<'js>> {
    let specifier = if name.starts_with("node:") {
        name
    } else {
        format!("node:{name}")
    };
    let parent = Object::new(ctx.clone())?;
    require_impl(ctx, parent, specifier, false, true)
}

fn require_impl<'js>(
    ctx: Ctx<'js>,
    parent: Object<'js>,
    specifier: String,
    link_parent: bool,
    builtin_only: bool,
) -> Result<Value<'js>> {
    let imported = !builtin_only && super::hooks::from_esm(&parent);
    let hooks = if builtin_only {
        Vec::new()
    } else if imported {
        ctx.userdata::<RefCell<super::ModuleHookState>>()
            .unwrap()
            .borrow()
            .hooks
            .clone()
    } else {
        super::hooks::for_require(&ctx)
    };
    let mut hook_format = None;
    let mut hook_url = None;
    let module_names = ctx.userdata::<ModuleNames>();

    let record_parent = if link_parent {
        Some(parent.clone())
    } else {
        None
    };

    // Match pre-facade require: `__cjs:` is an internal loader key, not a resolve input.
    let is_cjs_import = specifier.starts_with(CJS_IMPORT_PREFIX);

    // Bundled CommonJS sometimes spells builtins as `string_decoder/`.
    // Preserve trailing slashes on packages for exports map resolution.
    let specifier = if !is_cjs_import
        && specifier.ends_with('/')
        && module_names
            .as_ref()
            .is_some_and(|names| names.is_builtin(&specifier))
    {
        specifier.trim_end_matches('/').to_string()
    } else {
        specifier
    };

    let import_name: Rc<str>;
    let import_specifier: Rc<str>;
    let is_builtin;
    let is_bytecode;

    if is_cjs_import {
        is_builtin = false;
        is_bytecode = false;
        import_name = specifier[CJS_IMPORT_PREFIX.len()..].into();
        import_specifier = specifier.clone().into();
    } else {
        if let Some(names) = module_names.as_ref() {
            let trimmed = specifier.trim_end_matches('/');
            if let Some(request) = names.disabled_node_builtin_error_request(trimmed) {
                super::facade::unknown_builtin_module(&ctx, &request)?;
            }
        }

        if specifier.starts_with("node:")
            && hooks.is_empty()
            && !module_names
                .as_ref()
                .is_some_and(|names| names.is_builtin(&specifier))
        {
            super::facade::unknown_builtin_module(&ctx, &specifier)?;
        }
        let resolved = if builtin_only {
            specifier.clone()
        } else if hooks.iter().any(|hook| hook.resolve.is_some()) {
            let base = super::facade::canonical_parent_filename(&ctx, Some(parent.clone()))?;
            let request = if imported {
                imported_specifier(&ctx, &parent, &specifier)?
            } else {
                specifier.clone()
            };
            let response =
                super::resolver::resolve_hooks(&ctx, &hooks, &request, &base, !imported)?;
            hook_format = response.get::<_, Option<String>>("format")?;
            let url: String = response.get("url")?;
            let path = super::resolver::file_url_to_path_and_query(&url)
                .map(|(file, _)| file)
                .unwrap_or_else(|| url.clone());
            hook_url = Some(url);
            path
        } else {
            call_resolve_filename(&ctx, &specifier, Some(parent.clone()), None)?
        };
        is_bytecode = resolved.ends_with(BYTECODE_FILE_EXT);

        if is_bytecode {
            import_name = resolved.clone().into();
            import_specifier = import_name.clone();
            is_builtin = false;
        } else if let Some(names) = module_names.as_ref() {
            let resolved_trimmed = resolved.trim_end_matches('/');
            if let Some(request) = names.disabled_node_builtin_error_request(resolved_trimmed) {
                super::facade::unknown_builtin_module(&ctx, &request)?;
            }
            // Builtins must be looked up with the trailing separator removed:
            // bundled CommonJS helpers `require("string_decoder/")`, and Node
            // accepts that form. Looking up the untrimmed name falls through to
            // the package resolver and fails.
            if let Some(builtin_name) = names.resolve_builtin(resolved_trimmed) {
                is_builtin = true;
                import_name = builtin_name.into();
                import_specifier = import_name.clone();
            } else {
                is_builtin = false;
                import_name = resolved.clone().into();
                import_specifier = import_name.clone();
            }
        } else {
            is_builtin = false;
            import_name = resolved.clone().into();
            import_specifier = import_name.clone();
        }
    };

    // A module initializer may install context-local state of its own.
    drop(module_names);
    trace!("Require resolved: {} -> {}", specifier, import_specifier);

    // The node: form bypasses user entries in require.cache. Keep the
    // actual builtin in the private cache so a mock cannot replace it.
    let explicit_builtin = is_builtin && specifier.starts_with("node:");
    if explicit_builtin {
        if let Some(value) = ctx
            .userdata::<RefCell<RequireState>>()
            .unwrap()
            .borrow()
            .cache
            .get(&import_name)
        {
            return Ok(value.clone());
        }
    } else {
        let facade = ctx
            .userdata::<RefCell<super::facade::ModuleFacadeState>>()
            .unwrap();
        let js_cache = facade.borrow().cache.clone();
        if let Ok(record) = js_cache.get::<_, Object>(import_name.as_ref()) {
            if record.get::<_, bool>("loaded").unwrap_or(false)
                || (!record.contains_key("loaded")? && record.contains_key("exports")?)
            {
                if let Some(parent) = record_parent.as_ref().filter(|_| !is_builtin) {
                    super::facade::link_child_to_parent(parent, &record, true)?;
                }
                return record.get("exports");
            }
        }
    }

    {
        let binding = ctx.userdata::<RefCell<RequireState>>().unwrap();
        let mut state = binding.borrow_mut();

        if let Some(cached_value) = state.cache.get(import_name.as_ref()) {
            if !is_builtin
                && ctx
                    .userdata::<RefCell<super::facade::ModuleFacadeState>>()
                    .unwrap()
                    .borrow()
                    .cache
                    .get::<_, Object>(import_name.as_ref())
                    .is_err()
            {
                state.cache.remove(import_name.as_ref());
            } else {
                return Ok(cached_value.clone());
            }
        }

        if let Some(obj) = state.progress.get(&import_name) {
            if let Some(record) = obj.as_object() {
                if state.requiring_esm.contains(import_name.as_ref()) {
                    let record = record.clone();
                    drop(state);
                    let from = super::import_load::importer(&record)
                        .or_else(|| parent.get("filename").ok())
                        .unwrap_or_default();
                    return Err(super::import_load::require_cycle(&ctx, &import_name, &from));
                }
                let record = record.clone();
                drop(state);
                drop(binding);
                if let Some(parent) = record_parent.as_ref().filter(|_| !is_builtin) {
                    super::facade::link_child_to_parent(parent, &record, true)?;
                }
                {
                    let exports = record.get::<_, Value>("exports")?;
                    circular_exports(&ctx, &exports, true)?;
                    return Ok(exports);
                }
            }
            return Ok(obj.clone().into_value());
        }
    }

    // Do not cache a rejected builtin evaluation. A caller can clear
    // its uncaught-exception callback and then require domain again.
    if is_builtin && import_name.as_ref() == "domain" {
        ctx.eval::<(), _>(r#"globalThis.process?.[Symbol.for("lexe.checkDomain")]?.()"#)?;
    }

    let mut replacement = None;
    if !is_cjs_import && !is_bytecode && hooks.iter().any(|h| h.load.is_some()) {
        let url = hook_url.unwrap_or_else(|| {
            if is_builtin && import_name.starts_with("node:") {
                import_name.to_string()
            } else if is_builtin {
                format!("node:{import_name}")
            } else {
                super::resolver::path_or_url_to_file_url(&import_name)
            }
        });
        if (imported || is_builtin) && hook_format.is_none() {
            hook_format = super::loader::infer_format(&url, is_builtin);
        }
        let result =
            super::loader::load_hooks(&ctx, &hooks, &url, None, !imported, hook_format.clone())?;
        let format = result.get::<_, Option<String>>("format")?.or(hook_format);
        if format.as_deref() != Some("builtin")
            && result.get::<_, Option<Value>>("source")?.is_some()
        {
            let source = super::loader::source_text(&ctx, &result)?;
            replacement = Some((format, source));
        }
    }
    if (is_builtin && replacement.is_none()) || is_bytecode || is_cjs_import {
        let record = if is_builtin {
            super::facade::module_constructor(
                ctx.clone(),
                rquickjs::function::Opt(Some(import_name.to_string())),
                rquickjs::function::Opt(None),
            )?
        } else {
            get_or_create_module_record(&ctx, import_name.as_ref(), record_parent)?
        };
        record.set("loaded", false)?;
        return load_via_import(ctx, import_name, import_specifier, record);
    }

    let record = get_or_create_module_record(&ctx, import_name.as_ref(), record_parent)?;
    if imported && matches!(&replacement,Some((Some(format),_)) if format=="commonjs") {
        super::hooks::mark_imported(&record)?;
    }
    lexe_utils::ctx::with_host_frame(
        &ctx,
        c"node:internal/modules/cjs/loader",
        c"Function._load",
        || load_via_extensions(ctx.clone(), import_name, record, replacement),
    )
}
