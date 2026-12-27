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
    throw_data_clone_error, CloneWirePayload, NativeCloneCodec, NativeTransferCodec,
};
use lexe_utils::event_loop::{self, wait_until_io_unref, EventLoopRef};
use lexe_utils::primordials::{BasePrimordials, Primordial};
use rquickjs::{function::Opt, prelude::This, qjs, Array, Ctx, Function, Object, Result, Value};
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
    source: Opt<Value<'js>>,
) -> Result<()> {
    let port_id = id_f as u64;
    let mut transfers_target = None;
    let ports = Array::new(ctx.clone())?;
    let transfer_obj = if let Some(options) = transfer.0.and_then(Value::into_object) {
        // Materialize a user iterable only once. Never call JS with the hub
        // locked, and do not detach anything while checking the endpoints.
        let list: Value = options.get("transfer")?;
        let from = BasePrimordials::get(&ctx)?.function_array_from.clone();
        let items: Array = from.call((list,))?;
        let peer = hub().lock().unwrap().get(&port_id).and_then(|ep| ep.peer);
        for item in items.iter::<Value>() {
            let item = item?;
            if source.0.as_ref() == Some(&item) {
                return Err(throw_data_clone_error(
                    &ctx,
                    "Transfer list contains source port",
                ));
            }
            if let Some((id, _)) = port_info(&ctx, &item)? {
                if Some(id) == peer {
                    transfers_target = peer;
                }
                ports.set(ports.len(), item)?;
            }
        }
        let opts = Object::new(ctx.clone())?;
        opts.set("transfer", items)?;
        Opt(Some(opts))
    } else {
        Opt(None)
    };
    // Serialize data and the transferred ports in the same graph. A port
    // reachable through both places must have exactly one receiving wrapper.
    let event = Array::new(ctx.clone())?;
    event.set(0, data)?;
    event.set(1, ports)?;
    let payload = serialize(&ctx, event.into_value(), transfer_obj)?;
    if let Some(target) = transfers_target {
        close_port(target);
        let process: Object = ctx.globals().get("process")?;
        let emit: Function = process.get("emitWarning")?;
        return emit.call((
            This(process),
            "The target port was posted to itself, and the communication channel was lost",
        ));
    }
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
    let event = deserialize(&ctx, &wire)?
        .into_array()
        .ok_or_else(|| throw_data_clone_error(&ctx, "Invalid message envelope"))?;
    result.set("message", event.get::<Value>(0)?)?;
    Ok(result.into_value())
}

pub fn attach_port_js<'js>(
    ctx: Ctx<'js>,
    id: f64,
    on_message: Function<'js>,
    close_only: Opt<bool>,
) -> Result<()> {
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
            // Deliver only the messages ready at the start of this turn.
            // A listener posting to its own peer must not starve timers.
            // Senders queue another wake when adding messages during delivery.
            let ready = {
                let map = hub().lock().unwrap();
                let Some(ep) = map.get(&port_id) else { return };
                ep.pending.len() + usize::from(ep.peer.is_none())
            };
            // Never hold the hub lock during deserialization or a JS callback.
            // Either can detach the endpoint and attach it to another isolate.
            if close_only.0.unwrap_or(false) {
                let closed = hub()
                    .lock()
                    .unwrap()
                    .get(&port_id)
                    .is_some_and(|ep| ep.generation == generation && ep.peer.is_none());
                if closed {
                    let _ = on_message.call::<_, ()>((rquickjs::Undefined, true));
                    return;
                }
                continue;
            }
            for index in 0..ready {
                if loop_ref.is_stopping() {
                    return;
                }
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
                let remaining = ready - index - 1;
                match deserialize(&ctx_clone, &wire) {
                    Ok(event) => {
                        if let Some(event) = event.as_array() {
                            if let (Ok(data), Ok(ports)) =
                                (event.get::<Value>(0), event.get::<Value>(1))
                            {
                                let _ = on_message
                                    .call::<_, ()>((data, false, ports, remaining, false));
                            }
                        }
                    },
                    Err(_) => {
                        let error = ctx_clone.catch();
                        let _ = on_message.call::<_, ()>((
                            error,
                            false,
                            rquickjs::Undefined,
                            remaining,
                            true,
                        ));
                    },
                }
                // The listener may unref until a promise continuation starts
                // the next operation. Checkpoint before deciding the sink is idle.
                while !loop_ref.is_stopping() && ctx_clone.execute_pending_job() {}
            }
            if !rx.is_empty() {
                tokio::task::yield_now().await;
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

#[derive(rquickjs::JsLifetime)]
struct PortCodec<'js> {
    lookup: Function<'js>,
    rebuild: Function<'js>,
}

// The ESM loader may already be borrowing another entry in the runtime's
// userdata map when worker_threads is first evaluated. Reserve a slot during
// bootstrap, then populate it without borrowing that map mutably.
#[derive(rquickjs::JsLifetime)]
pub(crate) struct PortSlot<'js>(std::cell::RefCell<Option<PortCodec<'js>>>);

