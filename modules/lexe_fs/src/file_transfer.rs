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
use rquickjs::{Class, Ctx, Exception, Function, Result, Symbol, Value};

use super::FileHandle;

struct TransferredFile(Mutex<Option<FileHandle>>);

#[derive(rquickjs::JsLifetime)]
struct TransferHook<'js>(Function<'js>);

#[derive(rquickjs::JsLifetime)]
pub(super) struct FileTracker<'js>(pub(super) Function<'js>);

fn track<'js>(
    ctx: &Ctx<'js>,
    source: Option<&Class<'js, FileHandle>>,
    target: Option<&Class<'js, FileHandle>>,
    fd: i32,
) -> Result<()> {
    if let Some(track) = ctx.userdata::<FileTracker>().map(|t| t.0.clone()) {
        track.call::<_, ()>((source.cloned(), target.cloned(), fd))?;
    }
    Ok(())
}

pub(super) fn wrap<'js>(ctx: &Ctx<'js>, file: FileHandle) -> Result<Class<'js, FileHandle>> {
    let fd = file.fd()?;
    let handle = Class::instance(ctx.clone(), file)?;
    track(ctx, None, Some(&handle), fd)?;
    Ok(handle)
}

/// Only the built-in operation can convey a real descriptor. In particular,
/// never import a module or call a constructor named in JS transfer metadata.
#[rquickjs::class]
#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
struct RejectedFile {
    message: String,
}

struct RejectedSpec(String);

pub(super) fn install<'js>(ctx: &Ctx<'js>) -> Result<()> {
    if ctx.userdata::<TransferHook>().is_some() {
        return Ok(());
    }
    let install: Function = ctx.eval(r#"(prototype => {
        const key = Symbol("messaging_transfer_symbol");
        const { apply } = Reflect;
        function transfer() {
            return { data: this, deserializeInfo: "internal/fs/promises:FileHandle" };
        }
        Object.defineProperty(prototype, key, { value: transfer, writable: true, configurable: true });
        return file => {
            const fn = file[key];
            if (fn !== transfer) return String(apply(fn, file, [])?.deserializeInfo);
        };
    })"#)?;
    let hook: Function = install.call((Class::<FileHandle>::prototype(ctx)?,))?;
    let _ = ctx.store_userdata(TransferHook(hook));
    Ok(())
}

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
            "Cannot transfer FileHandle while in use",
        ));
    }
    Ok(())
}

fn prepare<'js>(ctx: &Ctx<'js>, value: &Value<'js>, for_wire: bool) -> Result<Option<Value<'js>>> {
    let Ok(handle) = Class::<FileHandle>::from_value(value) else {
        return Ok(None);
    };
    ensure_idle(ctx, &handle)?;
    let hook = ctx.userdata::<TransferHook>().map(|hook| hook.0.clone());
    if let Some(hook) = hook {
        if let Some(spec) = hook.call::<_, Option<String>>((value.clone(),))? {
            let module = spec.rsplit_once(':').map_or(spec.as_str(), |(id, _)| id);
            let message = if module.starts_with('.') || module.contains(['/', '\\']) {
                format!("Missing internal module '{module}'")
            } else {
                format!("Unknown deserialize spec {spec}")
            };
            if !for_wire {
                return Err(Exception::throw_message(ctx, &message));
            }
            return Ok(Some(
                Class::instance(ctx.clone(), RejectedFile { message })?.into_value(),
            ));
        }
    }
    Ok(Some(
        Class::instance(ctx.clone(), FileHandle::default())?.into_value(),
    ))
}

fn commit<'js>(ctx: &Ctx<'js>, source: &Value<'js>, target: &Value<'js>) -> Result<()> {
    if Class::<RejectedFile>::from_value(target).is_ok() {
        return Ok(());
    }
    let source = Class::<FileHandle>::from_value(source)?;
    let target = Class::<FileHandle>::from_value(target)?;
    ensure_idle(ctx, &source)?;
    let fd = source.try_borrow()?.fd()?;
    track(ctx, Some(&source), Some(&target), fd)?;
    *target.try_borrow_mut()? = std::mem::take(&mut *source.try_borrow_mut()?);
    Ok(())
}

fn extract<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    for_wire: bool,
) -> Result<Option<Arc<dyn Any + Send + Sync>>> {
    if for_wire {
        if let Ok(rejected) = Class::<RejectedFile>::from_value(value) {
            return Ok(Some(Arc::new(RejectedSpec(
                rejected.try_borrow()?.message.clone(),
            ))));
        }
    }
    let Ok(handle) = Class::<FileHandle>::from_value(value) else {
        return Ok(None);
    };
    // Revalidate after any getters have run and before the first commit.
    ensure_idle(ctx, &handle)?;
    // The first pass only checks the transfer list. The wire pass consumes
    // the temporary clone created in the sender's isolate.
    let file = if for_wire {
        track(ctx, Some(&handle), None, -1)?;
        Some(std::mem::take(&mut *handle.try_borrow_mut()?))
    } else {
        None
    };
    Ok(Some(Arc::new(TransferredFile(Mutex::new(file)))))
}

fn rebuild<'js>(ctx: &Ctx<'js>, handle: &Arc<dyn Any + Send + Sync>) -> Result<Option<Value<'js>>> {
    if let Some(rejected) = handle.downcast_ref::<RejectedSpec>() {
        return Err(Exception::throw_message(ctx, &rejected.0));
    }
    let Some(file) = handle.downcast_ref::<TransferredFile>() else {
        return Ok(None);
    };
    // A vm.Context shares runtime userdata with its host but has no fs
    // bootstrap. Do not construct a host FileHandle in a sandbox, even if
    // the sandbox exposes a require function. The undelivered wire owns it.
    if ctx
        .userdata::<TransferHook>()
        .is_some_and(|hook| hook.0.ctx().as_raw() != ctx.as_raw())
    {
        return Err(crate::fd_sync::throw_with_code(
            ctx,
            "ERR_MESSAGE_TARGET_CONTEXT_UNAVAILABLE",
            "Error",
            "A message could not be deserialized because the target context is unavailable",
        ));
    }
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
    Ok(Some(wrap(ctx, file)?.into_value()))
}
