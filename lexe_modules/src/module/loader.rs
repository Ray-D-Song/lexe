// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{cell::RefCell, collections::HashMap, rc::Rc};

use lexe_json::escape::escape_json_string;
use lexe_utils::{any_of::AnyOf2, bytes::ObjectBytes, object::ObjectExt, result::ResultExt};
use rquickjs::{
    loader::{ImportAttributes, Loader},
    module::{Declarations, Exports, ModuleDef},
    Ctx, Error, Exception, Function, Module, Object, Result,
};
use tracing::trace;

use super::{
    compile_cache::declare_esm_with_cache, resolver::file_url_to_path_and_query,
    ts_strip::strip_file, Hook, ModuleHookState,
};
use crate::package::resolver::detect_file_format;

type LoadFn = for<'js> fn(Ctx<'js>, Vec<u8>) -> Result<Module<'js>>;
type Source<'js> = AnyOf2<String, ObjectBytes<'js>>;

#[derive(Debug, Default)]
pub struct ModuleLoader {
    modules: HashMap<String, LoadFn>,
}

// A native module can use require() in its embedded JS initializers.
// Keep those loads private, including when the builtin was imported by ESM.
struct Builtin<D>(std::marker::PhantomData<D>);

impl<D: ModuleDef> ModuleDef for Builtin<D> {
    fn declare<'js>(exports: &Declarations<'js>) -> Result<()> {
        D::declare(exports)
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let Some(state) = ctx.userdata::<RefCell<ModuleHookState>>() else {
            return D::evaluate(ctx, exports);
        };
        let outer = std::mem::replace(&mut state.borrow_mut().initializing_builtin, true);
        drop(state);
        let result = D::evaluate(ctx, exports);
        if let Some(state) = ctx.userdata::<RefCell<ModuleHookState>>() {
            state.borrow_mut().initializing_builtin = outer;
        }
        result
    }
}

impl ModuleLoader {
    fn load_func<'js, D: ModuleDef>(ctx: Ctx<'js>, name: Vec<u8>) -> Result<Module<'js>> {
        Module::declare_def::<Builtin<D>, _>(ctx, name)
    }

    pub fn add_module<N: Into<String>, M: ModuleDef>(&mut self, name: N, _module: M) -> &mut Self {
        self.modules.insert(name.into(), Self::load_func::<M>);
        self
    }

    #[must_use]
    pub fn with_module<N: Into<String>, M: ModuleDef>(mut self, name: N, module: M) -> Self {
        self.add_module(name, module);
        self
    }
}

#[cfg(all(feature = "webassembly", feature = "process"))]
pub(crate) fn install_source_imports(ctx: &Ctx<'_>) -> Result<()> {
    fn load_source<'js>(ctx: Ctx<'js>, name: String) -> Result<rquickjs::Value<'js>> {
        let url = super::resolver::path_or_url_to_file_url(&name);
        let builtin = ctx
            .userdata::<super::ModuleNames>()
            .is_some_and(|names| names.is_builtin(&name));
        let path = file_url_to_path_and_query(&url)
            .filter(|_| !builtin)
            .map(|(p, _)| p);
        match path {
            Some(path)
                if path.ends_with(".wasm")
                    || crate::package::loader::extensionless_wasm(&ctx, &path)? =>
            {
                crate::webassembly::esm::source(&ctx, &url, &path)
            },
            _ => Err(Exception::throw_syntax(
                &ctx,
                &format!("Source phase import object is not defined for module {url}"),
            )),
        }
    }
    crate::webassembly::esm::install_source_prototype(ctx)?;
    let loader = Function::new(ctx.clone(), load_source)?;
    unsafe {
        rquickjs::qjs::JS_SetModuleSourceLoader(ctx.as_raw().as_ptr(), loader.as_value().as_raw())
    };
    Ok(())
}

