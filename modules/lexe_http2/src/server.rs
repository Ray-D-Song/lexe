// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use lexe_timers::IdleTimeout;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    task::Poll,
    time::Duration,
};

use bytes::Bytes;
use http::Response as HttpResponse;
use lexe_context::CtxExtension;
use lexe_events::{Emitter, EventEmitter, EventList};
use lexe_net::Socket as NetSocket;
use lexe_tls::{
    alpn::convert_alpn_protocols,
    backend::{accept, AcceptOptions},
    options::parse_server_options,
    secure_context::SecureContext,
    sni::SniRegistry,
    tls_socket::TlsSocket,
};
use lexe_utils::{
    accept::{classify_accept_error, AcceptBackoff, AcceptErrorAction},
    event_loop::{self, EventLoopRef},
    object::ObjectExt,
    perf::{self, PerfEntryKind},
    time,
};
use rquickjs::{
    class::Trace,
    module::{Declarations, Exports, ModuleDef},
    prelude::{Func, Opt, Rest, This},
    qjs, Array, CatchResultExt, Class, Ctx, Exception, Function, IntoJs, JsLifetime, Object,
    Result, Undefined, Value,
};
use tokio::{
    net::TcpListener,
    sync::{broadcast, mpsc, oneshot, watch},
};

use crate::{
    client::PrefixedSplitIo,
    session::Control,
    stream::{pump_h2_recv_stream, send_h2_bytes, Http2Stream, ServerStreamMsg},
};

#[rquickjs::class]
pub struct ServerHttp2Session<'js> {
    pub(crate) limits: Option<crate::session::Limits>,
    pending_accept: Option<crate::session::PendingAccept>,
    idle: IdleTimeout,
    emitter: EventEmitter<'js>,
    socket: Value<'js>,
    encrypted: bool,
    alpn_protocol: Option<String>,
    closed: Arc<AtomicBool>,
    destroyed: Arc<AtomicBool>,
    close_tx: Option<mpsc::UnboundedSender<bool>>,
    loop_ref: Arc<EventLoopRef>,
    pub(crate) activity: crate::duplex::Activity,
}

unsafe impl<'js> JsLifetime<'js> for ServerHttp2Session<'js> {
    type Changed<'to> = ServerHttp2Session<'to>;
}

impl<'js> Trace<'js> for ServerHttp2Session<'js> {
    fn trace<'a>(&self, t: rquickjs::class::Tracer<'a, 'js>) {
        self.emitter.trace(t);
        self.socket.trace(t);
    }
}

impl<'js> Emitter<'js> for ServerHttp2Session<'js> {
    fn get_event_list(&self) -> Arc<std::sync::RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }
}

impl<'js> ServerHttp2Session<'js> {
    fn alloc(
        ctx: Ctx<'js>,
        socket: Value<'js>,
        encrypted: bool,
        alpn_protocol: Option<String>,
        close_tx: mpsc::UnboundedSender<bool>,
        keep_alive: bool,
    ) -> Result<Class<'js, Self>> {
        let rt_ptr = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        let rt_key = event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
        let loop_ref = if keep_alive {
            EventLoopRef::new_referenced(rt_key)
        } else {
            EventLoopRef::new_unreferenced(rt_key)
        };
        Class::instance(
            ctx,
            Self {
                idle: IdleTimeout::default(),
                emitter: EventEmitter::new(),
                socket,
                limits: None,
                pending_accept: None,
                encrypted,
                alpn_protocol,
                closed: Arc::new(AtomicBool::new(false)),
                destroyed: Arc::new(AtomicBool::new(false)),
                close_tx: Some(close_tx),
                activity: Default::default(),
                loop_ref,
            },
        )
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> ServerHttp2Session<'js> {
    #[qjs(get)]
    fn socket(&self) -> Value<'js> {
        self.socket.clone()
    }

    #[qjs(get)]
    fn encrypted(&self) -> bool {
        self.encrypted
    }

    #[qjs(get, rename = "alpnProtocol")]
    fn alpn_protocol(&self) -> Option<String> {
        self.alpn_protocol.clone()
    }

    #[qjs(get)]
    fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    #[qjs(get)]
    fn destroyed(&self) -> bool {
        self.destroyed.load(Ordering::Acquire)
    }

    #[qjs(rename = "ref")]
    fn ref_cmd(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow().loop_ref.reference();
        this.0
    }

    #[qjs(rename = "unref")]
    fn unref_cmd(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow().loop_ref.unreference();
        this.0
    }

    #[qjs(rename = "setTimeout")]
    fn set_timeout(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        msecs: Opt<Value<'js>>,
        cb: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let idle = this.borrow().idle.clone();
        if !this.borrow().closed() {
            let progress = crate::timeout::session_progress(this.borrow().limits.as_ref());
            crate::timeout::set(&idle, progress, &ctx, this.0.clone(), msecs.0, cb.0)?;
        }
        Ok(this.0)
    }

    fn close(this: This<Class<'js, Self>>, ctx: Ctx<'js>, cb: Opt<Function<'js>>) -> Result<()> {
        if let Some(callback) = cb.0 {
            if this.borrow().closed.load(Ordering::Acquire) {
                callback.defer(())?;
                return Ok(());
            }
            Self::add_event_listener_str(this.0.clone(), &ctx, "close", callback, true, true)?;
        }
        this.borrow().idle.cancel();
        let tx = this.borrow().close_tx.clone();
        if let Some(tx) = tx {
            let _ = tx.send(false);
        }
        Ok(())
    }

    fn destroy(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        err: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let already = {
            let mut borrow = this.borrow_mut();
            borrow.idle.cancel();
            let prev = borrow.destroyed.swap(true, Ordering::AcqRel);
            borrow.loop_ref.unreference();
            if let Some(tx) = borrow.close_tx.take() {
                let _ = tx.send(true);
            }
            prev
        };
        if already {
            return Ok(this.0);
        }
        let pending = this.borrow_mut().pending_accept.take();
        let session = this.0.clone();
        let notify = move |ctx: Ctx<'js>| {
            if let Some(error) = err.0 {
                if !error.is_undefined()
                    && !error.is_null()
                    && session.borrow().has_listener_str("error")
                {
                    Self::emit_str(session.clone(), &ctx, "error", vec![error], false)?;
                }
            }
            Self::emit_str(session, &ctx, "close", vec![], false)
        };
        if let Some(pending) = pending {
            let socket = this.borrow().socket.clone();
            if let Some(socket) = socket.as_object() {
                if !socket.get::<_, bool>("destroyed")?
                    && !socket.get::<_, bool>("writableEnded")?
                {
                    if let Some(frames) = pending.rejection() {
                        let end: Function = socket.get("end")?;
                        end.call::<_, ()>((This(socket.clone()), frames))?;
                    }
                }
            }
            let callback = Function::new(ctx.clone(), rquickjs::function::OnceFn::new(notify))?;
            lexe_utils::ctx::next_tick(&ctx, callback.into_value(), ())?;
        } else {
            // Active streams must become unusable before destroy() returns.
            notify(ctx)?;
        }
        Ok(this.0)
    }
}

