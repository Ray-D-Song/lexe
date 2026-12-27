// SPDX-License-Identifier: Apache-2.0

//! CommonJS namespace construction for import. Discover names before linking
//! the graph, then evaluate the module exactly once through the CJS loader.

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashSet},
    fmt::Write as _,
    fs,
};

use lexe_json::escape::escape_json_string;
use lexe_utils::result::ResultExt;
use rquickjs::{Ctx, Function, Module, Object, Result, Value};

use crate::module::{facade::ModuleFacadeState, ModuleCache, RequireState};

fn lexer<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    let state = ctx.userdata::<RefCell<ModuleCache>>().or_throw(ctx)?;
    if let Some(parse) = state.borrow().cjs_lexer.clone() {
        return Ok(parse);
    }
    let parse = ctx.eval::<Function, _>(concat!(
        "((module)=>{\n",
        include_str!("../../../vendor/cjs-module-lexer/lexer.js"),
        "\nreturn module.exports.parse;})({exports:Object.create(null)})"
    ))?;
    state.borrow_mut().cjs_lexer = Some(parse.clone());
    Ok(parse)
}

fn export_names(ctx: &Ctx<'_>, name: &str, source: &str) -> Result<BTreeSet<String>> {
    let parse = lexer(ctx)?;
    let mut seen = HashSet::new();
    let mut names = BTreeSet::new();
    let mut todo = vec![(name.to_string(), std::borrow::Cow::Borrowed(source))];
    while let Some((file, text)) = todo.pop() {
        if !seen.insert(file.clone()) {
            continue;
        }
        let result = match parse.call::<_, Object>((text.as_ref(), file.as_str())) {
            Ok(result) => result,
            Err(err) if err.is_exception() => {
                // A custom loader may accept syntax that the lexer does not.
                // Its actual parse error belongs to the evaluation phase.
                let _ = ctx.catch();
                continue;
            },
            Err(err) => return Err(err),
        };
        names.extend(result.get::<_, Vec<String>>("exports")?);
        for spec in result.get::<_, Vec<String>>("reexports")? {
            let path = match super::resolver::require_resolve(ctx, &spec, &file, None, false) {
                Ok(path) => path.into_owned(),
                Err(err) => {
                    if err.is_exception() {
                        let _ = ctx.catch();
                    }
                    continue;
                },
            };
            if seen.contains(&path)
                || !lexe_utils::permissions::has("fs.read", Some(&path))
                || path.ends_with(".node")
                || path.ends_with(".json")
                || path.ends_with(".mjs")
            {
                continue;
            }
            if let Ok(src) = fs::read_to_string(&path) {
                todo.push((path, std::borrow::Cow::Owned(src)));
            }
        }
    }
    names.remove("default");
    names.remove("module.exports");
    Ok(names)
}

fn load<'js>(ctx: Ctx<'js>, name: String) -> Result<Value<'js>> {
    let require: Function = ctx.globals().get("require")?;
    let value = require.call::<_, Value>((name.as_str(),))?;
    // ESM captures the completed CJS exports. A subsequent reassignment of
    // require.cache[filename].exports only affects CommonJS consumers.
    let facade = ctx
        .userdata::<RefCell<ModuleFacadeState>>()
        .or_throw(&ctx)?;
    if facade.borrow().cache.contains_key(name.as_str())? {
        let state = ctx.userdata::<RefCell<RequireState>>().or_throw(&ctx)?;
        if let Some(original) = state.borrow().cache.get(name.as_str()).cloned() {
            return Ok(original);
        };
    }
    Ok(value)
}

pub fn declare<'js>(ctx: &Ctx<'js>, name: &str, source: &str) -> Result<Module<'js>> {
    declare_facade(ctx, name, source, Function::new(ctx.clone(), load)?)
}

pub(crate) fn declare_hook<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    file: String,
    source: String,
) -> Result<Module<'js>> {
    use crate::module::{extensions::load_via_extensions, facade::get_or_create_module_record};
    // Defer evaluation to the module body just like on-disk CJS. The source
    // is consumed once and released even if the module stays cached.
    let text = std::rc::Rc::new(RefCell::new(Some(source)));
    let captured = text.clone();
    let load = Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Value<'js>> {
        let record = get_or_create_module_record(&ctx, &file, None)?;
        crate::module::hooks::mark_imported(&record)?;
        let replacement = captured
            .borrow_mut()
            .take()
            .map(|code| (Some("commonjs".into()), code));
        load_via_extensions(ctx, file.as_str().into(), record, replacement)
    })?;
    let text = text.borrow();
    declare_facade(ctx, name, text.as_deref().unwrap_or_default(), load)
}

fn declare_facade<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    source: &str,
    load: Function<'js>,
) -> Result<Module<'js>> {
    let names = export_names(ctx, name, source)?;
    // Export aliases as strings. They need not be identifiers and must never
    // become executable source, even when supplied by an untrusted package.
    let mut code = String::from("const value=import.meta.load(\"");
    escape_json_string(&mut code, name.as_bytes());
    code.push_str("\");export {value as default,value as \"module.exports\"};\n");
    if !names.is_empty() {
        code.push_str("function read(k){try{if(Object.hasOwn(value,k))return value[k]}catch{}}\n");
        for (i, key) in names.into_iter().enumerate() {
            let mut escaped = String::new();
            escape_json_string(&mut escaped, key.as_bytes());
            let _ = writeln!(
                code,
                "const e{i}=read(\"{escaped}\");export {{e{i} as \"{escaped}\"}};"
            );
        }
    }
    let raw = ctx.as_raw().as_ptr();
    unsafe {
        // A TS facade still exposes the two CommonJS interop exports, but
        // a missing type-only binding gets the regular ESM link diagnostic.
        if !crate::module::ts_strip::is_typescript_filename(name) {
            rquickjs::qjs::JS_SetNextModuleScope(raw, 3);
        }
    }
    let result = Module::declare(ctx.clone(), name, code);
    unsafe {
        rquickjs::qjs::JS_SetNextModuleScope(raw, 0);
    }
    let module = result?;
    module.meta()?.set("load", load)?;
    Ok(module)
}
