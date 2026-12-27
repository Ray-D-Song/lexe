// SPDX-License-Identifier: Apache-2.0
//! WebAssembly ES modules. Compile during loading, link JS dependencies
//! through ordinary ESM imports, and run the start function at evaluation.
use std::{collections::HashSet, fmt::Write};

use crate::{
    module::{ExternKind, WasmModule},
    realm::{realm, realm_data},
};
use rquickjs::{prelude::This, Class, Ctx, Error, Function, Module, Object, Result, Value};

fn quoted(ctx: &Ctx<'_>, name: &str) -> Result<String> {
    ctx.json_stringify(name)?.ok_or(Error::Unknown)?.to_string()
}

fn instantiate<'js>(
    ctx: Ctx<'js>,
    module: Class<'js, WasmModule>,
    imports: Object<'js>,
) -> Result<Object<'js>> {
    let realm = realm(&ctx)?;
    let instance =
        crate::instance::instantiate_module(&ctx, &realm, &module.borrow(), Some(imports))?;
    Ok(instance.exports)
}

fn compile_source<'js>(ctx: &Ctx<'js>, url: &str, path: &str) -> Result<Class<'js, WasmModule>> {
    lexe_utils::permissions::ensure_fs_read(ctx, path)?;
    let state = realm_data(ctx)?;
    if !state.contains_key("wasmEsmSources")? {
        let cache = Object::new(ctx.clone())?;
        cache.set_prototype(None)?;
        state.set("wasmEsmSources", cache)?;
        if let Some(process) = ctx.globals().get::<_, Option<Object>>("process")? {
            if let Some(warn) = process.get::<_, Option<Function>>("emitWarning")? {
                warn.call::<_,()>((This(process),"Importing WebAssembly modules is an experimental feature and might change at any time","ExperimentalWarning"))?;
            }
        }
    }
    let cache: Object = state.get("wasmEsmSources")?;
    if let Some(old) = cache.get::<_, Option<Class<WasmModule>>>(url)? {
        Ok(old)
    } else {
        let wasm = crate::module::compile_bytes(ctx, &realm(ctx)?.state, std::fs::read(path)?)?;
        let object = Class::instance(ctx.clone(), wasm)?;
        cache.set(url, object.clone())?;
        Ok(object)
    }
}

pub fn source<'js>(ctx: &Ctx<'js>, url: &str, path: &str) -> Result<Value<'js>> {
    Ok(compile_source(ctx, url, path)?.into_value())
}

pub fn declare<'js>(ctx: &Ctx<'js>, name: &str, url: &str, path: &str) -> Result<Module<'js>> {
    let compiled = compile_source(ctx, url, path)?;
    let metadata = compiled.borrow().metadata.clone();
    let mut source = String::new();
    let mut seen = HashSet::new();
    let mut imports = String::from("{__proto__: null");
    for item in &metadata.imports {
        let id = seen.len();
        if !seen.insert(&item.module) {
            continue;
        }
        // Neither module specifiers nor external names are identifiers.
        // Encode each as a JS string, even for a single export.
        let specifier = quoted(ctx, &item.module)?;
        writeln!(source, "import * as ns{id} from {specifier};").unwrap();
        write!(imports, ",[{specifier}]:ns{id}").unwrap();
    }
    imports.push('}');
    writeln!(
        source,
        "const e=import.meta.instantiate(import.meta.module,{imports});"
    )
    .unwrap();
    for (i, export) in metadata.exports.iter().enumerate() {
        let key = quoted(ctx, &export.name)?;
        let read = if export.kind == ExternKind::Global {
            ".value"
        } else {
            ""
        };
        writeln!(
            source,
            "const v{i}=e[{key}]{read};export {{v{i} as {key}}};"
        )
        .unwrap();
    }
    let module = Module::declare(ctx.clone(), name, source)?;
    let meta = module.meta()?;
    meta.set("module", compiled)?;
    meta.set("instantiate", Function::new(ctx.clone(), instantiate)?)?;
    Ok(module)
}

pub fn install_source_prototype(ctx: &Ctx<'_>) -> Result<()> {
    let install: Function = ctx.eval(
        r#"(isModule=>{
        const proto=WebAssembly.Module.prototype;
        const abstract=Object.create(Object.getPrototypeOf(proto),{
            [Symbol.toStringTag]:{configurable:true,get(){
                return isModule(this) ? "WebAssembly.Module" : undefined;
            }}
        });
        Object.setPrototypeOf(proto,abstract);
    })"#,
    )?;
    install.call((Function::new(ctx.clone(), |value: Value| {
        Class::<WasmModule>::from_value(&value).is_ok()
    })?,))
}