impl Loader for ModuleLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        attr: Option<ImportAttributes<'js>>,
    ) -> Result<Module<'js>> {
        #[cfg(feature = "vm")]
        if crate::vm::shadow::is_shadow(ctx) {
            return super::shadow::load(ctx, name);
        }
        trace!("Try load '{}'", name);
        super::file_loaded(name);
        let (short_circuit, next_load, format, source) =
            module_hook_load(ctx, name, attr.as_ref())?;

        if short_circuit {
            trace!("+- Loading module via ShortCircuit: {}\n", name);
            let raw_bytes: Vec<u8> = match &source {
                AnyOf2::A(s) => s.as_bytes().to_vec(),
                AnyOf2::B(b) => b.as_bytes(ctx)?.to_vec(),
            };
            let module = match format.as_deref() {
                Some("json") => {
                    let mut json = String::with_capacity(raw_bytes.len() + 40);
                    json.push_str("export default JSON.parse(\"");
                    escape_json_string(&mut json, &raw_bytes);
                    json.push_str("\");");
                    Module::declare(ctx.clone(), name, json)?
                },
                Some("typescript" | "module-typescript") => {
                    let s = std::str::from_utf8(&raw_bytes).map_err(|_| {
                        Exception::throw_type(ctx, "Invalid UTF-8 in TypeScript hook source")
                    })?;
                    let stripped = strip_file(ctx, name, s)?;
                    declare_esm_with_cache(ctx, name, stripped.as_bytes())?
                },
                Some("commonjs" | "commonjs-typescript") => {
                    let s = std::str::from_utf8(&raw_bytes).map_err(|_| {
                        Exception::throw_type(ctx, "Invalid UTF-8 in CommonJS hook source")
                    })?;
                    let code = if format.as_deref() == Some("commonjs-typescript") {
                        strip_file(ctx, name, s)?
                    } else {
                        s.to_string()
                    };
                    let fs_path = file_url_to_path_and_query(name)
                        .map(|(p, _)| p)
                        .unwrap_or_else(|| name.to_string());
                    crate::package::cjs::declare_hook(ctx, name, fs_path, code)?
                },
                Some(other) if !matches!(other, "module" | "javascript") => {
                    let err = Exception::from_message(
                        ctx.clone(),
                        &format!("Unknown module format: {other} for URL {name}"),
                    )?;
                    lexe_utils::error::set_code(err.as_object(), "ERR_UNKNOWN_MODULE_FORMAT")?;
                    return Err(ctx.throw(err.into_value()));
                },
                _ => declare_esm_with_cache(ctx, name, &raw_bytes)?,
            };
            let meta: Object = module.meta()?;
            super::resolver::populate_import_meta(ctx, &meta, name)?;
            return Ok(module);
        };

        if name.starts_with("node:")
            && !ctx
                .userdata::<super::ModuleNames>()
                .is_some_and(|names| names.resolve_builtin(name).is_some())
        {
            super::facade::unknown_builtin_module(ctx, name)?;
        }
        let load = self
            .modules
            .remove(name)
            .ok_or_else(|| Error::new_loading(name))?;

        if next_load {
            trace!("|  Determined as `nextResolve`: {}", name);
        } else {
            trace!("|  Determined as `NormalCircuit`: {}", name);
        }

        trace!("+- Loading module: {}\n", name);
        let module = (load)(ctx.clone(), Vec::from(name))?;
        #[cfg(feature = "process")]
        lexe_process::record_builtin_load(ctx, name);
        Ok(module)
    }
}

pub fn infer_format(name: &str, builtin: bool) -> Option<String> {
    let format = if builtin {
        Some("builtin")
    } else if name.starts_with("data:application/json") {
        Some("json")
    } else if name.starts_with("data:text/javascript")
        || name.starts_with("data:application/javascript")
    {
        Some("module")
    } else {
        let path = file_url_to_path_and_query(name)
            .map(|(p, _)| p)
            .unwrap_or_else(|| name.to_owned());
        match crate::package::resolver::file_extname(&path) {
            ".mjs" => Some("module"),
            ".cjs" => Some("commonjs"),
            ".mts" => Some("module-typescript"),
            ".cts" => Some("commonjs-typescript"),
            ".json" => Some("json"),
            ".js" | ".ts" | "" => detect_file_format(&path).ok().and_then(|f| {
                if !f.is_cjs() {
                    Some("module")
                } else if f.allow_esm_loader_fallback() {
                    None
                } else {
                    Some("commonjs")
                }
            }),
            _ => None,
        }
    };
    format.map(str::to_owned)
}

