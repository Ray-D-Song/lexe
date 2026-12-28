// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{
    net::{IpAddr, SocketAddr},
    sync::{
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
        Arc, RwLock,
    },
};

use lexe_buffer::Buffer;
use lexe_context::CtxExtension;
use lexe_events::{EmitError, Emitter, EventEmitter, EventKey, EventList};
use lexe_net::BlockList;
use lexe_utils::{
    bytes::ObjectBytes,
    error::ErrorExtensions,
    event_loop::{self, EventLoopRef},
    latch::Latch,
    object::ObjectExt,
    result::ResultExt,
};
use rquickjs::{
    class::{Trace, Tracer},
    prelude::{OnceFn, Opt, Rest, This},
    CatchResultExt, Class, Coerced, Ctx, Exception, FromJs, Function, IntoJs, JsLifetime, Object,
    Result, Value,
};
use tokio::{
    net::UdpSocket,
    sync::{broadcast, oneshot, Mutex},
};
use tracing::trace;

use crate::sockopts::{
    address_error, apply_buffer_size, configure_and_bind_socket, disconnect_udp_socket,
    resolve_socket_addr, sock_get_recv_buffer_size, sock_get_send_buffer_size, sock_membership,
    sock_set_broadcast, sock_set_multicast_interface, sock_set_multicast_loopback,
    sock_set_multicast_ttl, sock_set_recv_buffer_size, sock_set_send_buffer_size, sock_set_ttl,
    sock_source_membership, throw_coded, SocketBindOptions,
};

const CONNECT_DISCONNECTED: u8 = 0;
const CONNECT_CONNECTING: u8 = 1;
const CONNECT_CONNECTED: u8 = 2;

// A pending bind is shared by all sends. Resolve through the function
// captured at socket creation, including user-defined asynchronous lookups.
type Lookup<'js> = oneshot::Receiver<(Value<'js>, Option<String>)>;

fn start_lookup<'js>(
    ctx: &Ctx<'js>,
    lookup: Option<Function<'js>>,
    host: &str,
    ipv6: bool,
) -> Result<Option<Lookup<'js>>> {
    let Some(lookup) = lookup else {
        return Ok(None);
    };
    let (tx, rx) = oneshot::channel();
    let done = Function::new(
        ctx.clone(),
        OnceFn::new(move |err: Value<'js>, addr: Opt<Value<'js>>| {
            let ip = addr
                .0
                .and_then(|v| v.as_string().and_then(|s| s.to_string().ok()));
            let _ = tx.send((err, ip));
        }),
    )?;
    lookup.call::<_, ()>((host, if ipv6 { 6 } else { 4 }, done))?;
    Ok(Some(rx))
}

async fn lookup_address<'js>(
    ctx: &Ctx<'js>,
    pending: Option<Lookup<'js>>,
    host: &str,
    port: u16,
    ipv6: bool,
) -> Result<SocketAddr> {
    let Some(rx) = pending else {
        return resolve_socket_addr(host, port, ipv6).await.or_throw(ctx);
    };
    let (err, addr) = rx.await.or_throw(ctx)?;
    if !err.is_undefined() && !err.is_null() {
        return Err(ctx.throw(err));
    }
    let ip = addr.unwrap_or_default().parse::<IpAddr>().map_err(|_| {
        throw_coded(
            ctx,
            "TypeError",
            "ERR_INVALID_IP_ADDRESS",
            "Invalid IP address",
        )
    })?;
    Ok(SocketAddr::new(ip, port))
}

#[rquickjs::class]
pub struct Socket<'js> {
    resource: Option<lexe_async_hooks::NativeAsyncResource>,
    emitter: EventEmitter<'js>,
    socket: Option<Arc<UdpSocket>>,
    is_bound: Arc<AtomicBool>,
    is_closed: Arc<AtomicBool>,
    is_ipv6: bool,
    send_block_list: Option<Class<'js, BlockList>>,
    receive_block_list: Option<Class<'js, BlockList>>,
    bind_options: SocketBindOptions,
    local_address: Option<String>,
    local_port: Option<u16>,
    local_family: Option<String>,
    connect_state: Arc<AtomicU8>,
    remote_addr: Arc<RwLock<Option<SocketAddr>>>,
    connect_latch: Arc<Latch>,
    receive_stop: Option<oneshot::Sender<()>>,
    close_tx: broadcast::Sender<()>,
    lookup: Option<Function<'js>>,
    send_lock: Arc<Mutex<()>>,
    send_queue_bytes: Arc<AtomicUsize>,
    send_queue_count: Arc<AtomicUsize>,
    ready_latch: Arc<Latch>,
    loop_ref: Arc<EventLoopRef>,
    unref: bool,
}

unsafe impl<'js> JsLifetime<'js> for Socket<'js> {
    type Changed<'to> = Socket<'to>;
}

impl<'js> Trace<'js> for Socket<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        self.emitter.trace(tracer);
        self.lookup.trace(tracer);
        self.send_block_list.trace(tracer);
        self.receive_block_list.trace(tracer);
    }
}

impl<'js> Emitter<'js> for Socket<'js> {
    fn get_event_list(&self) -> Arc<RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }

    fn on_event_changed(&mut self, _event: EventKey<'js>, _added: bool) -> Result<()> {
        Ok(())
    }
}

fn validate_port(ctx: &Ctx<'_>, val: &Value<'_>) -> Result<u16> {
    let port = if let Some(text) = val.as_string() {
        text.to_string()?.trim().parse::<f64>().unwrap_or(f64::NAN)
    } else if let Some(i) = val.as_int() {
        i as f64
    } else if let Some(n) = val.as_number() {
        n
    } else {
        return Err(throw_coded(
            ctx,
            "RangeError",
            "ERR_SOCKET_BAD_PORT",
            "Port should be > 0 and < 65536.",
        ));
    };

    if !port.is_finite() || port.fract() != 0.0 || port <= 0.0 || port >= 65536.0 {
        return Err(throw_coded(
            ctx,
            "RangeError",
            "ERR_SOCKET_BAD_PORT",
            format!("Port should be > 0 and < 65536. Received {port}."),
        ));
    }
    Ok(port as u16)
}