#[rquickjs::class]
pub struct Http2Server<'js> {
    emitter: EventEmitter<'js>,
    address: Value<'js>,
    close_tx: broadcast::Sender<()>,
    listening: Arc<AtomicBool>,
    loop_ref: Arc<EventLoopRef>,
    secure_context: Option<Arc<SecureContext>>,
    request_cert: bool,
    reject_unauthorized: bool,
    sni_registry: Option<Arc<std::sync::RwLock<SniRegistry>>>,
    timeout: Value<'js>,
}

unsafe impl<'js> rquickjs::JsLifetime<'js> for Http2Server<'js> {
    type Changed<'to> = Http2Server<'to>;
}

impl<'js> Trace<'js> for Http2Server<'js> {
    fn trace<'a>(&self, t: rquickjs::class::Tracer<'a, 'js>) {
        self.emitter.trace(t);
        self.address.trace(t);
        self.timeout.trace(t);
    }
}

impl<'js> Emitter<'js> for Http2Server<'js> {
    fn get_event_list(&self) -> Arc<std::sync::RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> Http2Server<'js> {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'js>, listener: Opt<Function<'js>>) -> Result<Class<'js, Self>> {
        let server = Self::alloc(ctx.clone(), None)?;
        if let Some(listener) = listener.0 {
            Self::add_event_listener_str(server.clone(), &ctx, "request", listener, false, false)?;
        }
        Ok(server)
    }

    pub fn address(&self) -> Value<'js> {
        self.address.clone()
    }

    #[qjs(get, enumerable)]
    pub fn listening(&self) -> bool {
        self.listening.load(Ordering::Relaxed)
    }

    pub fn close(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        callback: Opt<Function<'js>>,
    ) -> Result<Class<'js, Self>> {
        if let Some(callback) = callback.0 {
            Self::add_event_listener_str(this.0.clone(), &ctx, "close", callback, true, true)?;
        }
        let _ = this.borrow().close_tx.send(());
        Ok(this.0)
    }

    #[qjs(rename = "ref")]
    pub fn ref_cmd(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow().loop_ref.reference();
        this.0
    }

    #[qjs(rename = "unref")]
    pub fn unref_cmd(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow().loop_ref.unreference();
        this.0
    }

    #[qjs(rename = "setTimeout")]
    pub fn set_timeout(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        msecs: Opt<Value<'js>>,
        cb: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let callback = crate::timeout::callback(&ctx, cb.0)?;
        this.borrow_mut().timeout = msecs.0.unwrap_or_else(|| Value::new_undefined(ctx.clone()));
        if let Some(cb) = callback {
            Self::add_event_listener_str(this.0.clone(), &ctx, "timeout", cb, false, false)?;
        }
        Ok(this.0)
    }

    #[qjs(get)]
    fn timeout(&self) -> Value<'js> {
        self.timeout.clone()
    }
    #[qjs(set, rename = "timeout")]
    fn set_server_timeout(&mut self, ms: Value<'js>) {
        self.timeout = ms;
    }

    pub fn listen(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let mut port = 0u16;
        let mut host = "127.0.0.1".to_string();
        let mut callback = None;
        for arg in args.0 {
            if let Some(p) = arg.as_int() {
                port = p as u16;
            } else if let Some(s) = arg.as_string() {
                host = s.to_string()?;
            } else if let Some(f) = arg.as_function() {
                callback = Some(f.clone());
            } else if let Some(o) = arg.as_object() {
                if let Some(p) = o.get_optional::<_, u16>("port")? {
                    port = p;
                }
                if let Some(h) = o.get_optional::<_, String>("host")? {
                    host = h;
                }
            }
        }
        if let Some(callback) = callback {
            Self::add_event_listener_str(this.0.clone(), &ctx, "listening", callback, true, true)?;
        }
        let return_server = this.0.clone();
        let server = this.0.clone();
        let ctx2 = ctx.clone();
        let mut close = server.borrow().close_tx.subscribe();
        let listen_loop_ref = server.borrow().loop_ref.clone();
        listen_loop_ref.reference();
        let secure_context = server.borrow().secure_context.clone();
        let request_cert = server.borrow().request_cert;
        let reject_unauthorized = server.borrow().reject_unauthorized;
        let sni_registry = server.borrow().sni_registry.clone();

        // Numeric addresses need no DNS. Publish the ephemeral port before
        // listen() returns while delivering the listening event asynchronously.
        let bound = host.parse::<std::net::IpAddr>().ok().map(|ip| {
            let listener = std::net::TcpListener::bind((ip, port))?;
            listener.set_nonblocking(true)?;
            TcpListener::from_std(listener)
        });
        if let Some(Ok(listener)) = &bound {
            Self::set_bound_address(&ctx, &server, listener)?;
        }
        ctx.spawn_exit_simple(async move {
            let binding = match bound {
                Some(result) => result,
                None => TcpListener::bind((host.as_str(), port)).await,
            };
            let listener = match binding {
                Ok(listener) => listener,
                Err(err) => {
                    listen_loop_ref.unreference();
                    let cause = Exception::from_message(ctx2.clone(), &err.to_string())?;
                    if err.kind() == std::io::ErrorKind::AddrInUse {
                        cause.set("code", "EADDRINUSE")?;
                    }
                    return Self::emit_str(server, &ctx2, "error", vec![cause.into_value()], false);
                }
            };
            if !server.borrow().listening() {
                Self::set_bound_address(&ctx2, &server, &listener)?;
            }
            Self::emit_str(server.clone(), &ctx2, "listening", vec![], false)?;
            let mut accept_backoff = AcceptBackoff::new();
            // A receiver lives for each accepted transport, including its
            // handshake and final writes. Dropping it also covers errors.
            let (sessions, _) = watch::channel(());
            loop {
                if !event_loop::keeps_event_loop_alive(&listen_loop_ref) {
                    break;
                }
                tokio::select! {
                    _ = event_loop::wait_until_io_unref(listen_loop_ref.clone()) => break,
                    _ = close.recv() => break,
                    accepted = listener.accept() => {
                        let (tcp, _) = match accepted {
                            Ok(pair) => {
                                accept_backoff.reset();
                                pair
                            },
                            Err(err) => match classify_accept_error(&err) {
                                AcceptErrorAction::IgnoreAndContinue => continue,
                                AcceptErrorAction::BackoffAndRetry => {
                                    let delay = accept_backoff.next_delay("http2.Server", &err);
                                    tokio::select! {
                                        _ = event_loop::wait_until_io_unref(listen_loop_ref.clone()) => break,
                                        _ = close.recv() => break,
                                        _ = tokio::time::sleep(delay) => continue,
                                    }
                                },
                                AcceptErrorAction::Fatal => break,
                            },
                        };
                        let ctx3 = ctx2.clone();
                        let srv = server.clone();
                        let tls_ctx = secure_context.clone();
                        let sni = sni_registry.clone();
                        let opts = server_options(&ctx2, &srv, None)?;
                        let ctx4 = ctx3.clone();
                        let active = sessions.subscribe();
                        ctx3.spawn_exit_simple(async move {
                            let _active = active;
                            serve_connection(
                                ctx4,
                                srv,
                                tcp,
                                tls_ctx,
                                request_cert,
                                reject_unauthorized,
                                sni,
                                opts,
                            )
                            .await
                        });
                    }
                }
            }
            drop(listener);
            server
                .borrow()
                .listening
                .store(false, Ordering::Relaxed);
            listen_loop_ref.unreference();
            sessions.closed().await;
            Self::emit_str(server, &ctx2, "close", vec![], false)?;
            Ok(())
        });
        Ok(return_server)
    }
}

