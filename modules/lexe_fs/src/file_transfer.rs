//! Move the opened file itself, preserving its cursor and open flags. The wire
//! payload never contains a path to reopen or a JS reference to another isolate.
use std::{
    any::Any,
    sync::{Arc, Mutex, Once},
};

use lexe_utils::clone_wire::{
    register_native_codec, register_native_transfer_codec, throw_data_clone_error,
    NativeCloneCodec, NativeTransferCodec,
};
use rquickjs::{Class, Ctx, Result, Symbol, Value};

use super::FileHandle;

struct TransferredFile(Mutex<Option<FileHandle>>);

pub(super) fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        register_native_codec(NativeCloneCodec {
            name: "FileHandle",
            transfer_only: true,
            try_extract: extract,
            try_rebuild: rebuild,
        });
        register_native_transfer_codec(NativeTransferCodec {
            name: "FileHandle",
            try_transfer: prepare,
            commit: Some(commit),
        });
    });
}

fn ensure_idle<'js>(ctx: &Ctx<'js>, handle: &Class<'js, FileHandle>) -> Result<()> {
    let busy = Symbol::new_global(ctx.clone(), "lexe.internal.fileHandleBusy")?;
    if handle.get::<_, Option<bool>>(busy)?.unwrap_or(false)
        || !handle
            .try_borrow()
            .is_ok_and(|handle| handle.fd().is_ok_and(|fd| fd >= 0))
    {
        return Err(throw_data_clone_error(
            ctx,
            "Cannot transfer a closed or in-use FileHandle",
        ));
    }
    Ok(())
}

fn prepare<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<Option<Value<'js>>> {
    let Ok(handle) = Class::<FileHandle>::from_value(value) else {
        return Ok(None);
    };
    ensure_idle(ctx, &handle)?;
    Ok(Some(
        Class::instance(ctx.clone(), FileHandle::default())?.into_value(),
    ))
}

fn commit<'js>(ctx: &Ctx<'js>, source: &Value<'js>, target: &Value<'js>) -> Result<()> {
    let source = Class::<FileHandle>::from_value(source)?;
    let target = Class::<FileHandle>::from_value(target)?;
    ensure_idle(ctx, &source)?;
    *target.try_borrow_mut()? = std::mem::take(&mut *source.try_borrow_mut()?);
    Ok(())
}

fn extract<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    for_wire: bool,
) -> Result<Option<Arc<dyn Any + Send + Sync>>> {
    let Ok(handle) = Class::<FileHandle>::from_value(value) else {
        return Ok(None);
    };
    // Revalidate after any getters have run and before the first commit.
    ensure_idle(ctx, &handle)?;
    // The first pass only checks the transfer list. The wire pass consumes
    // the temporary clone created in the sender's isolate.
    let file = if for_wire {
        Some(std::mem::take(&mut *handle.try_borrow_mut()?))
    } else {
        None
    };
    Ok(Some(Arc::new(TransferredFile(Mutex::new(file)))))
}

fn rebuild<'js>(ctx: &Ctx<'js>, handle: &Arc<dyn Any + Send + Sync>) -> Result<Option<Value<'js>>> {
    let Some(file) = handle.downcast_ref::<TransferredFile>() else {
        return Ok(None);
    };
    if !Class::<FileHandle>::prototype(ctx)?
        .is_some_and(|p| p.contains_key("createReadStream").unwrap_or(false))
    {
        let _: Value = ctx.eval("require('node:fs/promises')")?;
    }
    let file = file
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .ok_or_else(|| throw_data_clone_error(ctx, "FileHandle has already been transferred"))?;
    Ok(Some(Class::instance(ctx.clone(), file)?.into_value()))
}
