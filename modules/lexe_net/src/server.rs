// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#![allow(clippy::uninlined_format_args)]

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, RwLock,
};
use std::task::{Context, Poll, Waker};
use std::{
    cell::RefCell,
    future::{poll_fn, Future},
    pin::Pin,
    rc::Rc,
};

use lexe_context::CtxExtension;
use lexe_events::{EmitError, Emitter, EventEmitter, EventList};
use lexe_stream::{impl_stream_events, SteamEvents};
use lexe_utils::{
    accept::{classify_accept_error, AcceptBackoff, AcceptErrorAction},
    diagnostics,
    error::{socket_error, with_code},
    event_loop::EventLoopRef,
    object::ObjectExt,
    result::ResultExt,
    reuse_list::ReuseList,
};
#[cfg(any(unix, windows))]
use rquickjs::IntoJs;
use rquickjs::{
    class::Trace,
    prelude::{Opt, Rest, This},
    CatchResultExt, CaughtError, Class, Ctx, Exception, Function, JsLifetime, Null, Object, Result,
    Undefined, Value,
};
#[cfg(unix)]
use socket2::{Domain, SockAddr, Type};
#[cfg(windows)]
use tokio::net::windows::named_pipe::ServerOptions as NamedPipeServerOptions;
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::{
    select,
    sync::{
        broadcast::{self, Sender},
        Notify,
    },
};
use tracing::trace;

use super::{socket::Socket, BlockList, Listener, NetStream};

impl_stream_events!(Server);

#[derive(Clone, Copy, Default)]
struct ServerOptions {
    allow_half_open: bool,
    pause_on_connect: bool,
    no_delay: bool,
    keep_alive: bool,
    keep_alive_initial_delay: u64,
    high_water_mark: Option<usize>,
}

// Own the descriptor in the pending accept. A synchronous close can drop
// that future and release the port before dispatching the next-tick event,
// including when the server is backed by a named pipe.
type PendingAccept = Pin<Box<dyn Future<Output = (Listener, std::io::Result<NetStream>)>>>;
type Acceptor = Rc<RefCell<Option<PendingAccept>>>;

fn accepting(mut listener: Listener) -> PendingAccept {
    Box::pin(async move {
        let result = listener.accept_io().await;
        (listener, result)
    })
}

#[rquickjs::class]
pub struct Server<'js> {
    emitter: EventEmitter<'js>,
    address: Value<'js>,
    close_tx: Sender<()>,
    options: ServerOptions,
    already_listen: Arc<AtomicBool>,
    listening: Arc<AtomicBool>,
    max_connections: Value<'js>,
    sockets: ReuseList<Class<'js, Socket<'js>>>,
    acceptor: Option<Acceptor>,
    should_close: Arc<AtomicBool>,
    #[cfg(unix)]
    bound_path: Option<super::listener::BoundPath>,
    unref: bool,
    close_notify: Arc<Notify>,
    loop_ref: Arc<EventLoopRef>,
}

impl<'js> Trace<'js> for Server<'js> {
    fn trace<'a>(&self, tracer: rquickjs::class::Tracer<'a, 'js>) {
        self.emitter.trace(tracer);
        self.address.trace(tracer);
        self.max_connections.trace(tracer);
        for socket_ref in self.sockets.iter() {
            socket_ref.trace(tracer);
        }
    }
}

unsafe impl<'js> JsLifetime<'js> for Server<'js> {
    type Changed<'to> = Server<'to>;
}