fn parse_bind_port(ctx: &Ctx<'_>, val: &Value<'_>) -> Result<u16> {
    let port = if let Some(text) = val.as_string() {
        text.to_string()?.trim().parse::<f64>().unwrap_or(f64::NAN)
    } else if let Some(i) = val.as_int() {
        i as f64
    } else if let Some(n) = val.as_number() {
        n
    } else {
        return Err(throw_coded(
            ctx,
            "RangeError",
            "ERR_SOCKET_BAD_PORT",
            "Port should be >= 0 and < 65536.",
        ));
    };
    if !port.is_finite() || port.fract() != 0.0 || port < 0.0 || port >= 65536.0 {
        return Err(throw_coded(
            ctx,
            "RangeError",
            "ERR_SOCKET_BAD_PORT",
            format!("Port should be >= 0 and < 65536. Received {port}."),
        ));
    }
    Ok(port as u16)
}

fn extract_single_bytes<'js>(ctx: &Ctx<'js>, val: Value<'js>) -> Result<Vec<u8>> {
    if let Some(str_val) = val.as_string() {
        return Ok(str_val.to_string()?.into_bytes());
    }
    ObjectBytes::from_js(ctx, val)
        .map_err(|_| {
            throw_coded(
                ctx,
                "TypeError",
                "ERR_INVALID_ARG_TYPE",
                "First argument must be a Buffer, TypedArray, DataView, or string.",
            )
        })?
        .try_into()
        .map_err(|e: std::rc::Rc<str>| Exception::throw_type(ctx, &e))
}

fn extract_send_bytes<'js>(
    ctx: &Ctx<'js>,
    msg: Value<'js>,
    slice: Option<(Value<'js>, Value<'js>)>,
) -> Result<Vec<u8>> {
    if let Some((offset_val, length_val)) = slice {
        if msg.is_array() {
            return Err(throw_coded(
                ctx,
                "TypeError",
                "ERR_INVALID_ARG_TYPE",
                "The \"buffer\" argument must not be an array when offset and length are specified.",
            ));
        }
        let bytes = extract_single_bytes(ctx, msg)?;
        let offset = offset_val
            .as_int()
            .map(|i| i as i64)
            .or_else(|| offset_val.as_number().map(|n| n as i64))
            .ok_or_else(|| {
                throw_coded(
                    ctx,
                    "TypeError",
                    "ERR_INVALID_ARG_TYPE",
                    "The \"offset\" argument must be of type number.",
                )
            })?;
        let length = length_val
            .as_int()
            .map(|i| i as i64)
            .or_else(|| length_val.as_number().map(|n| n as i64))
            .ok_or_else(|| {
                throw_coded(
                    ctx,
                    "TypeError",
                    "ERR_INVALID_ARG_TYPE",
                    "The \"length\" argument must be of type number.",
                )
            })?;

        if offset < 0 || (offset as usize) > bytes.len() {
            return Err(throw_coded(
                ctx,
                "RangeError",
                "ERR_BUFFER_OUT_OF_BOUNDS",
                "\"offset\" is outside of buffer bounds",
            ));
        }
        let offset = offset as usize;
        if length < 0 || offset.saturating_add(length as usize) > bytes.len() {
            return Err(throw_coded(
                ctx,
                "RangeError",
                "ERR_BUFFER_OUT_OF_BOUNDS",
                "\"length\" is outside of buffer bounds",
            ));
        }
        let end = offset + (length as usize);
        return Ok(bytes[offset..end].to_vec());
    }

    if let Some(arr) = msg.as_array() {
        let mut combined = Vec::new();
        for item in arr.iter::<Value<'js>>() {
            let item = item?;
            combined.extend_from_slice(&extract_single_bytes(ctx, item)?);
        }
        return Ok(combined);
    }

    extract_single_bytes(ctx, msg)
}