impl<'js> Http2Server<'js> {
    fn set_bound_address(
        ctx: &Ctx<'js>,
        server: &Class<'js, Self>,
        listener: &TcpListener,
    ) -> Result<()> {
        let addr = listener
            .local_addr()
            .map_err(|e| Exception::throw_message(ctx, &e.to_string()))?;
        let address = Object::new(ctx.clone())?;
        address.set("address", addr.ip().to_string())?;
        address.set("port", addr.port())?;
        address.set("family", if addr.is_ipv4() { "IPv4" } else { "IPv6" })?;
        let mut state = server.borrow_mut();
        state.address = address.into_value();
        state.listening.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn alloc(
        ctx: Ctx<'js>,
        secure: Option<(Arc<SecureContext>, bool, bool)>,
    ) -> Result<Class<'js, Self>> {
        let (secure_context, request_cert, reject_unauthorized, sni_registry) = match secure {
            Some((ctx, req, rej)) => (
                Some(ctx),
                req,
                rej,
                Some(Arc::new(std::sync::RwLock::new(SniRegistry::new()))),
            ),
            None => (None, false, true, None),
        };
        let (close_tx, _) = broadcast::channel(1);
        let rt_ptr = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        let rt_key = event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
        let loop_ref = EventLoopRef::new_unreferenced(rt_key);
        let server = Class::instance(
            ctx.clone(),
            Self {
                emitter: EventEmitter::new(),
                address: Undefined.into_value(ctx.clone()),
                close_tx,
                listening: Arc::new(AtomicBool::new(false)),
                loop_ref,
                secure_context,
                request_cert,
                reject_unauthorized,
                sni_registry,
                timeout: Value::new_int(ctx.clone(), 0),
            },
        )?;
        let accept = Function::new(ctx.clone(), accept_socket)?;
        Self::add_event_listener_str(server.clone(), &ctx, "connection", accept, false, false)?;
        Ok(server)
    }
}

enum H2Responder {
    Stream(h2::server::SendResponse<Bytes>),
    Pushed(h2::server::SendPushedResponse<Bytes>),
}

impl H2Responder {
    fn send_response(
        &mut self,
        resp: HttpResponse<()>,
        end_stream: bool,
    ) -> std::result::Result<h2::SendStream<Bytes>, h2::Error> {
        match self {
            Self::Stream(r) => r.send_response(resp, end_stream),
            Self::Pushed(p) => p.send_response(resp, end_stream),
        }
    }

    fn push_request(
        &mut self,
        req: http::Request<()>,
    ) -> std::result::Result<h2::server::SendPushedResponse<Bytes>, h2::Error> {
        match self {
            Self::Stream(r) => r.push_request(req),
            Self::Pushed(_) => Err(h2::Reason::PROTOCOL_ERROR.into()),
        }
    }

    fn send_reset(&mut self, reason: h2::Reason) {
        match self {
            Self::Stream(r) => r.send_reset(reason),
            Self::Pushed(p) => p.send_reset(reason),
        }
    }
}

fn build_h2_response_head(status: u16, headers: http::HeaderMap) -> HttpResponse<()> {
    let mut response = HttpResponse::new(());
    *response.status_mut() =
        http::StatusCode::from_u16(status).unwrap_or(http::StatusCode::INTERNAL_SERVER_ERROR);
    *response.headers_mut() = headers;
    response
}

fn spawn_pushed_respond(
    pushed: h2::server::SendPushedResponse<Bytes>,
    push_rx: mpsc::UnboundedReceiver<ServerStreamMsg>,
    done_tx: oneshot::Sender<Option<u32>>,
) {
    let fut: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> =
        Box::pin(async move {
            let (_, _, reset) = drive_server_respond(H2Responder::Pushed(pushed), push_rx).await;
            let _ = done_tx.send(reset);
        });
    tokio::spawn(fut);
}

async fn drive_server_respond(
    mut responder: H2Responder,
    mut server_rx: mpsc::UnboundedReceiver<ServerStreamMsg>,
) -> (u16, u64, Option<u32>) {
    let mut send_stream: Option<h2::SendStream<Bytes>> = None;
    let mut resp_status = 200u16;
    let mut bytes_sent = 0u64;

    loop {
        // A GET may already have delivered its request EOF. Continue
        // observing peer resets while the handler is preparing a response.
        let msg = tokio::select! {
            msg = server_rx.recv() => match msg { Some(msg) => msg, None => break },
            reset = std::future::poll_fn(|cx| match &mut send_stream {
                Some(stream) => stream.poll_reset(cx),
                None => match &mut responder {
                    H2Responder::Stream(r) => r.poll_reset(cx),
                    H2Responder::Pushed(r) => r.poll_reset(cx),
                },
            }) => {
                let reason = reset.unwrap_or_else(|err| err.reason().unwrap_or(h2::Reason::CANCEL));
                return (resp_status, bytes_sent, Some(reason.into()));
            },
        };
        match msg {
            ServerStreamMsg::Informational(response) => {
                if let H2Responder::Stream(sender) = &mut responder {
                    if let Err(err) = sender.send_informational(response) {
                        return (
                            resp_status,
                            bytes_sent,
                            Some(err.reason().unwrap_or(h2::Reason::INTERNAL_ERROR).into()),
                        );
                    }
                }
            },
            ServerStreamMsg::Head {
                status,
                headers,
                order,
                end_stream,
            } => {
                if send_stream.is_none() {
                    resp_status = status;
                    let mut resp = build_h2_response_head(status, headers);
                    if let Some(fields) = order {
                        resp.extensions_mut().insert(fields);
                    }
                    match responder.send_response(resp, end_stream) {
                        Ok(s) => {
                            if end_stream {
                                break;
                            }
                            send_stream = Some(s);
                        },
                        Err(e) => {
                            return (
                                resp_status,
                                bytes_sent,
                                Some(e.reason().unwrap_or(h2::Reason::CANCEL).into()),
                            )
                        },
                    }
                }
            },
            ServerStreamMsg::Data(bytes) => {
                let len = bytes.len() as u64;
                if let Some(ref mut s) = send_stream {
                    if let Err(reason) = bytes.send(s, false).await {
                        return (resp_status, bytes_sent, Some(reason.into()));
                    }
                    bytes_sent += len;
                }
            },
            ServerStreamMsg::End { body, trailers } => {
                if let Some(ref mut s) = send_stream {
                    let has_trailers = !trailers.is_empty();
                    let result = match body {
                        Some(data) => {
                            let len = data.len() as u64;
                            if let Err(reason) = data.send(s, !has_trailers).await {
                                return (resp_status, bytes_sent, Some(reason.into()));
                            }
                            bytes_sent += len;
                            Ok(())
                        },
                        _ if !has_trailers => s.send_data(Bytes::new(), true),
                        _ => Ok(()),
                    };
                    let result = result.and_then(|()| {
                        if has_trailers {
                            s.send_trailers(trailers)
                        } else {
                            Ok(())
                        }
                    });
                    if let Err(e) = result {
                        return (
                            resp_status,
                            bytes_sent,
                            Some(e.reason().unwrap_or(h2::Reason::CANCEL).into()),
                        );
                    }
                }
                break;
            },
            ServerStreamMsg::PushPromise {
                request,
                header_pairs: _,
                reply_tx,
            } => match responder.push_request(request) {
                Ok(pushed) => {
                    let (push_tx, push_rx) = mpsc::unbounded_channel();
                    let (done_tx, done_rx) = oneshot::channel();
                    let stream_id = pushed.stream_id().as_u32();
                    spawn_pushed_respond(pushed, push_rx, done_tx);
                    let _ = reply_tx.send(Ok((push_tx, done_rx, stream_id)));
                },
                Err(e) => {
                    let _ = reply_tx.send(Err(e.to_string()));
                },
            },
            ServerStreamMsg::ResetAfterWrite(body, code, pending) => {
                if let Some(ref mut stream) = send_stream {
                    // send_reset discards queued HEADERS and DATA. Wait for
                    // the final slice to leave h2, or the peer to cancel it.
                    if !body.is_empty() {
                        let _ = send_h2_bytes(stream, &body, false).await;
                    }
                    drop(body);
                    tokio::select! {
                        _ = pending.wait_empty() => stream.send_reset(code.into()),
                        _ = std::future::poll_fn(|cx| stream.poll_reset(cx)) => {},
                    }
                } else {
                    responder.send_reset(code.into());
                }
                break;
            },
            ServerStreamMsg::Reset(code) => {
                let reason = h2::Reason::from(code);
                if let Some(ref mut s) = send_stream {
                    s.send_reset(reason);
                } else {
                    responder.send_reset(reason);
                }
                break;
            },
        }
    }

    (resp_status, bytes_sent, None)
}