impl<'js> Emitter<'js> for Server<'js> {
    fn get_event_list(&self) -> Arc<RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> Server<'js> {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<Class<'js, Self>> {
        let mut args_iter = args.0.into_iter();

        let mut connection_listener = None;
        let mut block_list = None;
        let mut options = ServerOptions::default();

        if let Some(first) = args_iter.next() {
            if let Some(connection_listener_arg) = first.as_function() {
                connection_listener = Some(connection_listener_arg.clone());
            } else if let Some(opts_arg) = first.as_object() {
                block_list = BlockList::option(opts_arg, "blockList")?;
                options.allow_half_open =
                    opts_arg.get_optional("allowHalfOpen")?.unwrap_or_default();
                options.pause_on_connect =
                    opts_arg.get_optional("pauseOnConnect")?.unwrap_or_default();
                options.no_delay = opts_arg.get_optional("noDelay")?.unwrap_or_default();
                options.keep_alive = opts_arg.get_optional("keepAlive")?.unwrap_or_default();
                if let Some(delay) = opts_arg.get_optional::<_, f64>("keepAliveInitialDelay")? {
                    if !delay.is_finite() || delay < 0.0 {
                        return Err(super::blocklist::throw_coded(
                            &ctx,
                            super::blocklist::CodedError::Range,
                            "ERR_OUT_OF_RANGE",
                            "The value of \"options.keepAliveInitialDelay\" is out of range.",
                        ));
                    }
                    options.keep_alive_initial_delay = delay as u64;
                }
                if let Some(hwm) = opts_arg.get_optional::<_, f64>("highWaterMark")? {
                    if !hwm.is_finite() || hwm < 0.0 {
                        return Err(super::blocklist::throw_coded(
                            &ctx,
                            super::blocklist::CodedError::Range,
                            "ERR_OUT_OF_RANGE",
                            "The value of \"options.highWaterMark\" is out of range.",
                        ));
                    }
                    options.high_water_mark = Some(hwm as usize);
                }
            }
        }
        if let Some(next) = args_iter.next() {
            connection_listener = next.into_function();
        }

        let emitter = EventEmitter::new();
        let (close_tx, _) = broadcast::channel::<()>(1);
        let rt_ptr = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        let rt_key = lexe_utils::event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
        let loop_ref = EventLoopRef::new_unreferenced_named(rt_key, "TCPServerWrap");

        let instance = Class::instance(
            ctx.clone(),
            Self {
                emitter,
                address: Null.into_value(ctx.clone()),
                close_tx,
                options,
                already_listen: Arc::new(AtomicBool::new(false)),
                listening: Arc::new(AtomicBool::new(false)),
                max_connections: Undefined.into_value(ctx.clone()),
                sockets: ReuseList::with_capacity(8),
                acceptor: None,
                should_close: Arc::new(AtomicBool::new(false)),
                #[cfg(unix)]
                bound_path: None,
                unref: false,
                close_notify: Arc::new(Notify::new()),
                loop_ref,
            },
        )?;

        if let Some(list) = block_list {
            instance.set("blockList", list)?;
        }
        if let Some(connection_listener) = connection_listener {
            Self::add_event_listener_str(
                instance.clone(),
                &ctx,
                "connection",
                connection_listener,
                false,
                false,
            )?;
        }

        Ok(instance)
    }

    pub fn address(&self) -> Value<'js> {
        self.address.clone()
    }

    #[qjs(get, enumerable)]
    pub fn listening(&self) -> bool {
        self.listening.load(Ordering::Relaxed)
    }

    #[qjs(get, enumerable)]
    pub fn max_connections(&self) -> Value<'js> {
        self.max_connections.clone()
    }

    #[qjs(set, rename = "maxConnections")]
    pub fn set_max_connections(&mut self, ctx: Ctx<'js>, value: Value<'js>) -> Result<()> {
        if value.is_null() || value.is_undefined() || value.is_number() {
            self.max_connections = value;
            return Ok(());
        }
        Err(super::blocklist::throw_coded(
            &ctx,
            super::blocklist::CodedError::Type,
            "ERR_INVALID_ARG_TYPE",
            "The \"value\" argument must be of type number",
        ))
    }

    pub fn get_connections(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        cb: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let count = this.borrow().active_connections();
        super::defer_connection_count(&ctx, cb, count)?;
        Ok(this.0)
    }

    #[qjs(rename = "ref")]
    pub fn js_ref(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        {
            let mut handle = this.borrow_mut();
            handle.unref = false;
            if handle.already_listen.load(Ordering::Acquire) {
                handle.loop_ref.reference();
            }
        }
        this.0
    }

    #[qjs(rename = "unref")]
    pub fn js_unref(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow_mut().unref = true;
        this.borrow().loop_ref.unreference();
        this.0
    }

    #[qjs(rename = "_acceptCluster")]
    pub fn accept_cluster(this: This<Class<'js, Self>>, ctx: Ctx<'js>, fd: i32) -> Result<bool> {
        #[cfg(unix)]
        {
            let (notify, options) = {
                let server = this.borrow();
                if !server.listening.load(Ordering::Relaxed) {
                    return Ok(false);
                }
                if server
                    .max_connections
                    .as_number()
                    .is_some_and(|max| server.sockets.len() as f64 >= max)
                {
                    drop(server);
                    if !this
                        .get_optional::<_, bool>("dropMaxConnection")?
                        .unwrap_or(false)
                    {
                        return Ok(false);
                    }
                    let stream = NetStream::from_cluster(fd).or_throw(&ctx)?;
                    let info = stream.drop_info(&ctx)?;
                    drop(stream);
                    Self::emit_str(this.0, &ctx, "drop", vec![info.into_value()], false)?;
                    return Ok(true);
                }
                (server.close_notify.clone(), server.options)
            };
            let stream = NetStream::from_cluster(fd).or_throw(&ctx)?;
            Self::handle_socket_connection(this.0, ctx, Ok(stream), notify, options, None)?;
            Ok(true)
        }
        #[cfg(not(unix))]
        {
            let _ = (this, ctx, fd);
            Ok(false)
        }
    }

    #[allow(unused_assignments)]
    pub fn listen(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let raw_options = args.0.first().and_then(Value::as_object).cloned();
        let owner = this
            .get_optional::<_, Object>("_handle")?
            .and_then(|handle| handle.get_optional::<_, Object>("jsOwnerRef").transpose())
            .transpose()?;
        this.borrow()
            .loop_ref
            .register_owner(owner.as_ref().unwrap_or(&this.0))?;
        let passive = match raw_options.as_ref() {
            Some(o) => o
                .get_optional::<_, bool>("_clusterPassive")?
                .unwrap_or(false),
            None => false,
        };
        let mut args_iter = args.0.into_iter();
        let mut port = None;
        let mut path = None;
        let mut host = None;
        let mut backlog = None;
        let mut callback = None;

        let (mut close_rx, options, already_running, listening, should_close, notify) = {
            let mut server = this.borrow_mut();
            if server.already_listen.load(Ordering::Relaxed) {
                return Err(with_code(
                    &ctx,
                    Exception::throw_message(
                        &ctx,
                        "Listen method has been called more than once without closing.",
                    ),
                    "ERR_SERVER_ALREADY_LISTEN",
                ));
            }
            // Each listen cycle owns its cancellation flags. A close followed
            // immediately by listen must not cancel the new listener.
            server.already_listen = Arc::new(AtomicBool::new(false));
            server.listening = Arc::new(AtomicBool::new(false));
            server.should_close = Arc::new(AtomicBool::new(false));
            if !server.unref {
                server.loop_ref.reference();
            }
            (
                server.close_tx.subscribe(),
                server.options,
                server.already_listen.clone(),
                server.listening.clone(),
                server.should_close.clone(),
                server.close_notify.clone(),
            )
        };

        if let Some(first) = args_iter.next() {
            if let Some(callback_arg) = first.as_function() {
                callback = Some(callback_arg.clone());
            } else {
                if let Some(port_arg) = first.as_int() {
                    if !(0..=0xFFFF).contains(&port_arg) {
                        return Err(Exception::throw_range(
                            &ctx,
                            "port should be between 0 and 65535",
                        ));
                    }
                    port = Some(port_arg);
                }
                if let Some(path_arg) = first.as_string() {
                    path = Some(path_arg.to_string()?);
                }
                if let Some(opts_arg) = first.as_object() {
                    port = opts_arg.get_optional("port")?;
                    path = opts_arg.get_optional("path")?;
                    host = opts_arg.get_optional("host")?;
                    backlog = opts_arg.get_optional("backlog")?;
                }

                let path = first.into_string();

                if let Some(second) = args_iter.next() {
                    if let Some(callback_arg) = second.as_function() {
                        callback = Some(callback_arg.clone());
                    }
                    if let Some(host_arg) = second.as_string() {
                        host = Some(host_arg.to_string()?);
                    }
                    if path.is_some() {
                        if let Some(backlog_arg) = second.as_int() {
                            backlog = Some(backlog_arg);
                        }
                    }
                    if let Some(third) = args_iter.next() {
                        if let Some(callback_arg) = third.as_function() {
                            callback = Some(callback_arg.clone());
                        }
                        if port.is_some() {
                            if let Some(backlog_arg) = third.as_int() {
                                backlog = Some(backlog_arg);

                                callback = args_iter.next().and_then(|v| v.into_function());
                            }
                        }
                    }
                }
            }
        }

        if let Some(callback) = callback {
            Self::add_event_listener_str(this.clone(), &ctx, "listening", callback, true, true)?;
        }

        let ctx2 = ctx.clone();
        let listen_loop_ref = this.borrow().loop_ref.clone();

        if port.is_none() && path.is_none() {
            port = Some(0)
        }

        let ret_this = this.0.clone();
        let server_resource = Rc::new(lexe_async_hooks::NativeRequest::new(
            &ctx,
            if path.is_some() {
                "PIPESERVERWRAP"
            } else {
                "TCPSERVERWRAP"
            },
        )?);
        let notify_listening = server_resource.child("TickObject")?;

        already_running.store(true, Ordering::Relaxed);
        let bind_ctx = ctx.clone();
        let server = this.0.clone();
        let is_listening = listening.clone();
        let mut bind = Box::pin(async move {
            const START: &str = "tracing:net.server.listen:asyncStart";
            const END: &str = "tracing:net.server.listen:asyncEnd";
            const ERROR: &str = "tracing:net.server.listen:error";
            let trace = if [START, END, ERROR]
                .iter()
                .any(|name| diagnostics::has_subscribers(&bind_ctx, name))
            {
                let message = Object::new(bind_ctx.clone())?;
                message.set("server", server.clone())?;
                let opts = if let Some(obj) = raw_options.clone() {
                    obj
                } else {
                    let obj = Object::new(bind_ctx.clone())?;
                    if let Some(p) = port {
                        obj.set("port", p)?;
                    }
                    if let Some(h) = &host {
                        obj.set("host", h.clone())?;
                    }
                    if let Some(p) = &path {
                        obj.set("path", p.clone())?;
                    }
                    obj
                };
                message.set("options", opts)?;
                diagnostics::publish(&bind_ctx, START, |_| Ok(message.clone()))?;
                Some(message)
            } else {
                None
            };
            let result = Self::bind(
                server,
                bind_ctx.clone(),
                port,
                host,
                path,
                backlog,
                raw_options,
            )
            .await
            .catch(&bind_ctx);
            is_listening.store(result.is_ok(), Ordering::Relaxed);
            if let Some(message) = trace {
                if let Err(CaughtError::Exception(err)) = &result {
                    message.set("error", err.clone())?;
                }
                diagnostics::publish(&bind_ctx, if result.is_ok() { END } else { ERROR }, |_| {
                    Ok(message)
                })?;
            }
            result.map_err(|err| err.throw(&bind_ctx))
        });

        // Binding an IP or pipe completes synchronously. Keep notifications
        // asynchronous, and let the task finish any pending DNS lookup.
        let ready = match bind.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(result) => Some(result.catch(&ctx)),
            Poll::Pending => None,
        };
        ctx.spawn_exit(async move {
            let result = match ready {
                Some(result) => result,
                None => bind.await.catch(&ctx2),
            };
            if should_close.load(Ordering::Relaxed) {
                drop(result);
                listening.store(false,Ordering::Relaxed);
                if Arc::ptr_eq(&this.borrow().already_listen,&already_running) {listen_loop_ref.unreference();}
                Self::emit_str(this.0, &ctx2, "close", vec![], false)?;
                return Ok(());
            }
            let listener = match result {
                Ok(listener) => listener,
                Err(error) => {
                    already_running.store(false, Ordering::Relaxed);
                    listening.store(false, Ordering::Relaxed);
                    listen_loop_ref.unreference();
                    Err::<(), _>(error.throw(&ctx2)).emit_error("listen", &ctx2, this.clone())?;
                    return Ok(());
                },
            };
            let acceptor = Rc::new(RefCell::new(Some(accepting(listener))));
            this.borrow_mut().acceptor = Some(acceptor.clone());
            {
                let _scope = notify_listening.enter()?;
                Self::emit_str(this.clone(), &ctx2, "listening", vec![], false)?;
            }
            drop(notify_listening);

            let mut accept_backoff = AcceptBackoff::new();

            loop {
                let ctx3 = ctx2.clone();
                let this2 = this.clone();

                if !lexe_utils::event_loop::keeps_event_loop_alive(&listen_loop_ref) {
                    break;
                }

                select! {
                    _ = lexe_utils::event_loop::wait_until_io_unref(listen_loop_ref.clone()) => {
                        break;
                    }
                    accepted = poll_fn(|cx| {
                        let mut slot = acceptor.borrow_mut();
                        let Some(pending) = slot.as_mut() else { return Poll::Pending };
                        let (listener, result) = std::task::ready!(pending.as_mut().poll(cx));
                        *slot = Some(accepting(listener));
                        Poll::Ready(result)
                    }), if !passive => {
                        let socket = match accepted {
                            Ok(socket) => {
                                accept_backoff.reset();
                                socket
                            },
                            Err(err) => match classify_accept_error(&err) {
                                AcceptErrorAction::IgnoreAndContinue => continue,
                                AcceptErrorAction::BackoffAndRetry => {
                                    let delay = accept_backoff.next_delay("net.Server", &err);
                                    select! {
                                        _ = lexe_utils::event_loop::wait_until_io_unref(listen_loop_ref.clone()) => break,
                                        _ = close_rx.recv() => break,
                                        _ = tokio::time::sleep(delay) => continue,
                                    }
                                },
                                AcceptErrorAction::Fatal => {
                                    Err::<(), _>(err).or_throw(&ctx3).emit_error("accept", &ctx3, this2)?;
                                    break;
                                },
                            },
                        };
                        Self::handle_socket_connection(
                            this2.clone(),
                            ctx3.clone(),
                            Ok(socket),
                            notify.clone(),
                            options,
                            Some(server_resource.clone()),
                        ).emit_error("handle_socket_connection",&ctx3, this2)?;
                    },
                    _ = close_rx.recv() => {
                        break;
                    }
                }
            }

            // The listener stops owning a reference as soon as it stops
            // accepting connections. Each accepted socket has its own ref.
            if acceptor.borrow_mut().take().is_none() {
                // The close event was already queued by close().
                return Ok(());
            }
            if Arc::ptr_eq(&this.borrow().already_listen,&already_running) {
                this.borrow_mut().acceptor = None;
                listen_loop_ref.unreference();
            }
            // A notification may have fired between any two accepts.
            // Only an empty set after accepting stops can close the server.
            loop {
                let closed = notify.notified();
                if this.borrow().active_connections() == 0 {
                    break;
                }
                closed.await;
            }

            already_running.store(false, Ordering::Relaxed);
            listening.store(false, Ordering::Relaxed);
            if let Some(workers) = this.get_optional::<_,rquickjs::Array>("_workers")? {
                if !workers.is_empty() {
                    let wait:Function=ctx2.eval("workers => Promise.all(workers.map(w => w.closed))")?;
                    wait.call::<_,rquickjs::Promise>((workers,))?.into_future::<()>().await?;
                }
            }
            should_close.store(false, Ordering::Relaxed);

            // Node resets `server.address()` to null once the listener is gone,
            // so code that probes it after `close` gets the documented value
            // instead of the last bound address.
            if Arc::ptr_eq(&this.borrow().already_listen,&already_running) {
                this.borrow_mut().address = Null.into_value(ctx2.clone());
            }

            Self::emit_str(this.0, &ctx2, "close", vec![], false)?;

            Ok(())
        })?;

        Ok(ret_this)
    }

    fn close(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        cb: Opt<Function<'js>>,
    ) -> Result<Class<'js, Self>> {
        trace!("Closing server");
        if let Some(cb) = cb.0 {
            Self::add_event_listener_str(this.clone(), &ctx, "close", cb, false, true)?;
        }
        let has_workers = this
            .get_optional::<_, rquickjs::Array>("_workers")?
            .is_some_and(|workers| !workers.is_empty());
        let mut borrow = this.borrow_mut();
        if !borrow.already_listen.swap(false, Ordering::Relaxed) {
            drop(borrow);
            let server = this.0.clone();
            ctx.clone().spawn_exit(async move {
                Self::emit_str(server, &ctx, "close", vec![], false)?;
                Ok(())
            })?;
            return Ok(this.0);
        }
        #[cfg(unix)]
        borrow.bound_path.take();
        borrow.address = Null.into_value(ctx.clone());
        borrow.listening.store(false, Ordering::Relaxed);
        borrow.should_close.store(true, Ordering::Relaxed);
        let _ = borrow.close_tx.send(());
        let acceptor = borrow.acceptor.take();
        let drained = !has_workers
            && borrow.active_connections() == 0
            && acceptor.is_some_and(|slot| slot.borrow_mut().take().is_some());
        if drained {
            borrow.loop_ref.unreference();
        }
        drop(borrow);
        if drained {
            let notify = Function::new(ctx.clone(), |ctx: Ctx<'js>, server: Class<'js, Self>| {
                Self::emit_str(server, &ctx, "close", vec![], false)
            })?;
            lexe_utils::ctx::next_tick(&ctx, notify.into_value(), (this.0.clone(),))?;
        }
        Ok(this.0)
    }
}

