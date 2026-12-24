// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//! Cross-isolate `MessagePort` endpoint hub and structured-clone codecs.

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex, OnceLock,
};

use lexe_utils::clone_wire::{
    deserialize, register_native_codec, register_native_transfer_codec, serialize,
    CloneWirePayload, NativeCloneCodec, NativeTransferCodec,
};
use lexe_utils::event_loop::{self, wait_until_io_unref, EventLoopRef};
use rquickjs::{
    function::Opt, prelude::This, qjs, Array, Ctx, Exception, Function, Object, Result, Symbol,
    Value,
};
use tokio::sync::mpsc::{channel, Sender};

struct PortEndpoint {
    peer: Option<u64>,
    owner: Option<usize>,
    generation: u64,
    pending: VecDeque<CloneWirePayload>,
    // The queue owns payloads. Notifications only wake an event consumer,
    // so a synchronous receive or a transfer can still claim queued data.
    wake: Option<Sender<()>>,
}

static NEXT_PORT_ID: AtomicU64 = AtomicU64::new(1);
static PORT_HUB: OnceLock<Mutex<HashMap<u64, PortEndpoint>>> = OnceLock::new();

fn hub() -> &'static Mutex<HashMap<u64, PortEndpoint>> {
    PORT_HUB.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone)]
pub struct TransferredPortHandle {
    pub port_id: u64,
}

fn port_owner(ctx: &Ctx<'_>) -> usize {
    let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    let owner = event_loop::rt_key_from_ptr(rt.cast());
    event_loop::register_runtime_cleanup(owner, close_owned_ports);
    owner
}

fn close_owned_ports(rt: *mut std::ffi::c_void) {
    let owner = event_loop::rt_key_from_ptr(rt);
    let mut map = hub().lock().unwrap();
    let ids: Vec<_> = map
        .iter()
        .filter(|(_, ep)| ep.owner == Some(owner))
        .map(|(&id, _)| id)
        .collect();
    for id in ids {
        close_endpoint(&mut map, id);
    }
}

pub fn create_pair(ctx: Ctx<'_>) -> Result<Array<'_>> {
    let id1 = NEXT_PORT_ID.fetch_add(2, Ordering::Relaxed);
    let id2 = id1 + 1;
    let owner = port_owner(&ctx);
    {
        let mut map = hub().lock().unwrap();
        for (id, peer) in [(id1, id2), (id2, id1)] {
            map.insert(
                id,
                PortEndpoint {
                    peer: Some(peer),
                    owner: Some(owner),
                    generation: 0,
                    pending: VecDeque::new(),
                    wake: None,
                },
            );
        }
    }
    let arr = Array::new(ctx)?;
    arr.set(0, id1 as f64)?;
    arr.set(1, id2 as f64)?;
    Ok(arr)
}

fn close_endpoint(map: &mut HashMap<u64, PortEndpoint>, id: u64) {
    if let Some(peer) = map
        .remove(&id)
        .and_then(|ep| ep.peer)
        .and_then(|peer| map.get_mut(&peer))
    {
        peer.peer = None;
        if let Some(tx) = &peer.wake {
            let _ = tx.try_send(());
        }
    }
}

pub fn close_port(port_id: u64) {
    close_endpoint(&mut hub().lock().unwrap(), port_id);
}

fn detach_sink(port_id: u64) {
    if let Some(ep) = hub().lock().unwrap().get_mut(&port_id) {
        ep.generation += 1;
        ep.wake = None;
    }
}

pub fn detach_sink_js(id_f: f64) {
    detach_sink(id_f as u64);
}

pub fn send_to_peer_js<'js>(
    ctx: Ctx<'js>,
    id_f: f64,
    data: Value<'js>,
    transfer: Opt<Value<'js>>,
) -> Result<()> {
    send_to_peer(ctx, id_f as u64, data, transfer)
}

pub fn send_to_peer<'js>(
    ctx: Ctx<'js>,
    port_id: u64,
    data: Value<'js>,
    transfer: Opt<Value<'js>>,
) -> Result<()> {
    let transfer_obj = match transfer.0 {
        Some(v) if !v.is_undefined() && !v.is_null() => Opt(v.into_object()),
        _ => Opt(None),
    };
    let payload = serialize(&ctx, data, transfer_obj)?;
    let mut map = hub().lock().unwrap();
    let Some(peer) = map.get(&port_id).and_then(|e| e.peer) else {
        return Ok(());
    };
    let Some(target) = map.get_mut(&peer) else {
        return Ok(());
    };
    target.pending.push_back(payload);
    if let Some(tx) = &target.wake {
        let _ = tx.try_send(());
    }
    Ok(())
}