#[allow(clippy::too_many_arguments)]
async fn serve_connection<'js>(
    ctx: Ctx<'js>,
    server: Class<'js, Http2Server<'js>>,
    tcp: tokio::net::TcpStream,
    secure_context: Option<Arc<SecureContext>>,
    request_cert: bool,
    reject_unauthorized: bool,
    sni_registry: Option<Arc<std::sync::RwLock<SniRegistry>>>,
    options: Object<'js>,
) -> Result<()> {
    let (close_tx, close_rx) = mpsc::unbounded_channel();
    if let Some(context) = secure_context {
        let sni_registry =
            sni_registry.unwrap_or_else(|| Arc::new(std::sync::RwLock::new(SniRegistry::new())));
        let selected_local_cert = Arc::new(Mutex::new(None));
        let accept_opts = AcceptOptions {
            session_timeout: lexe_tls::backend::DEFAULT_SESSION_TIMEOUT,
            context: (*context).clone(),
            request_cert,
            reject_unauthorized,
            timeout: Some(Duration::from_secs(120)),
            sni_registry,
            selected_local_cert,
            server_state: None,
            chosen_alpn: None,
        };
        let tls_stream = match accept(tcp, accept_opts).await {
            Ok(stream) => stream,
            Err(e) => {
                if server.borrow().has_listener_str("tlsClientError") {
                    let err = Exception::from_message(ctx.clone(), &e.to_string())?;
                    Http2Server::emit_str(
                        server,
                        &ctx,
                        "tlsClientError",
                        vec![err.into_value()],
                        false,
                    )?;
                }
                return Ok(());
            },
        };
        if lexe_tls::backend::server_alpn(&tls_stream) != Some(b"h2") {
            return Err(Exception::throw_message(
                &ctx,
                "TLS connection did not negotiate HTTP/2 (ALPN h2)",
            ));
        }
        let session = ServerHttp2Session::alloc(
            ctx.clone(),
            Undefined.into_value(ctx.clone()),
            true,
            Some("h2".into()),
            close_tx,
            true,
        )?;
        let idle = session.borrow().idle.clone();
        let control = Control::new(&ctx, &session, Some(&options), true, idle)?;
        let owner = publish_session(&ctx, server, &session, &control)?;
        serve_h2_io(ctx, Some(owner), session, tls_stream, close_rx, control).await
    } else {
        let session = ServerHttp2Session::alloc(
            ctx.clone(),
            Undefined.into_value(ctx.clone()),
            false,
            None,
            close_tx,
            true,
        )?;
        let idle = session.borrow().idle.clone();
        let control = Control::new(&ctx, &session, Some(&options), true, idle)?;
        let owner = publish_session(&ctx, server, &session, &control)?;
        serve_h2_io(ctx, Some(owner), session, tcp, close_rx, control).await
    }
}

struct SessionServer<'js> {
    server: Class<'js, Http2Server<'js>>,
    closing: broadcast::Receiver<()>,
}

// Node installs its connection listener first. Publish the session before
// later socket listeners run, even if the peer has sent no preface yet.
fn publish_session<'js>(
    ctx: &Ctx<'js>,
    server: Class<'js, Http2Server<'js>>,
    session: &Class<'js, ServerHttp2Session<'js>>,
    control: &Control<'js>,
) -> Result<SessionServer<'js>> {
    // A session listener may synchronously call server.close().
    let closing = server.borrow().close_tx.subscribe();
    session.borrow_mut().limits = Some(control.limits.clone());
    control.connected()?;
    let timeout = server.borrow().timeout.clone();
    let timeout = if let Some(big) = timeout.as_big_int() {
        big.clone().to_i64()?.max(0) as u64
    } else {
        timeout.as_number().unwrap_or(0.0) as u64
    }
    .min(i32::MAX as u64);
    if timeout > 0 {
        let target = session.clone();
        let listener = server.clone();
        let context = ctx.clone();
        let progress = crate::timeout::session_progress(session.borrow().limits.as_ref());
        session
            .borrow()
            .idle
            .arm_with_progress(ctx, timeout, progress, move || {
                if target.borrow().has_listener_str("timeout") {
                    ServerHttp2Session::emit_str(target, &context, "timeout", vec![], false)
                } else if listener.borrow().has_listener_str("timeout") {
                    Http2Server::emit_str(
                        listener,
                        &context,
                        "timeout",
                        vec![target.into_value()],
                        false,
                    )
                } else {
                    ServerHttp2Session::destroy(This(target), context, Opt(None)).map(|_| ())
                }
            });
    }
    Http2Server::emit_str(
        server.clone(),
        ctx,
        "session",
        vec![session.clone().into_value()],
        false,
    )?;
    Ok(SessionServer { server, closing })
}