impl<'js> Server<'js> {
    async fn bind(
        this: Class<'js, Self>,
        ctx: Ctx<'js>,
        port: Option<i32>,
        host: Option<String>,
        path: Option<String>,
        backlog: Option<i32>,
        raw_options: Option<Object<'js>>,
    ) -> Result<Listener> {
        let flag = |name: &str| -> Result<bool> {
            Ok(match raw_options.as_ref() {
                Some(obj) => obj.get_optional::<_, bool>(name)?.unwrap_or(false),
                None => false,
            })
        };
        let backlog = backlog.unwrap_or(511).max(1);
        let listener = if let Some(port) = port {
            let port_u16 = u16::try_from(port)
                .map_err(|_| Exception::throw_range(&ctx, "port should be between 0 and 65535"))?;
            let mut config = super::ListenOptions::parse(raw_options.as_ref())?;
            config.backlog = Some(backlog);
            let (listener, address) = config
                .bind_tcp(&ctx, host.as_deref().unwrap_or(""), port_u16)
                .await?;
            this.borrow_mut().address = address;
            #[cfg(unix)]
            if let Some(handle) = this.get_optional::<_, Object>("_handle")? {
                use std::os::fd::AsRawFd;
                handle.set("fd", listener.as_raw_fd())?;
            }
            Listener::Tcp(listener)
        } else if let Some(path) = path {
            #[cfg(unix)]
            {
                let inherited = match &raw_options {
                    Some(o) => o.get_optional::<_, i32>("fd")?,
                    None => None,
                };
                let bind_unix = || -> std::io::Result<socket2::Socket> {
                    if let Some(fd) = inherited {
                        let sock = socket2::Socket::from(lexe_utils::io::duplicate_fd(fd)?);
                        if sock.r#type()? != Type::STREAM
                            || !sock.local_addr()?.is_unix()
                            || sock.peer_addr().is_ok()
                        {
                            return Err(std::io::ErrorKind::InvalidInput.into());
                        }
                        sock.set_nonblocking(true)?;
                        sock.listen(backlog)?;
                        return Ok(sock);
                    }
                    let sock = socket2::Socket::new(Domain::UNIX, Type::STREAM, None)?;
                    sock.set_nonblocking(true)?;
                    sock.bind(&SockAddr::unix(&path)?)?;
                    sock.listen(backlog)?;
                    Ok(sock)
                };
                let sock = match bind_unix() {
                    Ok(s) => s,
                    Err(err) => {
                        return Err(socket_error(&ctx, "listen", &err, &path, None, None)?.throw())
                    },
                };
                let bound = if inherited.is_none() {
                    super::listener::BoundPath::capture(&path)
                } else {
                    None
                };
                let mode = (if flag("readableAll")? { 0o444 } else { 0 })
                    | (if flag("writableAll")? { 0o222 } else { 0 });
                if mode != 0 {
                    use std::os::unix::fs::PermissionsExt;
                    let mut permissions = std::fs::metadata(&path).or_throw(&ctx)?.permissions();
                    permissions.set_mode(permissions.mode() | mode);
                    std::fs::set_permissions(&path, permissions).or_throw(&ctx)?;
                }
                let std_listener: std::os::unix::net::UnixListener = sock.into();
                let listener = UnixListener::from_std(std_listener).or_throw(&ctx)?;
                if let Some(handle) = this.get_optional::<_, Object>("_handle")? {
                    use std::os::fd::AsRawFd;
                    handle.set("fd", listener.as_raw_fd())?;
                }
                this.borrow_mut().address = path.into_js(&ctx)?;
                this.borrow_mut().bound_path = bound;
                Listener::Unix(listener)
            }
            #[cfg(windows)]
            {
                let server = NamedPipeServerOptions::new()
                    .first_pipe_instance(true)
                    .create(&path)
                    .or_throw(&ctx)?;
                this.borrow_mut().address = path.clone().into_js(&ctx)?;
                Listener::NamedPipe { path, server }
            }
            #[cfg(all(not(unix), not(windows)))]
            {
                _ = path;
                _ = backlog;
                return Err(Exception::throw_type(
                    &ctx,
                    "Unix domain sockets are not supported on this platform",
                ));
            }
        } else {
            panic!("unreachable")
        };
        Ok(listener)
    }