pub fn receive_message(ctx: Ctx<'_>, id: f64) -> Result<Value<'_>> {
    let wire = hub()
        .lock()
        .unwrap()
        .get_mut(&(id as u64))
        .and_then(|ep| ep.pending.pop_front());
    let Some(wire) = wire else {
        return Ok(Value::new_undefined(ctx));
    };
    let result = Object::new(ctx.clone())?;
    result.set("message", deserialize(&ctx, &wire)?)?;
    Ok(result.into_value())
}

pub fn attach_port_js<'js>(ctx: Ctx<'js>, id: f64, on_message: Function<'js>) -> Result<()> {
    let port_id = id as u64;
    let (tx, mut rx) = channel::<()>(1);
    let generation = {
        let mut map = hub().lock().unwrap();
        let Some(ep) = map.get_mut(&port_id) else {
            return Ok(());
        };
        if ep.wake.is_some() {
            return Ok(());
        }
        if !ep.pending.is_empty() || ep.peer.is_none() {
            let _ = tx.try_send(());
        }
        ep.generation += 1;
        ep.wake = Some(tx);
        ep.generation
    };

    let rt_ptr = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    let loop_ref = EventLoopRef::new_unreferenced(event_loop::rt_key_from_ptr(rt_ptr.cast()));
    let ctx_clone = ctx.clone();
    ctx.spawn(async move {
        loop {
            tokio::select! {
                biased;
                wake = rx.recv() => if wake.is_none() { break },
                _ = wait_until_io_unref(loop_ref.clone()) => break,
            }
            // Never hold the hub lock during deserialization or a JS callback.
            // Either can detach the endpoint and attach it to another isolate.
            loop {
                let wire = {
                    let mut map = hub().lock().unwrap();
                    let Some(ep) = map.get_mut(&port_id) else {
                        return;
                    };
                    if ep.generation != generation {
                        return;
                    }
                    match ep.pending.pop_front() {
                        None if ep.peer.is_some() => break,
                        item => item,
                    }
                };
                let Some(wire) = wire else {
                    let _ = on_message.call::<_, ()>((rquickjs::Undefined, true));
                    return;
                };
                if let Ok(val) = deserialize(&ctx_clone, &wire) {
                    let _ = on_message.call::<_, ()>((val, false));
                }
            }
        }
        if let Some(ep) = hub().lock().unwrap().get_mut(&port_id) {
            if ep.generation == generation {
                ep.wake = None;
            }
        }
    });
    Ok(())
}

fn port_id_symbol<'js>(ctx: &Ctx<'js>) -> Result<Symbol<'js>> {
    Symbol::new_global(ctx.clone(), "lexe.internal.messagePortId")
}

fn port_transfer_symbol<'js>(ctx: &Ctx<'js>) -> Result<Symbol<'js>> {
    Symbol::new_global(ctx.clone(), "lexe.internal.messagePortTransfer")
}

fn build_port_in_ctx<'js>(ctx: &Ctx<'js>, port_id: u64) -> Result<Value<'js>> {
    if !ctx.globals().contains_key("__lexePortRebuildFromId")? {
        let _: Value = ctx.eval("require('node:worker_threads')")?;
    }
    let owner = port_owner(ctx);
    if let Some(port) = hub().lock().unwrap().get_mut(&port_id) {
        port.owner = Some(owner);
    }
    let factory: Function<'js> = ctx.globals().get("__lexePortRebuildFromId")?;
    factory.call((port_id as f64,))
}

fn extract_port_handle<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    for_wire: bool,
) -> Result<Option<Arc<dyn Any + Send + Sync>>> {
    let Some(obj) = value.as_object() else {
        return Ok(None);
    };
    let sym = port_id_symbol(ctx)?;
    let Ok(Some(id_f)) = obj.get::<_, Option<f64>>(sym) else {
        return Ok(None);
    };
    let port_id = id_f as u64;
    if !for_wire {
        return Ok(Some(Arc::new(TransferredPortHandle { port_id })));
    }
    // Detach the port in this isolate so the transferred port owns the endpoint.
    let transfer_sym = port_transfer_symbol(ctx)?;
    if let Ok(Some(detach_fn)) = obj.get::<_, Option<Function>>(transfer_sym) {
        let _: Value = detach_fn.call((This(obj.clone()),))?;
    }
    detach_sink(port_id);
    if let Some(port) = hub().lock().unwrap().get_mut(&port_id) {
        port.owner = None;
    }
    Ok(Some(Arc::new(TransferredPortHandle { port_id })))
}

fn rebuild_port_value<'js>(
    ctx: &Ctx<'js>,
    handle: &Arc<dyn Any + Send + Sync>,
) -> Result<Option<Value<'js>>> {
    let Some(port) = handle.downcast_ref::<TransferredPortHandle>() else {
        return Ok(None);
    };
    Ok(Some(build_port_in_ctx(ctx, port.port_id)?))
}

fn transfer_port<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<Option<Value<'js>>> {
    let Some(obj) = value.as_object() else {
        return Ok(None);
    };
    let sym = port_id_symbol(ctx)?;
    let Ok(Some(id_f)) = obj.get::<_, Option<f64>>(sym) else {
        return Ok(None);
    };
    let port_id = id_f as u64;
    let transfer_sym = port_transfer_symbol(ctx)?;
    let detach_fn: Function = obj
        .get(transfer_sym)
        .map_err(|_| Exception::throw_type(ctx, "MessagePort has already been detached"))?;
    let already_detached: bool = detach_fn.call((This(obj.clone()),))?;
    if already_detached {
        let dom_ctor: rquickjs::function::Constructor = ctx.globals().get("DOMException")?;
        let err: Object =
            dom_ctor.construct(("MessagePort has already been detached", "DataCloneError"))?;
        return Err(ctx.throw(err.into_value()));
    }
    detach_sink(port_id);
    Ok(Some(build_port_in_ctx(ctx, port_id)?))
}

pub fn register_codecs() {
    register_native_codec(NativeCloneCodec {
        name: "MessagePort",
        transfer_only: true,
        try_extract: extract_port_handle,
        try_rebuild: rebuild_port_value,
    });
    register_native_transfer_codec(NativeTransferCodec {
        commit: None,
        name: "MessagePort",
        try_transfer: transfer_port,
    });
}