async fn serve_h2_io<'js, IO>(
    ctx: Ctx<'js>,
    owner: Option<SessionServer<'js>>,
    session: Class<'js, ServerHttp2Session<'js>>,
    io: IO,
    mut close_rx: mpsc::UnboundedReceiver<bool>,
    mut control: Control<'js>,
) -> Result<()>
where
    IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let builder = control.server_builder();
    let mut transport = control.wrap(io);
    transport.split_frames =
        session.borrow().activity.is_duplex() && control.padding != h2::ext::Padding::None;
    let (server, mut srv_close_rx) = if let Some(owner) = owner {
        (Some(owner.server), Some(owner.closing))
    } else {
        // performServerHandshake() has no server and can be called on a
        // socket whose connect event is still pending.
        session.borrow_mut().limits = Some(control.limits.clone());
        control.connected()?;
        (None, None)
    };

    // Until the peer sends a preface there is no h2 connection to poll.
    // Still honor session timeouts, close() and an early server shutdown.
    let loop_ref = session.borrow().loop_ref.clone();
    let activity = session.borrow().activity.clone();
    let mut connection = match tokio::select! {
        biased;
        _ = close_rx.recv() => { finish_server_session(&ctx, &session); return Ok(()); },
        _ = async {
            match srv_close_rx.as_mut() {
                Some(rx) => { let _ = rx.recv().await; }
                None => std::future::pending().await,
            }
        } => { finish_server_session(&ctx, &session); return Ok(()); },
        result = builder.handshake::<_, Bytes>(&mut transport) => result,
        idle = activity.idle(&ctx, loop_ref.clone()) => { finish_server_session(&ctx, &session); return idle; },
    } {
        Ok(conn) => conn,
        Err(e) => {
            let msg = e.to_string();
            let error = Exception::from_message(ctx.clone(), &msg)?;
            error.set("code", "ERR_HTTP2_ERROR")?;
            let err_val = error.into_value();
            if session.borrow().has_listener_str("error") {
                let _ = ServerHttp2Session::emit_str(
                    session.clone(),
                    &ctx,
                    "error",
                    vec![err_val.clone()],
                    false,
                );
            }
            if let Some(ref srv) = server {
                if srv.borrow().has_listener_str("sessionError") {
                    let _ = Http2Server::emit_str(
                        srv.clone(),
                        &ctx,
                        "sessionError",
                        vec![err_val.clone(), session.clone().into_value()],
                        false,
                    );
                }
            }
            finish_server_session(&ctx, &session);
            // A peer can disconnect before the HTTP/2 connection preface.
            // Do not promote a server's sessionError to a process failure.
            if server.is_some() {
                return Ok(());
            }
            return Err(ctx.throw(err_val));
        },
    };

    // Duplex adapters already receive their own JS 'end'. Only the native
    // transport handoff bypasses the socket's usual EOF notification.
    let socket = session.borrow().socket.clone();
    let on_eof = if !activity.is_duplex() {
        socket
            .as_object()
            .and_then(|s| s.get::<_, Function>("_onEof").ok())
    } else {
        None
    };
    if on_eof.is_some() {
        control.watch_peer_end();
    }
    let mut flushing_peer_end = false;
    connection.set_padding(control.padding);
    let mut graceful_closing = false;
    let mut sent_goaway = false;
    let (readers, _) = watch::channel(());

    loop {
        control.deliver()?;
        if let Some((id, reason, data)) = control.goaway() {
            connection.send_goaway(id, reason, data);
            graceful_closing = true;
            sent_goaway = true;
        }
        if let Some(window) = control.target_change() {
            connection.set_target_window_size(window);
        }
        control.submit(|window| connection.queue_initial_window_size(window));
        tokio::select! {
            // A close requested by a response callback must enqueue GOAWAY
            // before the connection flushes the last response.
            biased;
            _ = control.ready() => {},
            _ = async {
                if let Some(ref mut rx) = srv_close_rx {
                    let _ = rx.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            }, if srv_close_rx.is_some() && !graceful_closing && !control.settings_queued() => {
                graceful_closing = true;
                // Preserve in-flight responses. An idle connection only needs
                // the final GOAWAY. Starting h2's two-stage shutdown here
                // also sends a round-trip PING visible to the application.
                if connection.has_streams() {
                    connection.graceful_shutdown();
                } else {
                    connection.abrupt_shutdown(h2::Reason::NO_ERROR);
                }
            }
            close_cmd = close_rx.recv(), if !sent_goaway => {
                match close_cmd {
                    Some(true) | None => break,
                    Some(false) if graceful_closing => {},
                    Some(false) => {
                        graceful_closing = true;
                        connection.graceful_shutdown();
                    }
                }
            }
            accepted = std::future::poll_fn(|cx| match connection.poll_accept(cx) {
                Poll::Ready(result) => Poll::Ready(Some(result)),
                Poll::Pending if control.peer_end_pending() => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            }) => {
                control.deliver()?;
                let Some(accepted) = accepted else {
                    if !flushing_peer_end {
                        // All complete requests have been dispatched. Queue a
                        // marker behind their writers on the JS runtime. The
                        // next poll_accept flushes synchronous responses before
                        // h2 sees EOF, without waiting on unfinished handlers.
                        flushing_peer_end = true;
                        let (tx, rx) = oneshot::channel();
                        ctx.spawn(async move { let _ = tx.send(()); });
                        let _ = rx.await;
                    } else {
                        control.resume_peer_end();
                        if let Some(on_eof) = &on_eof {
                            on_eof.call::<_, ()>((This(socket.clone()),))?;
                        }
                    }
                    continue;
                };
                match accepted {
                    Some(Ok((request, respond))) => {
                        if session.borrow().destroyed.load(Ordering::Acquire) { continue; }
                        dispatch_stream(
                            &ctx,
                            server.as_ref(),
                            &session,
                            request,
                            respond,
                            readers.subscribe(),
                        )?;
                    }
                    Some(Err(e)) => {
                        let msg = e.to_string();
                        if session.borrow().has_listener_str("error") {
                            if let Ok(err) = Exception::from_message(ctx.clone(), &msg) {
                                let _ = ServerHttp2Session::emit_str(
                                    session.clone(),
                                    &ctx,
                                    "error",
                                    vec![err.into_value()],
                                    false,
                                );
                            }
                        }
                        break;
                    }
                    None => {
                        drop(connection);
                        if graceful_closing {
                            transport.drain_uploads().await;
                        }
                        // The peer can close after the response while DATA is
                        // still queued behind a backpressured request sink.
                        // Session 'close' cancels readers, so deliver it last.
                        readers.send_replace(());
                        readers.closed().await;
                        break;
                    },
                }
            }
            idle = activity.idle(&ctx, loop_ref.clone()), if !sent_goaway => { idle?; break; },
        }
    }

    control.report(&ctx)?;
    if flushing_peer_end {
        // _onEof queued the JS end and socket close notifications. Let
        // those jobs run before publishing the normal session close.
        let finish = Function::new(
            ctx.clone(),
            rquickjs::function::OnceFn::new(move |ctx: Ctx<'js>| {
                finish_server_session(&ctx, &session)
            }),
        )?;
        lexe_utils::ctx::enqueue_host_job(ctx, finish, true)?;
    } else {
        finish_server_session(&ctx, &session);
    }
    Ok(())
}

