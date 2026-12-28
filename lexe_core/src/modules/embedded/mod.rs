// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::env;

use rquickjs::{Ctx, Function, Result};

use crate::modules::{CJS_IMPORT_PREFIX, CJS_LOADER_PREFIX};

use self::resolver::embedded_resolve;

pub mod loader;
pub mod resolver;

pub static COMPRESSION_DICT: &[u8] = include_bytes!("../../../../prebuild/compression.dict");

include!(concat!(env!("OUT_DIR"), "/bytecode_cache.rs"));

pub fn init(ctx: &Ctx) -> Result<()> {
    let globals = ctx.globals();

    let embedded_hook = Function::new(ctx.clone(), move |ctx: Ctx, x: String, y: String| {
        let resolved = embedded_resolve(&x, &y)?;
        // The embedded cache uses bare keys even for prefix-only modules.
        // A bare require must still be able to select a user package.
        if !x.starts_with("node:")
            && ctx
                .userdata::<lexe_modules::module::ModuleNames>()
                .is_some_and(|names| names.enabled_node_only().contains(resolved.as_ref()))
        {
            return Err(rquickjs::Error::new_resolving(y, x));
        }
        Ok(resolved.into_owned())
    })?;

    globals.set("__require_hook", embedded_hook)?;

    Ok(())
}
