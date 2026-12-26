// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::future::Future;
use std::pin::Pin;
use std::sync::OnceLock;

use lexe_utils::primordials::{BasePrimordials, Primordial};
use rquickjs::{atom::PredefinedAtom, CatchResultExt, CaughtError, Ctx, Object, Result};
use tokio::sync::oneshot::{self, Receiver};
use tracing::trace;

#[allow(clippy::type_complexity)]
static ERROR_HANDLER: OnceLock<Box<dyn for<'js> Fn(&Ctx<'js>, CaughtError<'js>) + Sync + Send>> =
    OnceLock::new();

pub trait CtxExtension<'js> {
    /// Despite naming, this will not necessarily exit the parent process.
    /// It depends on the handler set by `set_spawn_error_handler`.
    fn spawn_exit<F, R>(&self, future: F) -> Result<Receiver<R>>
    where
        F: Future<Output = Result<R>> + 'js,
        R: 'js;

    fn spawn_exit_simple<F>(&self, future: F)
    where
        F: Future<Output = Result<()>> + 'js;
}

impl<'js> CtxExtension<'js> for Ctx<'js> {
    fn spawn_exit<F, R>(&self, future: F) -> Result<Receiver<R>>
    where
        F: Future<Output = Result<R>> + 'js,
        R: 'js,
    {
        let stack = capture_spawn_stack(self)?;
        let (join_channel_tx, join_channel_rx) = oneshot::channel();
        let boxed: Pin<Box<dyn Future<Output = Result<()>> + 'js>> = Box::pin(async move {
            let res = future.await?;
            // result here doesn't matter if receiver has dropped
            let _ = join_channel_tx.send(res);
            Ok(())
        });
        spawn_exit_boxed(self, boxed, stack);
        Ok(join_channel_rx)
    }

    /// Same as above but fire & forget and without a forced stack trace collection
    fn spawn_exit_simple<F>(&self, future: F)
    where
        F: Future<Output = Result<()>> + 'js,
    {
        spawn_exit_boxed(self, Box::pin(future), None);
    }
}

#[inline(never)]
fn capture_spawn_stack(ctx: &Ctx<'_>) -> Result<Option<String>> {
    let primordials = BasePrimordials::get(ctx)?;
    let type_error: Object = primordials.constructor_type_error.construct(())?;
    Ok(type_error.get(PredefinedAtom::Stack).ok())
}

#[inline(never)]
fn spawn_exit_boxed<'js>(
    ctx: &Ctx<'js>,
    future: Pin<Box<dyn Future<Output = Result<()>> + 'js>>,
    stack: Option<String>,
) {
    let ctx_clone = ctx.clone();
    let stop = ctx
        .userdata::<lexe_utils::event_loop::WorkerTasks>()
        .map(|s| s.subscribe());
    let task = async move {
        if let Err(err) = future.await.catch(&ctx_clone) {
            handle_spawn_error(&ctx_clone, err, stack);
        }
    };
    if let Some(mut stop) = stop {
        ctx.spawn(async move {
            tokio::select! {
                biased;
                _ = stop.wait_for(|quitting| *quitting) => {},
                _ = task => {},
            }
        });
    } else {
        ctx.spawn(task);
    }
}

/// Deliver an exception from a synchronous callback in a long-running I/O
/// task without stopping unrelated operations owned by the same task.
pub fn report_callback_error<'js>(ctx: &Ctx<'js>, err: CaughtError<'js>) {
    handle_spawn_error(ctx, err, None);
}

fn handle_spawn_error<'js>(ctx: &Ctx<'js>, err: CaughtError<'js>, stack: Option<String>) {
    let error_handler = if let Some(handler) = ERROR_HANDLER.get() {
        handler
    } else {
        trace!("Future error: {:?}", err);
        return;
    };
    if let CaughtError::Exception(err) = err {
        if err.stack().is_none() {
            if let Some(stack) = stack {
                err.set(PredefinedAtom::Stack, stack).unwrap();
            }
        }
        error_handler(ctx, CaughtError::Exception(err));
    } else {
        error_handler(ctx, err);
    }
}

pub fn set_spawn_error_handler<F>(handler: F)
where
    F: for<'js> Fn(&Ctx<'js>, CaughtError<'js>) + Sync + Send + 'static,
{
    _ = ERROR_HANDLER.set(Box::new(handler));
}