fn finish_server_session<'js>(ctx: &Ctx<'js>, session: &Class<'js, ServerHttp2Session<'js>>) {
    let already = {
        let mut borrow = session.borrow_mut();
        borrow.idle.cancel();
        let prev = borrow.destroyed.swap(true, Ordering::AcqRel);
        if !prev {
            borrow.closed.store(true, Ordering::Release);
        }
        borrow.close_tx = None;
        borrow.loop_ref.unreference();
        prev
    };
    if !already {
        let _ = ServerHttp2Session::emit_str(session.clone(), ctx, "close", vec![], false);
    }
}

fn dispatch_stream<'js>(
    ctx: &Ctx<'js>,
    server: Option<&Class<'js, Http2Server<'js>>>,
    session: &Class<'js, ServerHttp2Session<'js>>,
    request: http::Request<h2::RecvStream>,
    mut respond: h2::server::SendResponse<Bytes>,
    mut reader: watch::Receiver<()>,
) -> Result<()> {
    let (parts, mut recv) = request.into_parts();
    let perf_start_ms = perf::has_observers(perf::rt_key_for_ctx(ctx), PerfEntryKind::Http2)
        .then(time::monotonic_elapsed_ms);
    let perf_method = parts.method.to_string();
    let perf_url = parts.uri.to_string();

    let method = parts.method.to_string();
    let path = parts
        .uri
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".into());
    let scheme = parts
        .uri
        .scheme_str()
        .unwrap_or_else(|| {
            if session.borrow().encrypted {
                "https"
            } else {
                "http"
            }
        })
        .to_string();
    let authority = parts
        .uri
        .authority()
        .map(|a| a.as_str().to_string())
        .unwrap_or_default();
    let protocol = parts
        .extensions
        .get::<h2::ext::Protocol>()
        .map(|p| p.as_str());
    let order = parts
        .extensions
        .get::<h2::ext::PseudoOrder>()
        .copied()
        .unwrap_or_default();
    let mut raw = Vec::new();
    for key in order.names() {
        let value = match key {
            ":method" => method.as_str(),
            ":scheme" => scheme.as_str(),
            ":authority" => authority.as_str(),
            ":path" => path.as_str(),
            ":protocol" => protocol.unwrap_or_default(),
            _ => continue,
        };
        raw.push(key.to_owned());
        raw.push(value.to_owned());
    }
    if let Some(limits) = &session.borrow().limits {
        if !limits.accepts(
            &parts.headers,
            raw.len() / 2,
            raw.iter().map(String::len).sum(),
        ) {
            respond.send_reset(h2::Reason::ENHANCE_YOUR_CALM);
            return Ok(());
        }
    }
    let strict = crate::headers::strict(session)?;
    let (headers, raw) =
        crate::headers::decode(ctx, &parts.headers, strict, raw, parts.extensions.get())?;
    for name in order.names().enumerate() {
        headers.set(name.1, raw[name.0 * 2 + 1].as_str())?;
    }
    let (server_tx, server_rx) = mpsc::unbounded_channel();
    let stream =
        Http2Stream::new_server_stream(ctx, method, path, scheme, authority, headers, server_tx)?;

    stream.borrow_mut().session_idle = session.borrow().idle.clone();
    stream.borrow().activity();
    Http2Stream::initialize(
        &stream,
        ctx,
        session.clone().into_inner(),
        Some(recv.stream_id().as_u32()),
        None,
    )?;
    let raw = raw.into_js(ctx)?;
    stream.set(
        rquickjs::Symbol::new_global(ctx.clone(), crate::headers::RAW)?,
        raw.clone(),
    )?;
    let stream_headers = stream.borrow().headers.clone();
    stream.set("endAfterHeaders", recv.is_end_stream())?;
    let flags_val = (if recv.is_end_stream() { 5i32 } else { 4 }).into_js(ctx)?;
    // Drive response and upload in the same task. In-memory transports
    // have no referenced OS handle to wait for a separate writer task.
    let send = drive_server_respond(H2Responder::Stream(respond), server_rx);

    let dispatched = (|| -> Result<()> {
        let _scope = Http2Stream::enter(&stream, ctx)?;
        let args = vec![
            stream.clone().into_value(),
            stream_headers.into_value(),
            flags_val,
            raw,
        ];
        ServerHttp2Session::emit_str(session.clone(), ctx, "stream", args.clone(), false)?;
        if let Some(srv) = server {
            Http2Server::emit_str(srv.clone(), ctx, "stream", args, false)?;
        }
        let receiver = match server {
            Some(srv) => srv
                .get::<_, Option<Object>>(rquickjs::Symbol::new_global(
                    ctx.clone(),
                    "lexe.http2.server",
                )?)?
                .unwrap_or_else(|| srv.clone().into_inner()),
            None => session.clone().into_inner(),
        };
        let options = server
            .map(|srv| server_options(ctx, srv, None))
            .transpose()?;
        crate::compat::wrap_request_response(ctx, stream.clone(), options, receiver)?;
        Ok(())
    })()
    .catch(ctx);
    if let Err(err) = dispatched {
        // Reset only this stream. A process-level exception handler may
        // recover and keep using the rest of the session.
        let reset = Http2Stream::handler_failed(&stream, ctx);
        ctx.spawn_exit_simple(async move {
            send.await;
            Ok(())
        });
        lexe_context::report_callback_error(ctx, err);
        return reset;
    }

    let ctx_s = ctx.clone();
    ctx.spawn_exit_simple(async move {
        let deliver = async {
            let receive = pump_h2_recv_stream(&ctx_s, &stream, &mut recv, None);
            tokio::pin!(receive);
            tokio::pin!(send);
            // A paused upload is waiting for JS demand, but the transport
            // still observes RST_STREAM and flow-control failures.
            let (bytes_read, (resp_status, bytes_sent, reset)) = tokio::select! {
                biased;
                read = &mut receive => (read?.0, send.await),
                outcome = &mut send => {
                    (if outcome.2.is_some() { 0 } else { receive.await?.0 }, outcome)
                }
            };
            if let Some(code) = reset {
                Http2Stream::reset_by_peer(&stream, &ctx_s, code)?;
            } else {
                Http2Stream::complete(&stream, &ctx_s)?;
                Http2Stream::wait_for_delivery(&stream).await;
            }
            Ok::<_, rquickjs::Error>((bytes_read, resp_status, bytes_sent))
        };
        tokio::pin!(deliver);
        let (bytes_read, resp_status, bytes_sent) = tokio::select! {
            result = &mut deliver => result?,
            _ = reader.changed() => {
                // An abandoned request or unfinished response needs the
                // session's close notification to release its pending I/O.
                if !Http2Stream::has_request_consumer(&stream)? {
                    drop(reader);
                }
                deliver.await?
            }
        };

        if let Some(start_ms) = perf_start_ms {
            let dur = (time::monotonic_elapsed_ms() - start_ms).max(0.0);
            perf::emit_node_entry(
                &ctx_s,
                PerfEntryKind::Http2,
                "Http2Stream",
                start_ms,
                dur,
                |ctx| {
                    let detail = Object::new(ctx.clone())?;
                    detail.set("bytesRead", bytes_read as f64)?;
                    detail.set("bytesWritten", bytes_sent as f64)?;
                    let req_obj = Object::new(ctx.clone())?;
                    req_obj.set("method", perf_method.as_str())?;
                    req_obj.set("url", perf_url.as_str())?;
                    let res_obj = Object::new(ctx.clone())?;
                    res_obj.set("statusCode", resp_status)?;
                    detail.set("req", req_obj)?;
                    detail.set("res", res_obj)?;
                    Ok(detail.into_value())
                },
            );
        }

        Ok(())
    });

    Ok(())
}

