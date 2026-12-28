// SPDX-License-Identifier: Apache-2.0
//! Synchronous registerHooks dispatch shared by import and require. Asynchronous
//! module.register workers only participate in the import path.

use super::{Hook, ModuleHookState};
use lexe_utils::result::ResultExt;
use rquickjs::{Ctx, Function, Object, Result};
use std::cell::RefCell;

// require() already ran synchronous hooks. Passing its native import
// through the ESM chain again re-enters loaders that use createRequire.
pub(super) fn loading_builtin(ctx: &Ctx<'_>, name: &str) -> bool {
    let Some(names) = ctx.userdata::<super::ModuleNames>() else {
        return false;
    };
    // Prefix-only builtins keep node: in the private require cache.
    // Their embedded bytecode can still be keyed by the bare filename.
    let key = names.resolve_builtin(name).or_else(|| {
        names
            .enabled_node_only()
            .contains(name)
            .then(|| format!("node:{name}"))
    });
    key.is_some_and(|key| {
        ctx.userdata::<RefCell<super::RequireState>>()
            .is_some_and(|s| s.borrow().progress.contains_key(key.as_str()))
    })
}

// Only CommonJS sources supplied by the asynchronous load chain use its
// resolve and load hooks for nested require(). createRequire stays separate.
fn cjs_key<'js>(module: &Object<'js>) -> Option<rquickjs::Symbol<'js>> {
    module
        .ctx()
        .userdata::<RefCell<ModuleHookState>>()?
        .borrow()
        .imported_cjs
        .clone()
}

pub(crate) fn mark_imported(module: &Object<'_>) -> Result<()> {
    if let Some(key) = cjs_key(module) {
        module.prop(key, rquickjs::object::Property::from(true))?;
    }
    Ok(())
}

pub(super) fn from_esm(module: &Object<'_>) -> bool {
    cjs_key(module).is_some_and(|key| module.contains_key(key).unwrap_or(false))
}

pub(super) fn for_require<'js>(ctx: &Ctx<'js>) -> Vec<Hook<'js>> {
    let Some(state) = ctx.userdata::<RefCell<ModuleHookState>>() else {
        return Vec::new();
    };
    let state = state.borrow();
    if state.initializing_builtin {
        return Vec::new();
    }
    state
        .hooks
        .iter()
        .zip(&state.hook_ids)
        .filter(|(_, id)| **id != 0)
        .map(|(h, _)| h.clone())
        .collect()
}

pub(super) fn run<'js>(
    ctx: &Ctx<'js>,
    hooks: &[Hook<'js>],
    kind: &str,
    spec: &str,
    context: Object<'js>,
    fallback: Function<'js>,
) -> Result<Object<'js>> {
    let functions: Vec<_> = hooks
        .iter()
        .filter_map(|h| match kind {
            "load" => h.load.clone(),
            _ => h.resolve.clone(),
        })
        .collect();
    if functions.is_empty() {
        return fallback.call((spec, context));
    }
    let dispatch = {
        let state = ctx.userdata::<RefCell<ModuleHookState>>().or_throw(ctx)?;
        let mut state = state.borrow_mut();
        if state.dispatch.is_none() {
            state.dispatch = Some(ctx.eval(include_str!("hooks.js"))?);
        }
        state.dispatch.clone().unwrap()
    };
    dispatch.call((kind, functions, spec, context, fallback))
}

pub(super) fn context<'js>(ctx: &Ctx<'js>, require: bool) -> Result<Object<'js>> {
    let context = Object::new(ctx.clone())?;
    let mut conditions = vec![
        "node".to_owned(),
        if require { "require" } else { "import" }.to_owned(),
    ];
    #[cfg(feature = "process")]
    {
        if !lexe_process::has_exec_flag("--no-addons")
            && lexe_utils::permissions::has("addon", None)
        {
            conditions.push("node-addons".to_owned())
        }
        if !lexe_process::has_exec_flag("--no-experimental-require-module") {
            conditions.push("module-sync".to_owned())
        }
        lexe_process::visit_exec_options(|flag, value| {
            if let ("--conditions" | "-C", Some(v)) = (flag, value) {
                conditions.push(v.into())
            }
        });
    }
    context.set("conditions", conditions)?;
    context.set("importAttributes", Object::new(ctx.clone())?)?;
    Ok(context)
}