    // A TLS owner can finish shutdown synchronously from a close()
    // callback. Do not count the detached raw socket again until its
    // background I/O task has been scheduled to clean up the slot.
    fn active_connections(&self) -> usize {
        self.sockets
            .iter()
            .filter(|s| {
                s.borrow()
                    .handoff_closed
                    .as_ref()
                    .is_none_or(|lease| !*lease.borrow() && lease.has_changed().is_ok())
            })
            .count()
    }

    fn handle_socket_connection(
        this: Class<'js, Self>,
        ctx: Ctx<'js>,
        stream_result: Result<NetStream>,
        notify_close: Arc<Notify>,
        options: ServerOptions,
        resource: Option<Rc<lexe_async_hooks::NativeRequest<'js>>>,
    ) -> Result<()> {
        let net_stream = stream_result.or_throw(&ctx)?;

        ctx.clone().spawn_exit(async move {
            // Check admission and register the accepted socket in the same
            // turn. Several accepts can finish before the first task runs.
            let drop_exceeded = {
                let borrow = this.borrow();
                if let Some(max) = borrow.max_connections.as_number() {
                    (borrow.sockets.len() as f64) >= max
                } else {
                    false
                }
            };
            if drop_exceeded {
                let drop_info = net_stream.drop_info(&ctx)?;
                drop(net_stream);
                Self::emit_str(this, &ctx, "drop", vec![drop_info.into_value()], false)?;
                return Ok(());
            }

            if let NetStream::Tcp((_, peer)) = &net_stream {
                let list = BlockList::option(&this, "blockList")?;
                if BlockList::denies(list.as_ref(), peer.ip())? {
                    return Ok(());
                }
            }

            // The listener must receive the JS `net.Socket` (a Duplex), and the
            // native read/write loops must run on *that same object's* handle.
            // Building a bare handle here would give the two sides different
            // objects and the pushed bytes would never reach the stream.
            let scope = resource.as_ref().map(|r| r.enter()).transpose()?;
            let (js_socket, socket_instance) =
                build_accepted_socket(&ctx, options, matches!(net_stream, NetStream::Tcp(_)))?;

            if let Some(handle) = this.get_optional::<_, Object>("_handle")? {
                let connected: Function = handle.get("onconnection")?;
                connected.call::<_, ()>((This(handle), 0, socket_instance.clone()))?;
            } else {
                if options.no_delay {
                    Socket::set_no_delay(
                        This(socket_instance.clone()),
                        ctx.clone(),
                        Opt(Some(true)),
                    )?;
                }
                if options.keep_alive {
                    let enable = Value::new_bool(ctx.clone(), true);
                    let delay =
                        Value::new_float(ctx.clone(), options.keep_alive_initial_delay as f64);
                    Socket::set_keep_alive(
                        This(socket_instance.clone()),
                        ctx.clone(),
                        Opt(Some(enable)),
                        Opt(Some(delay)),
                    )?;
                }
            }
            if options.pause_on_connect {
                Socket::pause_reading(This(socket_instance.clone()));
                if let Some(js_obj) = js_socket.as_object() {
                    if let Ok(pause_fn) = js_obj.get::<_, Function>("pause") {
                        let _ = pause_fn.call::<_, Value>((This(js_obj.clone()),));
                    }
                }
            }

            // Queue the drivers and attach socket controls before publishing
            // the socket. The connection listener runs before the first poll.
            let (reader, writer) =
                net_stream.start(&socket_instance, &ctx, options.allow_half_open)?;
            let socket_index = this.borrow_mut().sockets.append(socket_instance.clone());
            let _ = lexe_utils::diagnostics::publish(&ctx, "net.server.socket", |ctx| {
                let msg = Object::new(ctx.clone())?;
                msg.set("socket", js_socket.clone())?;
                Ok(msg)
            });

            if let Err(err) =
                Self::emit_str(this.clone(), &ctx, "connection", vec![js_socket], false).catch(&ctx)
            {
                lexe_context::report_callback_error(&ctx, err);
            }
            drop(scope);
            drop(resource);
            let joined =
                super::join_socket_io(&ctx, &socket_instance, reader, writer, Socket::is_detached)
                    .await;
            socket_instance.borrow_mut().release_control(false);
            let handoff = socket_instance.borrow().handoff_closed.clone();
            if let Some(mut closed) = handoff {
                let _ = closed.changed().await;
            }
            let result =
                joined.and_then(|had_error| Socket::emit_close(socket_instance, &ctx, had_error));
            {
                let mut server_borrow = this.borrow_mut();
                server_borrow.sockets.remove(socket_index);

                if server_borrow.sockets.is_empty()
                    || server_borrow.should_close.load(Ordering::Relaxed)
                {
                    trace!("Sockets empty, notify close");
                    notify_close.notify_waiters();
                }
            }

            result
        })?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lexe_test::{call_test, ModuleEvaluator};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    use crate::test_net;

    async fn call_tcp(port: u16) {
        // Connect to server
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut stream = TcpStream::connect(format!("127.0.0.1:{}", port))
            .await
            .unwrap();
        stream.set_nodelay(true).unwrap();

        // Write
        let msg = b"Hello, world!";
        stream.write_all(msg).await.unwrap();
        stream.flush().await.unwrap();

        // Read
        let mut buf = vec![0; 1024];
        let n = stream.read(&mut buf).await.unwrap();

        assert_eq!(&buf[..n], msg);
    }

    #[tokio::test]
    async fn test_server_echo() {
        test_net(|ctx| {
            Box::pin(async move {
                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test",
                    r#"
                        import { createServer } from 'net';

                        export async function test() {
                            const server = createServer(socket => {
                                socket.on('data', data => {
                                    socket.write(data, () => server.close());
                                });
                            });

                            // Use port 0 to let the OS assign an available port
                            server.listen(0, '127.0.0.1');

                            return new Promise((resolve, reject) => {
                                server.on('listening', () => {
                                    const port = server.address().port;
                                    resolve(port);
                                });
                                server.on('error', (err) => reject(err));
                            });
                        }
                    "#,
                )
                .await
                .unwrap();

                // Get the OS-assigned port from the server
                let port: u16 = call_test(&ctx, &module, ()).await;

                // Now connect to the server and run the echo test
                call_tcp(port).await;
            })
        })
        .await;
    }
}