fn wire_abort_signal<'js>(
    ctx: &Ctx<'js>,
    signal: Value<'js>,
    socket_class: &Class<'js, Socket<'js>>,
) -> Result<()> {
    let check_and_attach: Function<'js> = ctx.eval(
        r#"(function (signal, socket) {
  if (typeof globalThis.AbortSignal === "function" && !(signal instanceof globalThis.AbortSignal)) {
    const err = new TypeError('The "options.signal" property must be an AbortSignal.');
    err.code = "ERR_INVALID_ARG_TYPE";
    throw err;
  }
  if (!signal || typeof signal.aborted !== "boolean") {
    const err = new TypeError('The "options.signal" property must be an AbortSignal.');
    err.code = "ERR_INVALID_ARG_TYPE";
    throw err;
  }
  if (signal.aborted) {
    try { socket.close(); } catch (_) {}
    return;
  }
  if (typeof signal.addEventListener === "function") {
    signal.addEventListener("abort", function () {
      try { socket.close(); } catch (_) {}
    }, { once: true });
  }
})"#,
    )?;
    check_and_attach.call::<_, ()>((signal, socket_class.clone()))
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> Socket<'js> {
    #[qjs(skip)]
    pub fn fd(&self) -> i32 {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            self.socket.as_ref().map_or(-1, |s| s.as_raw_fd())
        }
        #[cfg(not(unix))]
        {
            -1
        }
    }

    #[qjs(skip)]
    pub fn cluster_options(&self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        let options = Object::new(ctx)?;
        options.set("reuseAddr", self.bind_options.reuse_addr)?;
        options.set("reusePort", self.bind_options.reuse_port)?;
        options.set("ipv6Only", self.bind_options.ipv6_only)?;
        Ok(options)
    }
    #[qjs(skip)]
    pub fn socket_type(&self) -> &'static str {
        if self.is_ipv6 {
            "udp6"
        } else {
            "udp4"
        }
    }

    #[qjs(skip)]
    pub fn state(socket: Class<'js, Self>) -> i32 {
        let s = socket.borrow();
        if s.is_closed.load(Ordering::SeqCst) {
            -1
        } else if s.connect_state.load(Ordering::SeqCst) != CONNECT_DISCONNECTED {
            3
        } else if s.socket.is_some() {
            2
        } else {
            i32::from(s.is_bound.load(Ordering::SeqCst))
        }
    }

    #[qjs(skip)]
    pub fn receiving(socket: Class<'js, Self>) -> bool {
        socket
            .borrow()
            .receive_stop
            .as_ref()
            .is_some_and(|stop| !stop.is_closed())
    }

    #[qjs(skip)]
    pub fn stop_receiving(socket: Class<'js, Self>) {
        let mut s = socket.borrow_mut();
        // Cancel only the receive task. The bound socket and queued sends stay live.
        if let Some(stop) = s.receive_stop.take() {
            let _ = stop.send(());
            s.loop_ref.unreference();
        }
    }

    #[qjs(constructor)]
    pub fn ctor(
        ctx: Ctx<'js>,
        type_or_options: Value<'js>,
        callback: Opt<Function<'js>>,
    ) -> Result<Class<'js, Self>> {
        let mut bind_options = SocketBindOptions::default();
        let mut send_block_list = None;
        let mut receive_block_list = None;
        let mut signal_val: Option<Value<'js>> = None;

        let mut lookup = None;
        let bad_type = || {
            throw_coded(
                &ctx,
                "TypeError",
                "ERR_SOCKET_BAD_TYPE",
                "Bad socket type specified. Valid types are: udp4, udp6",
            )
        };
        let socket_type = if let Some(obj) = type_or_options.as_object() {
            let ty: Value = obj.get("type")?;
            let ty = ty.as_string().ok_or_else(bad_type)?.to_string()?;
            let provided: Value = obj.get("lookup")?;
            if !provided.is_undefined() {
                lookup = Some(provided.as_function().cloned().ok_or_else(|| {
                    lexe_utils::error::invalid_arg(&ctx, "lookup", "function", Some(&provided))
                })?);
            }
            bind_options.reuse_addr = obj.get_optional::<_, bool>("reuseAddr")?.unwrap_or(false);
            bind_options.reuse_port = obj.get_optional::<_, bool>("reusePort")?.unwrap_or(false);
            bind_options.ipv6_only = obj.get_optional::<_, bool>("ipv6Only")?.unwrap_or(false);
            let buffer_size = |key: &str| -> Result<Option<u32>> {
                let value: Value = obj.get(key)?;
                // createSocket ignores falsy options. The setters validate every argument.
                if !Coerced::<bool>::from_js(&ctx, value.clone())?.0 {
                    return Ok(None);
                }
                let size = value.as_number().ok_or_else(|| {
                    lexe_utils::error::invalid_arg(
                        &ctx,
                        &format!("options.{key}"),
                        "number",
                        Some(&value),
                    )
                })?;
                let range = if size.fract() != 0.0 {
                    "an integer"
                } else if !(0.0..=u32::MAX as f64).contains(&size) {
                    ">= 0 && <= 4294967295"
                } else {
                    return Ok(Some(size as u32));
                };
                let received = Coerced::<String>::from_js(&ctx, value)?.0;
                Err(lexe_utils::error::out_of_range(
                    &ctx,
                    &format!("The value of \"options.{key}\" is out of range. It must be {range}. Received {received}"),
                ))
            };
            bind_options.recv_buffer_size = buffer_size("recvBufferSize")?;
            bind_options.send_buffer_size = buffer_size("sendBufferSize")?;
            send_block_list = BlockList::option(obj, "sendBlockList")?;
            receive_block_list = BlockList::option(obj, "receiveBlockList")?;
            if let Some(sig) = obj.get_optional::<_, Value<'js>>("signal")? {
                if !sig.is_undefined() && !sig.is_null() {
                    signal_val = Some(sig);
                }
            }
            ty
        } else if let Some(type_str) = type_or_options.as_string() {
            type_str.to_string()?
        } else {
            return Err(bad_type());
        };

        if socket_type != "udp4" && socket_type != "udp6" {
            return Err(bad_type());
        }

        if lookup.is_none() {
            if let Some(require) = ctx.globals().get_optional::<_, Function>("require")? {
                let dns: Object = require.call(("node:dns",))?;
                lookup = Some(dns.get("lookup")?);
            }
        }

        let is_ipv6 = socket_type == "udp6";
        let emitter = EventEmitter::new();
        let (close_tx, _) = broadcast::channel(1);
        let rt_ptr = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        let rt_key = lexe_utils::event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
        let loop_ref = EventLoopRef::new_unreferenced_named(rt_key, "UDPWrap");

        let instance = Self {
            resource: None,
            emitter,
            socket: None,
            is_bound: Arc::new(AtomicBool::new(false)),
            is_closed: Arc::new(AtomicBool::new(false)),
            is_ipv6,
            send_block_list,
            receive_block_list,
            bind_options,
            local_address: None,
            local_port: None,
            local_family: Some(if is_ipv6 {
                "IPv6".to_string()
            } else {
                "IPv4".to_string()
            }),
            connect_state: Arc::new(AtomicU8::new(CONNECT_DISCONNECTED)),
            remote_addr: Arc::new(RwLock::new(None)),
            connect_latch: Arc::new(Latch::default()),
            receive_stop: None,
            close_tx,
            lookup,
            send_lock: Arc::new(Mutex::new(())),
            send_queue_bytes: Arc::new(AtomicUsize::new(0)),
            send_queue_count: Arc::new(AtomicUsize::new(0)),
            ready_latch: Arc::new(Latch::default()),
            loop_ref,
            unref: false,
        };

        let kind = instance.socket_type();
        let cls = Class::instance(ctx.clone(), instance)?;
        cls.set("type", kind)?;
        cls.borrow().loop_ref.register_owner(&cls)?;
        let resource = lexe_async_hooks::NativeAsyncResource::new(&ctx, (*cls).clone(), "UDPWRAP")?;
        cls.borrow_mut().resource = Some(resource);
        if let Some(cb) = callback.0 {
            Self::add_event_listener_str(cls.clone(), &ctx, "message", cb, false, true)?;
        }
        if let Some(sig) = signal_val {
            wire_abort_signal(&ctx, sig, &cls)?;
        }
        let _ = lexe_utils::diagnostics::publish(&ctx, "udp.socket", |ctx| {
            let msg = Object::new(ctx.clone())?;
            msg.set("socket", cls.clone().into_value())?;
            Ok(msg)
        });
        Ok(cls)
    }

    #[qjs(skip)]
    fn start_listening(
        socket_class: Class<'js, Self>,
        ctx: Ctx<'js>,
        bind_host: String,
        bind_port: u16,
        inherited: Option<UdpSocket>,
    ) -> Result<()> {
        let passive = socket_class
            .get_optional::<_, bool>("_clusterPassive")?
            .unwrap_or(false);
        let (is_closed, ready_latch, is_ipv6, bind_options, lookup) = {
            let borrow = socket_class.borrow();
            if borrow.is_bound.load(Ordering::SeqCst) {
                return Err(throw_coded(
                    &ctx,
                    "Error",
                    "ERR_SOCKET_ALREADY_BOUND",
                    "Socket is already bound",
                ));
            }
            if borrow.is_closed.load(Ordering::SeqCst) {
                return Err(throw_coded(
                    &ctx,
                    "Error",
                    "ERR_SOCKET_DGRAM_NOT_RUNNING",
                    "Not running",
                ));
            }
            (
                borrow.is_closed.clone(),
                borrow.ready_latch.clone(),
                borrow.is_ipv6,
                borrow.bind_options.clone(),
                borrow.lookup.clone(),
            )
        };

        {
            let socket = socket_class.borrow();
            socket.is_bound.store(true, Ordering::SeqCst);
            if !socket.unref {
                socket.loop_ref.reference();
            }
        }
        ready_latch.increment();
        let pending = start_lookup(
            &ctx,
            if inherited.is_some() { None } else { lookup },
            &bind_host,
            is_ipv6,
        )
        .inspect_err(|_| {
            socket_class
                .borrow()
                .is_bound
                .store(false, Ordering::SeqCst);
            socket_class.borrow().loop_ref.unreference();
            ready_latch.decrement();
        })?;

        let socket_class2 = socket_class.clone();
        ctx.clone().spawn_exit(async move {
            let mut listening_result = Ok(());
            let bind_result = async {
                let resolved_bind = match lookup_address(&ctx, pending, &bind_host, bind_port, is_ipv6).await {
                    Ok(addr) => addr,
                    Err(err) => {
                        socket_class.borrow().is_bound.store(false,Ordering::SeqCst);
                        socket_class.borrow().loop_ref.unreference();
                        ready_latch.decrement();
                        return Err(err);
                    }
                };
                let bound=match inherited {
                    Some(sock) => Ok(sock),
                    None => configure_and_bind_socket(resolved_bind, is_ipv6, &bind_options),
                };
                let socket = match bound {
                    Ok(s) => s,
                    Err(e) => {
                        socket_class.borrow().is_bound.store(false,Ordering::SeqCst);
                        socket_class.borrow().loop_ref.unreference();
                        ready_latch.decrement();
                        return Err(ctx.throw(address_error(&ctx, "bind", &e, &bind_host, bind_port)?));
                    },
                };
                let local_addr = match socket.local_addr() {
                    Ok(a) => a,
                    Err(e) => {
                        ready_latch.decrement();
                        return Err(e).or_throw(&ctx);
                    },
                };

                if is_closed.load(Ordering::SeqCst) {
                    ready_latch.decrement();
                    return Ok(());
                }

                let socket_arc = Arc::new(socket);

                // Install the cancellation handle before firing 'listening'. A listener
                // can stop receiving synchronously. The cluster primary only holds the fd.
                let (stop, mut stopped) = oneshot::channel();
                {
                    let mut borrow = socket_class.borrow_mut();
                    borrow.socket = Some(socket_arc.clone());
                    borrow.local_address = Some(local_addr.ip().to_string());
                    borrow.local_port = Some(local_addr.port());
                    if !passive {
                        borrow.receive_stop = Some(stop);
                    }
                }

                ready_latch.decrement();
                trace!("UDP socket bound to {}", local_addr);
                // Buffer options run after binding (including inherited handles). A failure
                // here leaves the socket bound and propagates outside the bind error event.
                listening_result = (|| {
                    if let Some(size) = bind_options.recv_buffer_size {
                        apply_buffer_size(Some(&socket_arc), &ctx, size, true)?;
                    }
                    if let Some(size) = bind_options.send_buffer_size {
                        apply_buffer_size(Some(&socket_arc), &ctx, size, false)?;
                    }
                    Self::emit_str(socket_class.clone(), &ctx, "listening", vec![], false)?;
                    Ok(())
                })();

                if Self::receiving(socket_class.clone()) {
                    let recv_socket = socket_arc.clone();
                    let recv_class = socket_class.clone();
                    let receive_block_list = socket_class.borrow().receive_block_list.clone();
                    let recv_closed = is_closed.clone();
                    let recv_ctx = ctx.clone();
                    let loop_ref = socket_class.borrow().loop_ref.clone();

                    ctx.clone().spawn_exit(async move {
                        let recv_result = async {
                            let mut buf = vec![0u8; 65536];

                            loop {
                                // The listener may close the socket during a message callback.
                                // Do not consume another datagram from a shared descriptor.
                                if recv_closed.load(Ordering::SeqCst) || !event_loop::keeps_event_loop_alive(&loop_ref) {
                                    break;
                                }

                                tokio::select! {
                                    biased;
                                    _ = &mut stopped => break,
                                    _ = event_loop::wait_until_io_unref(loop_ref.clone()) => break,
                                    result = recv_socket.recv_from(&mut buf) => {
                                        match result {
                                            Ok((size, peer_addr)) => {
                                                if BlockList::denies(receive_block_list.as_ref(), peer_addr.ip())? {
                                                    continue;
                                                }
                                                let data = Buffer(buf[..size].to_vec()).into_js(&recv_ctx)?;
                                                let info = Object::new(recv_ctx.clone())?;
                                                info.set("address", peer_addr.ip().to_string())?;
                                                info.set(
                                                    "family",
                                                    if peer_addr.is_ipv4() { "IPv4" } else { "IPv6" },
                                                )?;
                                                info.set("port", peer_addr.port())?;
                                                info.set("size", size)?;

                                                let info_val: Value = info.into();
                                                let resource = recv_class.borrow().resource;
                                                let _scope = resource.map(|r| r.enter(&recv_ctx, (*recv_class).clone())).transpose()?;
                                                Self::emit_str(
                                                    recv_class.clone(),
                                                    &recv_ctx,
                                                    "message",
                                                    vec![data, info_val],
                                                    false,
                                                )?;
                                            },
                                            Err(e) => {
                                                if recv_closed.load(Ordering::SeqCst) {
                                                    break;
                                                }
                                                return Err(Exception::throw_message(
                                                    &recv_ctx,
                                                    &format!("UDP receive error: {e}"),
                                                ));
                                            },
                                        }
                                    }
                                }
                            }

                            Ok(())
                        }
                        .await;

                        recv_result.emit_error("recv", &recv_ctx, recv_class)?;
                        Ok(())
                    })?;
                }

                Ok(())
            }
            .await;

            if is_closed.load(Ordering::SeqCst) && bind_result.is_err() {
                // Consume a lookup error delivered after close.
                let _ = bind_result.catch(&ctx);
            } else {
                bind_result.emit_error("bind", &ctx, socket_class2)?;
            }
            listening_result
        })?;

        Ok(())
    }

    #[qjs(skip)]
    fn ensure_listening(this: Class<'js, Self>, ctx: Ctx<'js>) -> Result<Arc<Latch>> {
        let (is_bound, ready_latch, is_ipv6) = {
            let borrow = this.borrow();
            (
                borrow.is_bound.load(Ordering::SeqCst),
                borrow.ready_latch.clone(),
                borrow.is_ipv6,
            )
        };

        if !is_bound {
            let default_host = if is_ipv6 { "::" } else { "0.0.0.0" }.to_string();
            Self::start_listening(this, ctx, default_host, 0, None)?;
        }

        Ok(ready_latch)
    }

    pub fn bind(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        #[cfg(unix)]
        let inherited = if let Some(obj) = args.0.first().and_then(Value::as_object) {
            if let Some(fd) = obj.get_optional::<_, i32>("fd")? {
                let socket =
                    socket2::Socket::from(lexe_utils::io::duplicate_fd(fd).or_throw(&ctx)?);
                if socket.r#type().or_throw(&ctx)? != socket2::Type::DGRAM
                    || socket.local_addr().or_throw(&ctx)?.as_socket().is_none()
                {
                    return Err(throw_coded(&ctx, "Error", "EINVAL", "bind EINVAL"));
                }
                socket.set_nonblocking(true).or_throw(&ctx)?;
                Some(UdpSocket::from_std(socket.into()).or_throw(&ctx)?)
            } else {
                None
            }
        } else {
            None
        };
        #[cfg(not(unix))]
        let inherited = None;
        let is_ipv6 = this.borrow().is_ipv6;
        let mut port = 0u16;
        let mut address = if is_ipv6 { "::" } else { "0.0.0.0" }.to_string();
        if let Some(first_arg) = args.0.first() {
            if first_arg.is_number() || first_arg.is_string() {
                port = parse_bind_port(&ctx, first_arg)?;
                if let Some(addr) = args.0.get(1).and_then(Value::as_string) {
                    let addr = addr.to_string()?;
                    if !addr.is_empty() {
                        address = addr;
                    }
                }
            } else if let Some(obj) = first_arg.as_object() {
                if let Some(value) = obj.get_optional::<_, Value<'js>>("port")? {
                    if !value.is_undefined() && !value.is_null() {
                        port = parse_bind_port(&ctx, &value)?;
                    }
                }
                if let Some(addr) = obj.get_optional::<_, String>("address")? {
                    if !addr.is_empty() {
                        address = addr;
                    }
                }
            }
        }

        Self::start_listening(this.0.clone(), ctx, address, port, inherited)?;

        Ok(this.0)
    }

    pub fn connect(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        port_val: Value<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<()> {
        let port = validate_port(&ctx, &port_val)?;
        let (is_ipv6, connect_state, remote_addr, connect_latch, is_closed) = {
            let borrow = this.borrow();
            if borrow.is_closed.load(Ordering::SeqCst) {
                return Err(throw_coded(
                    &ctx,
                    "Error",
                    "ERR_SOCKET_DGRAM_NOT_RUNNING",
                    "Not running",
                ));
            }
            if borrow.connect_state.load(Ordering::SeqCst) != CONNECT_DISCONNECTED {
                return Err(throw_coded(
                    &ctx,
                    "Error",
                    "ERR_SOCKET_DGRAM_IS_CONNECTED",
                    "Already connected",
                ));
            }
            (
                borrow.is_ipv6,
                borrow.connect_state.clone(),
                borrow.remote_addr.clone(),
                borrow.connect_latch.clone(),
                borrow.is_closed.clone(),
            )
        };

        let mut address = if is_ipv6 { "::1" } else { "127.0.0.1" }.to_string();
        let mut callback: Option<Function<'js>> = None;
        let mut iter = args.0.into_iter();
        if let Some(arg1) = iter.next() {
            if let Some(f) = arg1.as_function() {
                callback = Some(f.clone());
            } else {
                if let Some(s) = arg1.as_string() {
                    let addr_s = s.to_string()?;
                    if !addr_s.is_empty() {
                        address = addr_s;
                    }
                }
                if let Some(arg2) = iter.next() {
                    if let Some(f) = arg2.as_function() {
                        callback = Some(f.clone());
                    }
                }
            }
        }

        connect_state.store(CONNECT_CONNECTING, Ordering::SeqCst);
        connect_latch.increment();

        let ready_latch = match Self::ensure_listening(this.0.clone(), ctx.clone()) {
            Ok(l) => l,
            Err(e) => {
                connect_state.store(CONNECT_DISCONNECTED, Ordering::SeqCst);
                connect_latch.decrement();
                return Err(e);
            },
        };

        let socket_class = this.0.clone();
        ctx.clone().spawn_exit(async move {
            ready_latch.wait().await;
            let res: Result<SocketAddr> = async {
                let sock_opt = socket_class.borrow().socket.clone();
                let Some(sock) = sock_opt else {
                    return Err(throw_coded(
                        &ctx,
                        "Error",
                        "ERR_SOCKET_DGRAM_NOT_RUNNING",
                        "Not running",
                    ));
                };
                let lookup = socket_class.borrow().lookup.clone();
                let peer = lookup_address(
                    &ctx,
                    start_lookup(&ctx, lookup, &address, is_ipv6)?,
                    &address,
                    port,
                    is_ipv6,
                )
                .await?;
                let list = socket_class.borrow().send_block_list.clone();
                if BlockList::denies(list.as_ref(), peer.ip())? {
                    return Err(ctx.throw(BlockList::blocked_error(&ctx, peer.ip())?));
                }
                sock.connect(peer)
                    .await
                    .map_err(|e| throw_coded(&ctx, "Error", "EINVAL", e.to_string()))?;
                Ok(peer)
            }
            .await;

            match res.catch(&ctx) {
                Ok(peer) => {
                    if !is_closed.load(Ordering::SeqCst) {
                        *remote_addr.write().unwrap() = Some(peer);
                        connect_state.store(CONNECT_CONNECTED, Ordering::SeqCst);
                    }
                    connect_latch.decrement();
                    if !is_closed.load(Ordering::SeqCst) {
                        if let Some(cb) = callback {
                            Self::add_event_listener_str(
                                socket_class.clone(),
                                &ctx,
                                "connect",
                                cb,
                                true,
                                true,
                            )?;
                        }
                        Self::emit_str(socket_class, &ctx, "connect", vec![], false)?;
                    }
                },
                Err(error) => {
                    connect_state.store(CONNECT_DISCONNECTED, Ordering::SeqCst);
                    *remote_addr.write().unwrap() = None;
                    connect_latch.decrement();
                    let err = error.into_value(&ctx)?;
                    if let Some(cb) = callback {
                        cb.call::<_, ()>((err,))?;
                    } else {
                        Self::emit_str(socket_class, &ctx, "error", vec![err], false)?;
                    }
                },
            }
            Ok(())
        })?;

        Ok(())
    }

    pub fn disconnect(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<()> {
        let borrow = this.borrow();
        if borrow.connect_state.load(Ordering::SeqCst) != CONNECT_CONNECTED {
            return Err(throw_coded(
                &ctx,
                "Error",
                "ERR_SOCKET_DGRAM_NOT_CONNECTED",
                "Not connected",
            ));
        }
        let Some(sock) = borrow.socket.as_deref() else {
            return Err(throw_coded(
                &ctx,
                "Error",
                "ERR_SOCKET_DGRAM_NOT_RUNNING",
                "Not running",
            ));
        };
        disconnect_udp_socket(sock).or_throw(&ctx)?;
        *borrow.remote_addr.write().unwrap() = None;
        borrow
            .connect_state
            .store(CONNECT_DISCONNECTED, Ordering::SeqCst);
        Ok(())
    }

    pub fn remote_address(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<Object<'js>> {
        let borrow = this.borrow();
        let guard = borrow.remote_addr.read().unwrap();
        let Some(addr) = *guard else {
            return Err(throw_coded(
                &ctx,
                "Error",
                "ERR_SOCKET_DGRAM_NOT_CONNECTED",
                "Not connected",
            ));
        };
        let obj = Object::new(ctx)?;
        obj.set("address", addr.ip().to_string())?;
        obj.set("family", if addr.is_ipv4() { "IPv4" } else { "IPv6" })?;
        obj.set("port", addr.port())?;
        Ok(obj)
    }

    pub fn send(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        msg: Value<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<()> {
        let (is_ipv6, is_connected, is_closed, q_bytes, q_count) = {
            let borrow = this.borrow();
            (
                borrow.is_ipv6,
                borrow.connect_state.load(Ordering::SeqCst) != CONNECT_DISCONNECTED,
                borrow.is_closed.load(Ordering::SeqCst),
                borrow.send_queue_bytes.clone(),
                borrow.send_queue_count.clone(),
            )
        };

        let mut it = args.0.into_iter();
        let offset_val = it
            .next()
            .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
        let length_val = it
            .next()
            .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
        let mut port_val = it
            .next()
            .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
        let mut address_val = it
            .next()
            .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
        let mut cb_val = it
            .next()
            .unwrap_or_else(|| Value::new_undefined(ctx.clone()));

        let slice = if !is_connected {
            let use_slice = (!address_val.is_undefined() && !address_val.is_null())
                || (!port_val.is_undefined() && !port_val.is_null() && !port_val.is_function());
            if use_slice {
                Some((offset_val, length_val))
            } else {
                cb_val = port_val;
                port_val = offset_val;
                address_val = length_val;
                None
            }
        } else {
            let slice = if length_val.is_number() || length_val.is_int() {
                if port_val.is_function() {
                    cb_val = port_val;
                    port_val = Value::new_undefined(ctx.clone());
                }
                Some((offset_val, length_val))
            } else {
                cb_val = offset_val;
                None
            };

            if (!port_val.is_undefined() && !port_val.is_null())
                || (!address_val.is_undefined() && !address_val.is_null())
            {
                return Err(throw_coded(
                    &ctx,
                    "Error",
                    "ERR_SOCKET_DGRAM_IS_CONNECTED",
                    "Already connected",
                ));
            }
            slice
        };

        let bytes = extract_send_bytes(&ctx, msg, slice)?;

        if is_closed {
            return Err(throw_coded(
                &ctx,
                "Error",
                "ERR_SOCKET_DGRAM_NOT_RUNNING",
                "Not running",
            ));
        }

        let mut cb: Option<Function<'js>> = cb_val.as_function().cloned();
        let dest = if !is_connected {
            let port = validate_port(&ctx, &port_val)?;
            let address = if let Some(func) = address_val.as_function() {
                cb = Some(func.clone());
                if is_ipv6 { "::1" } else { "127.0.0.1" }.to_string()
            } else if address_val.is_undefined() || address_val.is_null() {
                if is_ipv6 { "::1" } else { "127.0.0.1" }.to_string()
            } else if let Some(s) = address_val.as_string() {
                let s = s.to_string()?;
                if s.is_empty() {
                    if is_ipv6 { "::1" } else { "127.0.0.1" }.to_string()
                } else {
                    s
                }
            } else {
                return Err(throw_coded(
                    &ctx,
                    "TypeError",
                    "ERR_INVALID_ARG_TYPE",
                    "The \"address\" argument must be of type string.",
                ));
            };
            Some((address, port))
        } else {
            None
        };

        let byte_len = bytes.len();
        q_count.fetch_add(1, Ordering::SeqCst);
        q_bytes.fetch_add(byte_len, Ordering::SeqCst);

        let ready_latch = match Self::ensure_listening(this.0.clone(), ctx.clone()) {
            Ok(l) => l,
            Err(e) => {
                q_count.fetch_sub(1, Ordering::SeqCst);
                q_bytes.fetch_sub(byte_len, Ordering::SeqCst);
                return Err(e);
            },
        };

        let socket_class = this.0;
        let (closed, mut close_rx, send_lock, connect_latch) = {
            let s = socket_class.borrow();
            (
                s.is_closed.clone(),
                s.close_tx.subscribe(),
                s.send_lock.clone(),
                s.connect_latch.clone(),
            )
        };
        ctx.clone().spawn_exit(async move {
            let send = async {
                let _turn = send_lock.lock().await;
                ready_latch.wait().await;
                let (socket, lookup, block_list) = {
                    let s = socket_class.borrow();
                    (
                        s.socket.clone(),
                        s.lookup.clone(),
                        s.send_block_list.clone(),
                    )
                };
                let Some(socket) = socket else {
                    return Ok(None);
                };
                let sent = if let Some((host, port)) = dest {
                    let addr = lookup_address(
                        &ctx,
                        start_lookup(&ctx, lookup, &host, is_ipv6)?,
                        &host,
                        port,
                        is_ipv6,
                    )
                    .await?;
                    if BlockList::denies(block_list.as_ref(), addr.ip())? {
                        return Err(ctx.throw(BlockList::blocked_error(&ctx, addr.ip())?));
                    }
                    match socket.send_to(&bytes, addr).await {
                        Ok(n) => n,
                        Err(e) => {
                            return Err(ctx.throw(address_error(&ctx, "send", &e, &host, port)?))
                        },
                    }
                } else {
                    connect_latch.wait().await;
                    socket.send(&bytes).await.or_throw(&ctx)?
                };
                Ok(Some(sent))
            };
            // Closing cancels queued writes, including an in-flight lookup.
            let result = tokio::select! {
                biased;
                _ = close_rx.recv() => return Ok(()),
                result = send => result.catch(&ctx),
            };
            if closed.load(Ordering::SeqCst) {
                return Ok(());
            }
            q_count.fetch_sub(1, Ordering::SeqCst);
            q_bytes.fetch_sub(byte_len, Ordering::SeqCst);
            match (cb, result) {
                (Some(cb), Ok(Some(sent))) => {
                    cb.call::<_, ()>((Value::new_null(ctx.clone()), sent))?
                },
                (Some(cb), Err(err)) => cb.call::<_, ()>((err.into_value(&ctx)?,))?,
                (None, Err(err)) => Self::emit_str(
                    socket_class,
                    &ctx,
                    "error",
                    vec![err.into_value(&ctx)?],
                    false,
                )?,
                _ => {},
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn close(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        callback: Opt<Function<'js>>,
    ) -> Result<Class<'js, Self>> {
        let already_closed = {
            let mut borrow = this.borrow_mut();
            let was_closed = borrow
                .is_closed
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err();
            if !was_closed {
                drop(borrow.receive_stop.take());
                let _ = borrow.close_tx.send(());
            }
            was_closed
        };

        if already_closed {
            return Err(throw_coded(
                &ctx,
                "Error",
                "ERR_SOCKET_DGRAM_NOT_RUNNING",
                "Not running",
            ));
        }

        if let Some(cb) = callback.0 {
            Self::add_event_listener_str(this.clone(), &ctx, "close", cb, true, true)?;
        }

        {
            let mut borrow = this.borrow_mut();
            borrow.socket = None;
            borrow.local_address = None;
            borrow.local_port = None;
            *borrow.remote_addr.write().unwrap() = None;
            borrow
                .connect_state
                .store(CONNECT_DISCONNECTED, Ordering::SeqCst);
            borrow.send_queue_bytes.store(0, Ordering::SeqCst);
            borrow.send_queue_count.store(0, Ordering::SeqCst);
        }

        let this_clone = this.0.clone();
        ctx.clone().spawn_exit(async move {
            this_clone.borrow().loop_ref.unreference();
            let resource = this_clone.borrow_mut().resource.take();
            let result = Self::emit_str(this_clone, &ctx, "close", vec![], false);
            if let Some(resource) = resource {
                resource.destroy(&ctx);
            }
            result
        })?;

        Ok(this.0)
    }

    pub fn address(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<Object<'js>> {
        let borrow = this.borrow();

        if borrow.is_closed.load(Ordering::SeqCst) {
            return Err(throw_coded(
                &ctx,
                "Error",
                "ERR_SOCKET_DGRAM_NOT_RUNNING",
                "Not running",
            ));
        }
        if borrow.socket.is_none() {
            return Err(throw_coded(&ctx, "Error", "EBADF", "getsockname EBADF"));
        }
        let obj = Object::new(ctx)?;

        if let Some(addr) = &borrow.local_address {
            obj.set("address", addr.clone())?;
        }
        if let Some(port) = borrow.local_port {
            obj.set("port", port)?;
        }
        if let Some(family) = &borrow.local_family {
            obj.set("family", family.clone())?;
        }

        Ok(obj)
    }

    pub fn set_broadcast(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        flag: Value<'js>,
    ) -> Result<()> {
        let flag = !matches!(flag.as_bool(), Some(false))
            && !flag.is_undefined()
            && !flag.is_null()
            && flag.as_int() != Some(0);
        let borrow = this.borrow();
        sock_set_broadcast(borrow.socket.as_deref(), &ctx, flag)
    }

    #[qjs(rename = "setTTL")]
    pub fn set_ttl(this: This<Class<'js, Self>>, ctx: Ctx<'js>, ttl: i32) -> Result<i32> {
        let borrow = this.borrow();
        sock_set_ttl(borrow.socket.as_deref(), &ctx, borrow.is_ipv6, ttl)
    }

    #[qjs(rename = "setMulticastTTL")]
    pub fn set_multicast_ttl(this: This<Class<'js, Self>>, ctx: Ctx<'js>, ttl: i32) -> Result<i32> {
        let borrow = this.borrow();
        sock_set_multicast_ttl(borrow.socket.as_deref(), &ctx, borrow.is_ipv6, ttl)
    }

    pub fn set_multicast_loopback(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        flag: bool,
    ) -> Result<bool> {
        let borrow = this.borrow();
        sock_set_multicast_loopback(borrow.socket.as_deref(), &ctx, borrow.is_ipv6, flag)
    }

    pub fn set_multicast_interface(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        multicast_interface: String,
    ) -> Result<()> {
        let borrow = this.borrow();
        sock_set_multicast_interface(
            borrow.socket.as_deref(),
            &ctx,
            borrow.is_ipv6,
            &multicast_interface,
        )
    }

    pub fn add_membership(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        multicast_address: String,
        multicast_interface: Opt<String>,
    ) -> Result<()> {
        let borrow = this.borrow();
        sock_membership(
            borrow.socket.as_deref(),
            &ctx,
            borrow.is_ipv6,
            true,
            &multicast_address,
            multicast_interface.0.as_deref(),
        )
    }

    pub fn drop_membership(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        multicast_address: String,
        multicast_interface: Opt<String>,
    ) -> Result<()> {
        let borrow = this.borrow();
        sock_membership(
            borrow.socket.as_deref(),
            &ctx,
            borrow.is_ipv6,
            false,
            &multicast_address,
            multicast_interface.0.as_deref(),
        )
    }

    pub fn add_source_specific_membership(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        source_address: String,
        group_address: String,
        multicast_interface: Opt<String>,
    ) -> Result<()> {
        let borrow = this.borrow();
        sock_source_membership(
            borrow.socket.as_deref(),
            &ctx,
            borrow.is_ipv6,
            true,
            &source_address,
            &group_address,
            multicast_interface.0.as_deref(),
        )
    }

    pub fn drop_source_specific_membership(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        source_address: String,
        group_address: String,
        multicast_interface: Opt<String>,
    ) -> Result<()> {
        let borrow = this.borrow();
        sock_source_membership(
            borrow.socket.as_deref(),
            &ctx,
            borrow.is_ipv6,
            false,
            &source_address,
            &group_address,
            multicast_interface.0.as_deref(),
        )
    }

    pub fn get_recv_buffer_size(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<usize> {
        sock_get_recv_buffer_size(this.borrow().socket.as_deref(), &ctx)
    }

    pub fn set_recv_buffer_size(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        size: Opt<Value<'js>>,
    ) -> Result<()> {
        sock_set_recv_buffer_size(this.borrow().socket.as_deref(), &ctx, size.0)
    }

    pub fn get_send_buffer_size(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<usize> {
        sock_get_send_buffer_size(this.borrow().socket.as_deref(), &ctx)
    }

    pub fn set_send_buffer_size(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        size: Opt<Value<'js>>,
    ) -> Result<()> {
        sock_set_send_buffer_size(this.borrow().socket.as_deref(), &ctx, size.0)
    }

    pub fn get_send_queue_size(this: This<Class<'js, Self>>) -> usize {
        this.borrow().send_queue_bytes.load(Ordering::SeqCst)
    }

    pub fn get_send_queue_count(this: This<Class<'js, Self>>) -> usize {
        this.borrow().send_queue_count.load(Ordering::SeqCst)
    }

    pub fn unref(this: This<Class<'js, Self>>) -> Result<Class<'js, Self>> {
        this.borrow_mut().unref = true;
        this.borrow().loop_ref.unreference();
        Ok(this.0)
    }

    #[qjs(rename = "ref")]
    pub fn r#ref(this: This<Class<'js, Self>>) -> Result<Class<'js, Self>> {
        {
            let mut borrow = this.borrow_mut();
            borrow.unref = false;
            if borrow.is_bound.load(Ordering::SeqCst)
                && !borrow.is_closed.load(Ordering::SeqCst)
                && (borrow.socket.is_none() || borrow.receive_stop.is_some())
            {
                borrow.loop_ref.reference();
            }
        }
        Ok(this.0)
    }
}
