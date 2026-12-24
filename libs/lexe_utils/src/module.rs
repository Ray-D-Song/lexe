// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use rquickjs::{
    module::{Exports, ModuleDef},
    Ctx, Object, Result, Value,
};

pub struct ModuleInfo<T: ModuleDef> {
    pub name: &'static str,
    pub module: T,
}

pub fn export_default<'js, F>(ctx: &Ctx<'js>, exports: &Exports<'js>, f: F) -> Result<()>
where
    F: FnOnce(&Object<'js>) -> Result<()>,
{
    let default = Object::new(ctx.clone())?;
    f(&default)?;
    export_object(exports, default)
}

/// Export the same object through multiple built-in entry points.
pub fn export_object<'js>(exports: &Exports<'js>, default: Object<'js>) -> Result<()> {
    for name in default.keys::<String>() {
        let name = name?;
        let value: Value = default.get(&name)?;
        exports.export(name, value)?;
    }

    exports.export("default", default)?;

    Ok(())
}