impl<'js> Primordial<'js> for PortSlot<'js> {
    fn new(_: &Ctx<'js>) -> Result<Self> {
        Ok(Self(Default::default()))
    }
}

pub fn install_codec<'js>(
    ctx: Ctx<'js>,
    lookup: Function<'js>,
    rebuild: Function<'js>,
) -> Result<Function<'js>> {
    lexe_events::MessageEvent::register_port_brand(|ctx, value| {
        Ok(port_info(ctx, value)?.is_some())
    });
    PortSlot::get(&ctx)?
        .0
        .borrow_mut()
        .get_or_insert(PortCodec { lookup, rebuild });
    Function::new(ctx, init_port_resource)
}

// Keep the async identity on the JS wrapper. The global hub can outlive
// this context or transfer ownership to a completely different runtime.
fn init_port_resource<'js>(ctx: Ctx<'js>, port: Object<'js>) -> Result<Function<'js>> {
    let resource = lexe_async_hooks::NativeAsyncResource::new(&ctx, port, "MESSAGEPORT")?;
    Function::new(
        ctx,
        move |ctx: Ctx<'js>, port: Object<'js>, callback: Opt<Function<'js>>| -> Result<()> {
            if let Some(callback) = callback.0 {
                let _scope = resource.enter(&ctx, port)?;
                callback.call(())
            } else {
                resource.destroy(&ctx);
                Ok(())
            }
        },
    )
}

fn port_info<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<Option<(u64, Function<'js>)>> {
    let lookup = ctx
        .userdata::<PortSlot>()
        .and_then(|slot| slot.0.borrow().as_ref().map(|codec| codec.lookup.clone()));
    let Some(lookup) = lookup else {
        return Ok(None);
    };
    let Some(info) = lookup.call::<_, Option<Object>>((value.clone(),))? else {
        return Ok(None);
    };
    Ok(Some((
        info.get::<_, f64>("id")? as u64,
        info.get("detach")?,
    )))
}

fn build_port_in_ctx<'js>(ctx: &Ctx<'js>, port_id: u64) -> Result<Value<'js>> {
    let factory = || {
        ctx.userdata::<PortSlot>()
            .and_then(|slot| slot.0.borrow().as_ref().map(|codec| codec.rebuild.clone()))
    };
    let factory = match factory() {
        Some(factory) => factory,
        None => {
            let _: Value = ctx.eval("require('node:worker_threads')")?;
            factory().ok_or_else(|| throw_data_clone_error(ctx, "MessagePort is unavailable"))?
        },
    };
    let port = factory.call((port_id as f64, ctx.globals()))?;
    let owner = port_owner(ctx);
    if let Some(endpoint) = hub().lock().unwrap().get_mut(&port_id) {
        endpoint.owner = Some(owner);
    }
    Ok(port)
}

fn extract_port_handle<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    for_wire: bool,
) -> Result<Option<Arc<dyn Any + Send + Sync>>> {
    let Some((port_id, detach)) = port_info(ctx, value)? else {
        return Ok(None);
    };
    let invalid: bool = detach.call((This(value.clone()), !for_wire))?;
    if invalid {
        return Err(throw_data_clone_error(
            ctx,
            "MessagePort in transfer list is already detached",
        ));
    }
    if !for_wire {
        return Ok(Some(Arc::new(TransferredPortHandle { port_id })));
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

fn transfer_port<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    _for_wire: bool,
) -> Result<Option<Value<'js>>> {
    let Some((port_id, _)) = port_info(ctx, value)? else {
        return Ok(None);
    };
    // Build the destination shell first. The source is still usable if a
    // later getter or any other member of the graph fails to clone.
    Ok(Some(build_port_in_ctx(ctx, port_id)?))
}

fn commit_port<'js>(ctx: &Ctx<'js>, source: &Value<'js>, _target: &Value<'js>) -> Result<()> {
    let (id, detach) = port_info(ctx, source)?
        .ok_or_else(|| throw_data_clone_error(ctx, "Invalid MessagePort"))?;
    if detach.call::<_, bool>((This(source.clone()),))? {
        return Err(throw_data_clone_error(
            ctx,
            "MessagePort in transfer list is already detached",
        ));
    }
    detach_sink(id);
    Ok(())
}

pub fn register_codecs() {
    register_native_codec(NativeCloneCodec {
        name: "MessagePort",
        transfer_only: true,
        try_extract: extract_port_handle,
        try_rebuild: rebuild_port_value,
    });
    register_native_transfer_codec(NativeTransferCodec {
        commit: Some(commit_port),
        name: "MessagePort",
        try_transfer: transfer_port,
    });
}