/// Build an accepted connection as the JS `net.Socket` class.
///
/// Returns the user-facing object plus the native handle taken out of it, so
/// both `process_stream` and the listener operate on one socket. Falls back to a
/// bare handle when the JS class is not registered yet (module still loading).
fn build_accepted_socket<'js>(
    ctx: &Ctx<'js>,
    options: ServerOptions,
    tcp: bool,
) -> Result<(Value<'js>, Class<'js, Socket<'js>>)> {
    let ctor: Value = ctx.globals().get("__lexeNetSocketClass")?;
    let ctor = ctor.as_constructor().cloned();
    if let Some(ctor) = ctor {
        let opts = Object::new(ctx.clone())?;
        opts.set("allowHalfOpen", options.allow_half_open)?;
        opts.set(
            "_acceptedTransport",
            if tcp { "TCPWRAP" } else { "PIPEWRAP" },
        )?;
        if let Some(hwm) = options.high_water_mark {
            opts.set("highWaterMark", hwm)?;
        }
        let instance: Value = ctor.construct((opts,))?;
        let handle = instance
            .as_object()
            .and_then(|obj| obj.get::<_, Value>("_handle").ok())
            .and_then(|v| v.as_object().cloned())
            .and_then(|obj| Class::<Socket>::from_object(&obj));
        if let Some(handle) = handle {
            return Ok((instance, handle));
        }
    }
    let handle = Socket::new(ctx.clone(), options.allow_half_open)?;
    Ok((handle.clone().into_value(), handle))
}