enum HandshakeSocket<'js> {
    Duplex,
    Tls(Class<'js, TlsSocket<'js>>),
    Net(Class<'js, NetSocket<'js>>),
}

fn accept_socket<'js>(
    ctx: Ctx<'js>,
    server: This<Class<'js, Http2Server<'js>>>,
    socket: Value<'js>,
) -> Result<()> {
    let options = server_options(&ctx, &server, None)?;
    start_handshake(
        ctx,
        socket,
        Opt(Some(options.into_value())),
        Opt(None),
        Some(server.0),
    )?;
    Ok(())
}

pub fn perform_server_handshake_impl<'js>(
    ctx: Ctx<'js>,
    socket: Value<'js>,
    options: Opt<Value<'js>>,
    listener: Opt<Value<'js>>,
) -> Result<Class<'js, ServerHttp2Session<'js>>> {
    start_handshake(ctx, socket, options, listener, None)
}

fn start_handshake<'js>(
    ctx: Ctx<'js>,
    socket: Value<'js>,
    options: Opt<Value<'js>>,
    listener: Opt<Value<'js>>,
    server: Option<Class<'js, Http2Server<'js>>>,
) -> Result<Class<'js, ServerHttp2Session<'js>>> {
    if !socket.is_object() || socket.is_null() {
        let err = Exception::from_message(
            ctx.clone(),
            "The \"socket\" argument must be of type object",
        )?;
        let _ = err.as_object().set("code", "ERR_INVALID_ARG_TYPE");
        return Err(ctx.throw(err.into()));
    }

    let handle_val = socket
        .as_object()
        .and_then(|o| o.get::<_, Option<Value>>("_handle").ok().flatten())
        .unwrap_or_else(|| socket.clone());

    let (target, encrypted, wait_event) =
        if let Ok(tls_cls) = Class::<TlsSocket>::from_value(&handle_val) {
            let wait = tls_cls
                .borrow()
                .secure_connecting()
                .then_some("secureConnect");
            (HandshakeSocket::Tls(tls_cls), true, wait)
        } else if let Ok(net_cls) = Class::<NetSocket>::from_value(&handle_val) {
            let wait = (net_cls.borrow().ready_state() == "opening").then_some("connect");
            (HandshakeSocket::Net(net_cls), false, wait)
        } else {
            (HandshakeSocket::Duplex, false, None)
        };

    // take_transport atomically transfers the JS readable prefix and
    // the native halves. Reading the prefix here would emit duplicate data.
    match &target {
        HandshakeSocket::Duplex => {},
        HandshakeSocket::Tls(handle) => {
            TlsSocket::pause_reading(This(handle.clone()));
        },
        HandshakeSocket::Net(handle) => {
            NetSocket::pause_reading(This(handle.clone()));
        },
    }

    let mut opts_obj = None;
    let mut request_listener = None;
    if let Some(opt_val) = options.0 {
        if opt_val.is_function() {
            request_listener = opt_val.into_function();
        } else if let Some(obj) = opt_val.as_object() {
            opts_obj = Some(obj.clone());
        }
    }
    if request_listener.is_none() {
        if let Some(fn_val) = listener.0 {
            if fn_val.is_function() {
                request_listener = fn_val.into_function();
            }
        }
    }

    let mut ready_rx: Option<oneshot::Receiver<std::result::Result<(), String>>> = None;
    if let Some(ev_name) = wait_event {
        if let Some(sock_obj) = socket.as_object() {
            if let Ok(once_fn) = sock_obj.get::<_, Function>("once") {
                let (tx, rx) = oneshot::channel();
                let slot = Arc::new(Mutex::new(Some(tx)));
                let slot_ok = slot.clone();
                let on_ready = Function::new(ctx.clone(), move || {
                    if let Some(tx) = slot_ok.lock().unwrap().take() {
                        let _ = tx.send(Ok(()));
                    }
                })?;
                let slot_err = slot;
                let on_err = Function::new(ctx.clone(), move |err: Opt<Value<'js>>| {
                    let msg = err
                        .0
                        .and_then(|v| {
                            v.as_object()
                                .and_then(|o| o.get::<_, String>("message").ok())
                        })
                        .unwrap_or_else(|| "Socket error during HTTP/2 server handshake".into());
                    if let Some(tx) = slot_err.lock().unwrap().take() {
                        let _ = tx.send(Err(msg));
                    }
                })?;
                let _ = once_fn.call::<_, ()>((This(sock_obj.clone()), ev_name, on_ready));
                let _ = once_fn.call::<_, ()>((This(sock_obj.clone()), "error", on_err));
                ready_rx = Some(rx);
            }
        }
    }

    let (close_tx, close_rx) = mpsc::unbounded_channel();
    let session = ServerHttp2Session::alloc(
        ctx.clone(),
        socket,
        encrypted,
        encrypted.then(|| "h2".to_string()),
        close_tx,
        true,
    )?;
    let idle = session.borrow().idle.clone();
    let control = Control::new(&ctx, &session, opts_obj.as_ref(), true, idle)?;
    if let Some(fn_listener) = request_listener {
        ServerHttp2Session::add_event_listener_str(
            session.clone(),
            &ctx,
            "request",
            fn_listener,
            false,
            false,
        )?;
    }

    let server = server
        .map(|srv| {
            session.borrow_mut().pending_accept = Some(control.pending_accept());
            publish_session(&ctx, srv, &session, &control)
        })
        .transpose()?;
    let session_out = session.clone();
    let ctx2 = ctx.clone();
    let accepted = server.is_some();
    let handoff = async move {
        if accepted {
            if session.borrow().destroyed() {
                return Ok(());
            }
            // A later connection listener can still reject the socket.
            // Preserve an in-flight end(data) and let socket close retire the
            // session instead of stealing the transport from the writer.
            let socket = session.borrow().socket.clone();
            if let Some(socket) = socket.as_object() {
                if socket.get::<_, bool>("destroyed")? {
                    finish_server_session(&ctx2, &session);
                    return Ok(());
                }
                if socket.get::<_, bool>("writableEnded")? {
                    let resume: Function = socket.get("resume")?;
                    resume.call::<_, ()>((This(socket.clone()),))?;
                    return Ok(());
                }
            }
            session.borrow_mut().pending_accept = None;
        }
        if let Some(rx) = ready_rx {
            match rx.await {
                Ok(Ok(())) => {},
                Ok(Err(msg)) => {
                    finish_server_session(&ctx2, &session);
                    return Err(Exception::throw_message(&ctx2, &msg));
                },
                Err(_) => {
                    finish_server_session(&ctx2, &session);
                    return Err(Exception::throw_message(
                        &ctx2,
                        "Socket closed before HTTP/2 handshake",
                    ));
                },
            }
        }
        match target {
            HandshakeSocket::Duplex => {
                let socket = session.borrow().socket.clone();
                let (io, listeners) = crate::duplex::DuplexIo::attach(&ctx2, &socket)?;
                session.borrow_mut().activity = io.activity();
                session.borrow().loop_ref.unreference();
                let result = serve_h2_io(ctx2, server, session, io, close_rx, control).await;
                listeners.detach()?;
                result
            },
            HandshakeSocket::Tls(tls_cls) => {
                let (reader, writer, prefix) =
                    TlsSocket::begin_http2_handoff(&ctx2, tls_cls).await?;
                let io = PrefixedSplitIo::new(prefix, reader, writer);
                serve_h2_io(ctx2, server, session, io, close_rx, control).await
            },
            HandshakeSocket::Net(net_cls) => {
                let _connection = net_cls.borrow_mut().track_handoff();
                let (reader, writer, prefix) = NetSocket::begin_handoff(&ctx2, net_cls).await?;
                let io = PrefixedSplitIo::new(prefix, reader, writer);
                serve_h2_io(ctx2, server, session, io, close_rx, control).await
            },
        }
    };
    if accepted {
        // A connection listener may call end() or destroy() on nextTick.
        // Check for those changes after the JS callback and its tick queue,
        // before requesting a flush barrier from either native driver.
        let begin = Function::new(
            ctx.clone(),
            rquickjs::function::OnceFn::new(move |ctx: Ctx<'js>| ctx.spawn_exit_simple(handoff)),
        )?;
        lexe_utils::ctx::enqueue_host_job(ctx, begin, true)?;
    } else {
        ctx.spawn_exit_simple(handoff);
    }

    Ok(session_out)
}