/// A loader may supply the source for an ambiguous file. A null format
/// defers detection until load, while unknown extensions have no hint.
pub fn set_resolve_format(result: &Object<'_>, url: &str, require: bool) -> Result<()> {
    if let Some(format) = infer_format(url, url.starts_with("node:")) {
        result.set("format", format)?;
    } else if !require {
        if let Some((path, _)) = file_url_to_path_and_query(url) {
            if matches!(
                crate::package::resolver::file_extname(&path),
                "" | ".js" | ".ts"
            ) {
                result.set("format", rquickjs::Value::new_null(result.ctx().clone()))?;
            }
        }
    }
    Ok(())
}

pub fn module_hook_load<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    attr: Option<&ImportAttributes<'js>>,
) -> Result<(bool, bool, Option<String>, Source<'js>)> {
    let bind_state = ctx.userdata::<RefCell<ModuleHookState>>().or_throw(ctx)?;
    let hooks = Rc::new(bind_state.borrow().hooks.clone());

    if hooks.is_empty() || super::hooks::loading_builtin(ctx, name) {
        return Ok((false, false, None, AnyOf2::A("".into())));
    }

    let builtin = ctx
        .userdata::<super::ModuleNames>()
        .is_some_and(|names| names.is_builtin(name) || names.enabled_node_only().contains(name));
    let url = if builtin && !name.starts_with("node:") {
        format!("node:{name}")
    } else {
        name.to_string()
    };
    let format = ctx
        .userdata::<RefCell<super::ModuleCache>>()
        .and_then(|cache| cache.borrow_mut().hook_formats.remove(name));
    // Only user imports pass through the resolve hook chain. Static imports
    // inside the runtime must not appear as extra calls to application loaders.
    if builtin && format.is_none() {
        return Ok((false, false, None, AnyOf2::A("".into())));
    }
    let format = format.or_else(|| infer_format(name, builtin));
    let result = load_hooks(ctx, &hooks, &url, attr, false, format)?;
    let format = result.get_optional::<_, String>("format")?;
    let short = format.as_deref() != Some("builtin")
        && result
            .get::<_, Option<rquickjs::Value>>("source")?
            .is_some();
    let source = if short {
        result.get::<_, Source>("source")?
    } else {
        AnyOf2::A(String::new())
    };
    Ok((short, !short, format, source))
}

pub(super) fn source_text<'js>(ctx: &Ctx<'js>, result: &Object<'js>) -> Result<String> {
    match result.get::<_, Source>("source")? {
        AnyOf2::A(s) => Ok(s),
        AnyOf2::B(buf) => Ok(String::from_utf8_lossy(buf.as_bytes(ctx)?).into_owned()),
    }
}

fn decode_data_url_source(url: &str) -> Option<String> {
    let rest = url.strip_prefix("data:")?;
    let (meta, body) = rest.split_once(',')?;
    let body = body.split('#').next().unwrap_or(body);
    let is_b64 = meta
        .split(';')
        .any(|p| p.trim().eq_ignore_ascii_case("base64"));
    let bytes = if is_b64 {
        lexe_encoding_b64_decode(body)?
    } else {
        percent_decode_bytes(body.as_bytes())
    };
    String::from_utf8(bytes).ok()
}

fn percent_decode_bytes(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' && i + 2 < input.len() {
            let hex = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            };
            if let (Some(hi), Some(lo)) = (hex(input[i + 1]), hex(input[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

fn lexe_encoding_b64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |b: u8| match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let clean: Vec<u8> = s
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    let mut i = 0;
    while i + 1 < clean.len() {
        let a = val(clean[i])?;
        let b = val(clean[i + 1])?;
        out.push((a << 2) | (b >> 4));
        if i + 2 < clean.len() {
            let c = val(clean[i + 2])?;
            out.push((b << 4) | (c >> 2));
            if i + 3 < clean.len() {
                let d = val(clean[i + 3])?;
                out.push((c << 6) | d);
            }
        }
        i += 4;
    }
    Some(out)
}

#[cfg(test)]
fn call_load_hooks<'js>(
    ctx: &Ctx<'js>,
    hooks: &Rc<Vec<Hook<'js>>>,
    url: &str,
) -> Result<Object<'js>> {
    load_hooks(ctx, hooks, url, None, false, None)
}

