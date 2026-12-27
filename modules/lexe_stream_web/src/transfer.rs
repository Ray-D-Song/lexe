//! A stream is a transferable, never a copy of the underlying source/sink.
//! Only the relay port crosses the worker wire. No JS reference escapes its VM.
use lexe_utils::clone_wire::{
    deserialize, register_native_codec, register_native_transfer_codec, serialize,
    throw_data_clone_error, CloneWirePayload, NativeCloneCodec, NativeTransferCodec,
};
use rquickjs::{function::Opt, prelude::Func, Array, Class, Ctx, Function, Object, Result, Value};
use std::{
    any::Any,
    sync::{Arc, Once},
};

use crate::{ReadableStream, TransformStream, WritableStream};

#[derive(rquickjs::JsLifetime)]
struct StreamApi<'js>(Object<'js>);

#[derive(Clone, Copy)]
enum Kind {
    Read,
    Write,
    Transform,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Read => "readable",
            Self::Write => "writable",
            Self::Transform => "transform",
        }
    }
}

struct WireStream(Kind, CloneWirePayload);

fn kind<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<Option<Kind>> {
    let (kind, locked) = if let Ok(stream) = Class::<ReadableStream>::from_value(value) {
        (Kind::Read, stream.try_borrow()?.is_readable_stream_locked())
    } else if let Ok(stream) = Class::<WritableStream>::from_value(value) {
        (
            Kind::Write,
            stream.try_borrow()?.is_writable_stream_locked(),
        )
    } else if let Ok(stream) = Class::<TransformStream>::from_value(value) {
        (Kind::Transform, stream.try_borrow()?.endpoints_locked()?)
    } else {
        return Ok(None);
    };
    if locked {
        return Err(throw_data_clone_error(
            ctx,
            "Cannot transfer a locked stream",
        ));
    }
    Ok(Some(kind))
}

fn api<'js>(ctx: &Ctx<'js>, name: &str) -> Result<Function<'js>> {
    let slot = ctx
        .userdata::<StreamApi>()
        .ok_or_else(|| throw_data_clone_error(ctx, "Web Streams unavailable"))?;
    slot.0.get(name)
}

fn prepare<'js>(
    ctx: &Ctx<'js>,
    source: &Value<'js>,
    _for_wire: bool,
) -> Result<Option<Value<'js>>> {
    let Some(kind) = kind(ctx, source)? else {
        return Ok(None);
    };
    api(ctx, "create")?.call((kind.name(),)).map(Some)
}

fn commit<'js>(ctx: &Ctx<'js>, source: &Value<'js>, target: &Value<'js>) -> Result<()> {
    api(ctx, "commit")?.call((source.clone(), target.clone()))
}

fn extract<'js>(
    ctx: &Ctx<'js>,
    source: &Value<'js>,
    wire: bool,
) -> Result<Option<Arc<dyn Any + Send + Sync>>> {
    let Some(kind) = kind(ctx, source)? else {
        return Ok(None);
    };
    if !wire {
        return Ok(Some(Arc::new(kind)));
    }
    let port: Value = api(ctx, "exportPort")?.call((source.clone(),))?;
    let options = Object::new(ctx.clone())?;
    let list = Array::new(ctx.clone())?;
    list.set(0, port.clone())?;
    options.set("transfer", list)?;
    let payload = serialize(ctx, port, Opt(Some(options)))?;
    Ok(Some(Arc::new(WireStream(kind, payload))))
}

fn rebuild<'js>(ctx: &Ctx<'js>, handle: &Arc<dyn Any + Send + Sync>) -> Result<Option<Value<'js>>> {
    let Some(WireStream(kind, payload)) = handle.downcast_ref::<WireStream>() else {
        return Ok(None);
    };
    let port = deserialize(ctx, payload)?;
    api(ctx, "create")?.call((kind.name(), port)).map(Some)
}

fn clone_chunk<'js>(ctx: Ctx<'js>, value: Value<'js>) -> Result<Value<'js>> {
    lexe_utils::clone::structured_clone(&ctx, value, Opt(None))
}

pub(super) fn init<'js>(ctx: &Ctx<'js>, constructors: &Object<'js>) -> Result<()> {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        register_native_codec(NativeCloneCodec {
            name: "WebStream",
            transfer_only: true,
            try_extract: extract,
            try_rebuild: rebuild,
        });
        register_native_transfer_codec(NativeTransferCodec {
            name: "WebStream",
            try_transfer: prepare,
            commit: Some(commit),
        });
    });
    let setup: Function = ctx.eval(include_str!("transfer.js"))?;
    let api = setup.call((
        constructors.clone(),
        Func::from(TransformStream::from_endpoints),
        Func::from(clone_chunk),
        Func::from(crate::observer::closed),
        Func::from(crate::observer::controller),
    ))?;
    let _ = ctx.store_userdata(StreamApi(api));
    Ok(())
}
