// SPDX-License-Identifier: Apache-2.0

use std::panic::{resume_unwind, AssertUnwindSafe};

use futures_util::FutureExt;
pub use lexe_core::modules::module_builder::ModuleBuilder;
use lexe_core::{
    vm::{Vm, VmOptions},
    CatchResultExt, Ctx,
};

/// Run socket tests with the same JS Duplex, nextTick and module resolver as
/// the CLI. Register the native modules under test before importing node:net.
pub async fn test_with_net<F>(register: impl FnOnce(ModuleBuilder) -> ModuleBuilder, func: F)
where
    F: for<'js> FnOnce(Ctx<'js>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'js>>
        + Send,
{
    let mut options = VmOptions::default();
    options.module_builder = register(options.module_builder);
    let vm = Vm::from_options(options)
        .await
        .expect("initialize network test VM");
    let test = vm.ctx.async_with(async |ctx| {
        ctx.eval::<(), _>("require('node:net')")
            .catch(&ctx)
            .expect("load node:net (run make js first)");
        func(ctx).await
    });
    // Dropping a VM without clearing module state can hide an assertion
    // failure behind a QuickJS abort during GC.
    let result = AssertUnwindSafe(test).catch_unwind().await;
    vm.shutdown().await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}