pub(super) fn load_hooks<'js>(
    ctx: &Ctx<'js>,
    hooks: &[Hook<'js>],
    url: &str,
    attr: Option<&ImportAttributes<'js>>,
    require: bool,
    format: Option<String>,
) -> Result<Object<'js>> {
    let context = super::hooks::context(ctx, require)?;
    context.set("format", format.clone())?;
    if let Some(attr) = attr {
        let attrs: Object = context.get("importAttributes")?;
        if let Some(ty) = attr.get_type()? {
            attrs.set("type", ty)?;
        }
    }
    let fallback = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>, url: String, context: Object<'js>| -> Result<Object<'js>> {
            let result = default_next_load(&ctx, &url)?;
            if let Some(format) = context.get::<_, Option<String>>("format")? {
                result.set("format", format)?;
            }
            Ok(result)
        },
    )?;
    super::hooks::run(ctx, hooks, "load", url, context, fallback)
}

pub fn worker_default_load<'js>(
    ctx: Ctx<'js>,
    url: String,
    format: rquickjs::function::Opt<Option<String>>,
) -> Result<Object<'js>> {
    let format = format.0.flatten().filter(|f| !f.is_empty());
    if format.is_none() {
        if let Some((path, _)) = file_url_to_path_and_query(&url) {
            let ext = crate::package::resolver::file_extname(&path);
            if !matches!(
                ext,
                "" | ".js"
                    | ".cjs"
                    | ".mjs"
                    | ".ts"
                    | ".cts"
                    | ".mts"
                    | ".json"
                    | ".wasm"
                    | ".node"
            ) && std::path::Path::new(&path).is_file()
            {
                let err = Exception::from_message(
                    ctx.clone(),
                    &format!("Unknown file extension \"{ext}\" for {path}"),
                )?;
                lexe_utils::error::set_code(err.as_object(), "ERR_UNKNOWN_FILE_EXTENSION")?;
                return Err(ctx.throw(err.into_value()));
            }
        }
    }
    let value = default_next_load(&ctx, &url)?;
    if let Some(format) = format {
        value.set("format", format)?;
    }
    Ok(value)
}