pub fn create_server<'js>(
    ctx: Ctx<'js>,
    args: Rest<Value<'js>>,
) -> Result<Class<'js, Http2Server<'js>>> {
    let mut options: Option<Object<'js>> = None;
    let mut listener = None;
    for value in args.0 {
        if value.is_function() {
            listener = value.into_function();
        } else if value.is_object() {
            options = value.into_object();
        }
    }
    let server = Http2Server::alloc(ctx.clone(), None)?;
    server_options(&ctx, &server, options)?;
    if let Some(listener) = listener {
        Http2Server::add_event_listener_str(
            server.clone(),
            &ctx,
            "request",
            listener,
            false,
            false,
        )?;
    }
    Ok(server)
}

pub fn create_secure_server<'js>(
    ctx: Ctx<'js>,
    args: Rest<Value<'js>>,
) -> Result<Class<'js, Http2Server<'js>>> {
    let mut options: Option<Object<'js>> = None;
    let mut listener = None;
    for value in args.0 {
        if value.is_function() {
            listener = value.into_function();
        } else if value.is_object() {
            options = value.into_object();
        }
    }
    let options = match options {
        Some(value) => value,
        None => Object::new(ctx.clone())?,
    };
    let mut parsed = parse_server_options(&ctx, options.clone().into_value())?;
    if parsed.alpn_protocols.is_none() {
        let arr = Array::new(ctx.clone())?;
        arr.set(0, "h2")?;
        parsed.alpn_protocols = Some(convert_alpn_protocols(&ctx, arr.into_value())?);
    }
    let secure_context = Arc::new(if let Some(sc) = parsed.secure_context.clone() {
        sc
    } else {
        SecureContext::from_options(&parsed).map_err(|e| Exception::throw_message(&ctx, &e))?
    });
    let server = Http2Server::alloc(
        ctx.clone(),
        Some((
            secure_context,
            parsed.request_cert,
            parsed.reject_unauthorized,
        )),
    )?;
    server_options(&ctx, &server, Some(options))?;
    if let Some(listener) = listener {
        Http2Server::add_event_listener_str(
            server.clone(),
            &ctx,
            "request",
            listener,
            false,
            false,
        )?;
    }
    Ok(server)
}

fn get_default_settings_export<'js>(ctx: Ctx<'js>) -> Result<Object<'js>> {
    crate::constants::get_default_settings(ctx)
}

fn server_options<'js>(
    ctx: &Ctx<'js>,
    server: &Class<'js, Http2Server<'js>>,
    options: Option<Object<'js>>,
) -> Result<Object<'js>> {
    let config: Function = server.get(rquickjs::Symbol::new_global(
        ctx.clone(),
        "lexe.http2.options",
    )?)?;
    config.call((This(server.clone()), options))
}

pub struct Http2Module;

impl ModuleDef for Http2Module {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("Http2ServerRequest")?;
        declare.declare("Http2ServerResponse")?;
        declare.declare("createServer")?;
        declare.declare("createSecureServer")?;
        declare.declare("connect")?;
        declare.declare("performServerHandshake")?;
        declare.declare("getDefaultSettings")?;
        declare.declare("getPackedSettings")?;
        declare.declare("getUnpackedSettings")?;
        declare.declare("constants")?;
        declare.declare("sensitiveHeaders")?;
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        lexe_utils::module::export_default(ctx, exports, |default| {
            lexe_buffer::init(ctx)?;
            // Session, stream and server objects are obtained through
            // factories. Their native bindings are private to this module.
            Class::<Http2Server>::create_constructor(ctx)?;
            Http2Server::inherit_event_emitter(ctx)?;
            crate::client::ClientHttp2Session::add_event_emitter_prototype(ctx)?;
            ServerHttp2Session::add_event_emitter_prototype(ctx)?;
            crate::compat::init_compat_classes(ctx, default)?;

            default.set("createServer", Func::from(create_server))?;
            default.set("createSecureServer", Func::from(create_secure_server))?;
            default.set("connect", Func::from(crate::client::connect))?;
            default.set(
                "performServerHandshake",
                Func::from(crate::compat::perform_server_handshake),
            )?;
            default.set(
                "getDefaultSettings",
                Func::from(get_default_settings_export),
            )?;
            let install: Function = ctx.eval(include_str!("settings.js"))?;
            let proto = Class::<Http2Server>::prototype(ctx)?.unwrap();
            let codec: Object = install.call((default.clone(), proto))?;
            let install: Function = ctx.eval(include_str!("session.js"))?;
            install.call::<_, ()>((
                default.clone(),
                Class::<crate::client::ClientHttp2Session>::prototype(ctx)?.unwrap(),
                Class::<ServerHttp2Session>::prototype(ctx)?.unwrap(),
                codec.clone(),
                lexe_utils::error::validators(ctx)?,
            ))?;
            let install: Function = ctx.eval(include_str!("client.js"))?;
            install.call::<_, ()>((default.clone(), lexe_utils::error::validators(ctx)?))?;
            let install: Function = ctx.eval(include_str!("server.js"))?;
            install.call::<_, ()>((default.clone(), lexe_utils::error::validators(ctx)?, codec))?;
            crate::constants::define_constants(ctx, default)?;
            default.set(
                "sensitiveHeaders",
                ctx.eval::<Value, _>("Symbol.for('nodejs.http2.sensitiveHeaders')")?,
            )?;
            Ok(())
        })?;
        Ok(())
    }
}

impl From<Http2Module> for lexe_utils::module::ModuleInfo<Http2Module> {
    fn from(val: Http2Module) -> Self {
        lexe_utils::module::ModuleInfo {
            name: "http2",
            module: val,
        }
    }
}