fn default_next_load<'js>(ctx: &Ctx<'js>, url: &str) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("url", url)?;
    obj.set("__nextLoad", false)?;

    if url.starts_with("data:") {
        if let Some(src) = decode_data_url_source(url) {
            obj.set(
                "format",
                if url.starts_with("data:application/json") {
                    "json"
                } else {
                    "module"
                },
            )?;
            obj.set("source", src)?;
            obj.set("shortCircuit", true)?;
            return Ok(obj);
        }
    }

    if url.starts_with("node:")
        || ctx
            .userdata::<super::ModuleNames>()
            .is_some_and(|names| names.is_builtin(url))
    {
        obj.set("format", "builtin")?;
        obj.set("source", rquickjs::Null)?;
        return Ok(obj);
    }
    if let Some((fs_path, _)) = file_url_to_path_and_query(url) {
        lexe_utils::permissions::ensure_fs_read(ctx, &fs_path)?;
        if !std::path::Path::new(&fs_path).is_file() {
            let error =
                Exception::from_message(ctx.clone(), &format!("Cannot find module '{fs_path}'"))?;
            lexe_utils::error::set_code(error.as_object(), "ERR_MODULE_NOT_FOUND")?;
            return Err(ctx.throw(error.into_value()));
        }
        if let Ok(source) = std::fs::read_to_string(&fs_path) {
            let format = if fs_path.ends_with(".json") {
                "json"
            } else if fs_path.ends_with(".mts") {
                "module-typescript"
            } else if fs_path.ends_with(".cts") {
                "commonjs-typescript"
            } else if fs_path.ends_with(".ts") {
                let is_cjs = detect_file_format(&fs_path)
                    .map(|f| f.is_cjs())
                    .unwrap_or(false);
                if is_cjs {
                    "commonjs-typescript"
                } else {
                    "module-typescript"
                }
            } else {
                let fmt = detect_file_format(&fs_path).map_err(|e| e.throw(ctx))?;
                let is_cjs = fmt.is_cjs()
                    && (!fmt.allow_esm_loader_fallback()
                        || super::extensions::can_parse_commonjs(ctx, &fs_path, &source)?);
                if !is_cjs && fmt.is_cjs() {
                    super::extensions::warn_typeless(ctx, &fs_path)?;
                }
                if is_cjs {
                    "commonjs"
                } else {
                    "module"
                }
            };
            obj.set("format", format)?;
            obj.set("source", source)?;
            obj.set("shortCircuit", true)?;
            return Ok(obj);
        }
    }

    obj.set("format", "builtin")?;
    obj.set("shortCircuit", false)?;
    Ok(obj)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lexe_test::test_async_with;
    use rquickjs::Function;

    #[tokio::test]
    async fn test_hook_override_import() {
        use lexe_test::ModuleEvaluator;

        test_async_with(|ctx| {
            Box::pin(async move {
                let _ = ctx.store_userdata(RefCell::new(ModuleHookState::default()));

                let hook_code = r#"
                    globalThis.hookCalled = false;
                    globalThis.nextLoadCalled = false;
                    
                    export function load(url, context, nextLoad) {
                        globalThis.hookCalled = true;
                        if (url === "math") {
                            return {
                                format: "module",
                                shortCircuit: true,
                                source: "export function add(a, b) { return a + b + 1; }"
                            };
                        }
                        globalThis.nextLoadCalled = true;
                        return nextLoad(url, context);
                    }
                "#;

                let hook_module = ModuleEvaluator::eval_js(ctx.clone(), "hook", hook_code)
                    .await
                    .unwrap();

                let load_fn: Function = hook_module.get("load").unwrap();
                let hook = Hook {
                    resolve: None,
                    load: Some(load_fn),
                };

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                binding.borrow_mut().hooks.push(hook);

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                let hooks = Rc::new(binding.borrow().hooks.clone());

                let result = call_load_hooks(&ctx, &hooks, "math").unwrap();

                let globals = ctx.globals();
                assert!(globals.get::<_, bool>("hookCalled").unwrap());
                assert!(result.get::<_, bool>("shortCircuit").unwrap());
                assert_eq!(
                    result.get::<_, String>("source").unwrap(),
                    "export function add(a, b) { return a + b + 1; }"
                );

                let result2 = call_load_hooks(&ctx, &hooks, "other").unwrap();
                assert!(globals.get::<_, bool>("nextLoadCalled").unwrap());
                assert!(!result2.get::<_, bool>("shortCircuit").unwrap());
                assert_eq!(result2.get::<_, String>("url").unwrap(), "other");
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_multiple_hooks_chain() {
        use lexe_test::ModuleEvaluator;

        test_async_with(|ctx| {
            Box::pin(async move {
                let _ = ctx.store_userdata(RefCell::new(ModuleHookState::default()));

                let hook1_code = r#"
                    export function load(url, context, nextLoad) {
                        globalThis.hook1Called = true;
                        if (url === "skip") {
                            return nextLoad(url, context);
                        }
                        return nextLoad("modified-" + url, context);
                    }
                "#;

                let hook2_code = r#"
                    export function load(url, context, nextLoad) {
                        globalThis.hook2Called = true;
                        globalThis.finalUrl = url;
                        return {
                            shortCircuit: true,
                            source: "export const value = 42;"
                        };
                    }
                "#;

                let hook1 = ModuleEvaluator::eval_js(ctx.clone(), "hook1", hook1_code)
                    .await
                    .unwrap();
                let hook2 = ModuleEvaluator::eval_js(ctx.clone(), "hook2", hook2_code)
                    .await
                    .unwrap();

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                binding.borrow_mut().hooks.push(Hook {
                    resolve: None,
                    load: Some(hook1.get("load").unwrap()),
                });
                binding.borrow_mut().hooks.push(Hook {
                    resolve: None,
                    load: Some(hook2.get("load").unwrap()),
                });

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                let hooks = Rc::new(binding.borrow().hooks.clone());

                let result = call_load_hooks(&ctx, &hooks, "test").unwrap();

                let globals = ctx.globals();
                assert!(globals.get::<_, bool>("hook1Called").unwrap());
                assert!(globals.get::<_, bool>("hook2Called").unwrap());
                assert_eq!(
                    globals.get::<_, String>("finalUrl").unwrap(),
                    "modified-test"
                );
                assert!(result.get::<_, bool>("shortCircuit").unwrap());
                assert_eq!(
                    result.get::<_, String>("source").unwrap(),
                    "export const value = 42;"
                );
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_hook_without_nextload() {
        use lexe_test::ModuleEvaluator;

        test_async_with(|ctx| {
            Box::pin(async move {
                let _ = ctx.store_userdata(RefCell::new(ModuleHookState::default()));

                let hook_code = r#"
                    export function load(url, context, nextLoad) {
                        return {
                            shortCircuit: true,
                            source: "export const intercepted = true;"
                        };
                    }
                "#;

                let hook_module = ModuleEvaluator::eval_js(ctx.clone(), "hook", hook_code)
                    .await
                    .unwrap();

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                binding.borrow_mut().hooks.push(Hook {
                    resolve: None,
                    load: Some(hook_module.get("load").unwrap()),
                });

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                let hooks = Rc::new(binding.borrow().hooks.clone());

                let result = call_load_hooks(&ctx, &hooks, "any").unwrap();

                assert!(result.get::<_, bool>("shortCircuit").unwrap());
                assert_eq!(
                    result.get::<_, String>("source").unwrap(),
                    "export const intercepted = true;"
                );
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_hook_passthrough_all() {
        use lexe_test::ModuleEvaluator;

        test_async_with(|ctx| {
            Box::pin(async move {
                let _ = ctx.store_userdata(RefCell::new(ModuleHookState::default()));

                let hook_code = r#"
                    export function load(url, context, nextLoad) {
                        globalThis.passedThrough = url;
                        return nextLoad(url, context);
                    }
                "#;

                let hook_module = ModuleEvaluator::eval_js(ctx.clone(), "hook", hook_code)
                    .await
                    .unwrap();

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                binding.borrow_mut().hooks.push(Hook {
                    resolve: None,
                    load: Some(hook_module.get("load").unwrap()),
                });

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                let hooks = Rc::new(binding.borrow().hooks.clone());

                let result = call_load_hooks(&ctx, &hooks, "passthrough").unwrap();

                let globals = ctx.globals();
                assert_eq!(
                    globals.get::<_, String>("passedThrough").unwrap(),
                    "passthrough"
                );
                assert!(!result.get::<_, bool>("shortCircuit").unwrap());
                assert_eq!(result.get::<_, String>("url").unwrap(), "passthrough");
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_hook_conditional_intercept() {
        use lexe_test::ModuleEvaluator;

        test_async_with(|ctx| {
            Box::pin(async move {
                let _ = ctx.store_userdata(RefCell::new(ModuleHookState::default()));

                let hook_code = r#"
                    export function load(url, context, nextLoad) {
                        if (url.startsWith("internal:")) {
                            return {
                                shortCircuit: true,
                                source: "export const internal = true;"
                            };
                        }
                        return nextLoad(url, context);
                    }
                "#;

                let hook_module = ModuleEvaluator::eval_js(ctx.clone(), "hook", hook_code)
                    .await
                    .unwrap();

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                binding.borrow_mut().hooks.push(Hook {
                    resolve: None,
                    load: Some(hook_module.get("load").unwrap()),
                });

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                let hooks = Rc::new(binding.borrow().hooks.clone());

                let result1 = call_load_hooks(&ctx, &hooks, "internal:test").unwrap();
                assert!(result1.get::<_, bool>("shortCircuit").unwrap());
                assert_eq!(
                    result1.get::<_, String>("source").unwrap(),
                    "export const internal = true;"
                );

                let result2 = call_load_hooks(&ctx, &hooks, "external:test").unwrap();
                assert!(!result2.get::<_, bool>("shortCircuit").unwrap());
                assert_eq!(result2.get::<_, String>("url").unwrap(), "external:test");
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_three_hooks_selective_intercept() {
        use lexe_test::ModuleEvaluator;

        test_async_with(|ctx| {
            Box::pin(async move {
                let _ = ctx.store_userdata(RefCell::new(ModuleHookState::default()));

                let hook1_code = r#"
                    export function load(url, context, nextLoad) {
                        globalThis.order = ["hook1"];
                        return nextLoad(url, context);
                    }
                "#;

                let hook2_code = r#"
                    export function load(url, context, nextLoad) {
                        globalThis.order.push("hook2");
                        if (url === "intercept-here") {
                            return {
                                shortCircuit: true,
                                source: "export const from = 'hook2';"
                            };
                        }
                        return nextLoad(url, context);
                    }
                "#;

                let hook3_code = r#"
                    export function load(url, context, nextLoad) {
                        globalThis.order.push("hook3");
                        return {
                            shortCircuit: true,
                            source: "export const from = 'hook3';"
                        };
                    }
                "#;

                let hook1 = ModuleEvaluator::eval_js(ctx.clone(), "hook1", hook1_code)
                    .await
                    .unwrap();
                let hook2 = ModuleEvaluator::eval_js(ctx.clone(), "hook2", hook2_code)
                    .await
                    .unwrap();
                let hook3 = ModuleEvaluator::eval_js(ctx.clone(), "hook3", hook3_code)
                    .await
                    .unwrap();

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                binding.borrow_mut().hooks.push(Hook {
                    resolve: None,
                    load: Some(hook1.get("load").unwrap()),
                });
                binding.borrow_mut().hooks.push(Hook {
                    resolve: None,
                    load: Some(hook2.get("load").unwrap()),
                });
                binding.borrow_mut().hooks.push(Hook {
                    resolve: None,
                    load: Some(hook3.get("load").unwrap()),
                });

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                let hooks = Rc::new(binding.borrow().hooks.clone());

                let result1 = call_load_hooks(&ctx, &hooks, "intercept-here").unwrap();
                let globals = ctx.globals();
                let order: Vec<String> = globals.get("order").unwrap();
                assert_eq!(order, vec!["hook1", "hook2"]);
                assert_eq!(
                    result1.get::<_, String>("source").unwrap(),
                    "export const from = 'hook2';"
                );
                assert!(result1.get::<_, bool>("shortCircuit").unwrap());

                let result2 = call_load_hooks(&ctx, &hooks, "other").unwrap();
                let order2: Vec<String> = globals.get("order").unwrap();
                assert_eq!(order2, vec!["hook1", "hook2", "hook3"]);
                assert_eq!(
                    result2.get::<_, String>("source").unwrap(),
                    "export const from = 'hook3';"
                );
                assert!(result2.get::<_, bool>("shortCircuit").unwrap());
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_hook_url_transformation_chain() {
        use lexe_test::ModuleEvaluator;

        test_async_with(|ctx| {
            Box::pin(async move {
                let _ = ctx.store_userdata(RefCell::new(ModuleHookState::default()));

                let hook1_code = r#"
                    export function load(url, context, nextLoad) {
                        return nextLoad(url.replace("@", "node_modules/"), context);
                    }
                "#;

                let hook2_code = r#"
                    export function load(url, context, nextLoad) {
                        globalThis.transformedUrl = url;
                        return nextLoad(url + "/index.js", context);
                    }
                "#;

                let hook3_code = r#"
                    export function load(url, context, nextLoad) {
                        globalThis.finalUrl = url;
                        return {
                            shortCircuit: true,
                            source: "export default {};"
                        };
                    }
                "#;

                let hook1 = ModuleEvaluator::eval_js(ctx.clone(), "hook1", hook1_code)
                    .await
                    .unwrap();
                let hook2 = ModuleEvaluator::eval_js(ctx.clone(), "hook2", hook2_code)
                    .await
                    .unwrap();
                let hook3 = ModuleEvaluator::eval_js(ctx.clone(), "hook3", hook3_code)
                    .await
                    .unwrap();

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                binding.borrow_mut().hooks.push(Hook {
                    resolve: None,
                    load: Some(hook1.get("load").unwrap()),
                });
                binding.borrow_mut().hooks.push(Hook {
                    resolve: None,
                    load: Some(hook2.get("load").unwrap()),
                });
                binding.borrow_mut().hooks.push(Hook {
                    resolve: None,
                    load: Some(hook3.get("load").unwrap()),
                });

                let binding = ctx.userdata::<RefCell<ModuleHookState>>().unwrap();
                let hooks = Rc::new(binding.borrow().hooks.clone());

                let result = call_load_hooks(&ctx, &hooks, "@pkg/module").unwrap();

                let globals = ctx.globals();
                assert_eq!(
                    globals.get::<_, String>("transformedUrl").unwrap(),
                    "node_modules/pkg/module"
                );
                assert_eq!(
                    globals.get::<_, String>("finalUrl").unwrap(),
                    "node_modules/pkg/module/index.js"
                );
                assert!(result.get::<_, bool>("shortCircuit").unwrap());
                assert_eq!(
                    result.get::<_, String>("source").unwrap(),
                    "export default {};"
                );
            })
        })
        .await;
    }
}
