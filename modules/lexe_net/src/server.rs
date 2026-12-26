// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#![allow(clippy::uninlined_format_args)]

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, RwLock,
};
use std::task::{Context, Poll, Waker};

use lexe_context::CtxExtension;
use lexe_events::{EmitError, Emitter, EventEmitter, EventList};
use lexe_stream::{impl_stream_events, SteamEvents};
use lexe_utils::{
    accept::{classify_accept_error, AcceptBackoff, AcceptErrorAction},
    diagnostics,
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
use socket2::{Domain, Protocol, SockAddr, Type};
#[cfg(windows)]
use tokio::net::windows::named_pipe::ServerOptions as NamedPipeServerOptions;
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::{
    net::{lookup_host, TcpListener},
    select,
    sync::{
        broadcast::{self, Sender},
        Notify,
    },
};
use tracing::trace;

use super::{get_address_parts, get_hostname, socket::Socket, BlockList, Listener, NetStream};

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
    should_close: Arc<AtomicBool>,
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
        let loop_ref = EventLoopRef::new_referenced(rt_key);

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
                should_close: Arc::new(AtomicBool::new(false)),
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
        let count = this.borrow().sockets.len();
        super::defer_connection_count(&ctx, cb, count)?;
        Ok(this.0)
    }

    #[qjs(rename = "ref")]
    pub fn js_ref(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow().loop_ref.reference();
        this.0
    }

    #[qjs(rename = "unref")]
    pub fn js_unref(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow().loop_ref.unreference();
        this.0
    }

    #[allow(unused_assignments)]
    pub fn listen(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let raw_options = args.0.first().and_then(Value::as_object).cloned();
        let mut args_iter = args.0.into_iter();
        let mut port = None;
        let mut path = None;
        let mut host = None;
        let mut backlog = None;
        let mut callback = None;

        let borrow = this.borrow();
        let mut close_rx = borrow.close_tx.subscribe();
        let options = borrow.options;
        let already_running = borrow.already_listen.clone();
        let listening = borrow.listening.clone();
        let should_close = borrow.should_close.clone();
        drop(borrow);

        if already_running.load(Ordering::Relaxed) {
            return Err(Exception::throw_message(&ctx, "ERR_SERVER_ALREADY_LISTEN"));
        }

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
                let opts = if let Some(obj) = raw_options {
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
            let result = Self::bind(server, bind_ctx.clone(), port, host, path, backlog)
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
            let mut listener = match result {
                Ok(listener) => listener,
                Err(error) => {
                    already_running.store(false, Ordering::Relaxed);
                    listening.store(false, Ordering::Relaxed);
                    listen_loop_ref.unreference();
                    Err::<(), _>(error.throw(&ctx2)).emit_error("listen", &ctx2, this.clone())?;
                    return Ok(());
                },
            };
            Self::emit_str(this.clone(), &ctx2, "listening", vec![], false)?;

            let notify = Arc::new(Notify::new());
            let close_notify = notify.notified();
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
                    accepted = listener.accept_io() => {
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
                        ).emit_error("handle_socket_connection",&ctx3, this2)?;
                    },
                    _ = close_rx.recv() => {
                        break;
                    }
                }
            }

            // The listener stops owning a reference as soon as it stops
            // accepting connections. Each accepted socket has its own ref.
            drop(listener);
            listen_loop_ref.unreference();
            if !this.borrow().sockets.is_empty() {
                trace!("Waiting for sockets to finish");
                close_notify.await;
                trace!("Sockets finished");
            } else {
                trace!("No sockets to wait for, closing");
            }

            already_running.store(false, Ordering::Relaxed);
            listening.store(false, Ordering::Relaxed);
            should_close.store(false, Ordering::Relaxed);

            // Node resets `server.address()` to null once the listener is gone,
            // so code that probes it after `close` gets the documented value
            // instead of the last bound address.
            this.borrow_mut().address = Null.into_value(ctx2.clone());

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
        let borrow = this.borrow_mut();
        borrow.should_close.store(true, Ordering::Relaxed);
        let _ = borrow.close_tx.send(());
        drop(borrow);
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
    ) -> Result<Listener> {
        let backlog = backlog.unwrap_or(511).max(1);
        let listener = if let Some(port) = port {
            let port_u16 = u16::try_from(port)
                .map_err(|_| Exception::throw_range(&ctx, "port should be between 0 and 65535"))?;
            let host_str = host.unwrap_or_else(|| String::from("0.0.0.0"));
            let addr = if let Ok(ip) = IpAddr::from_str(&host_str) {
                SocketAddr::new(ip, port_u16)
            } else {
                lookup_host(get_hostname(&host_str, port_u16))
                    .await
                    .or_throw(&ctx)?
                    .next()
                    .ok_or_else(|| {
                        Exception::throw_message(&ctx, &format!("Failed to resolve {host_str}"))
                    })?
            };

            let sock =
                socket2::Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))
                    .or_throw(&ctx)?;
            #[cfg(unix)]
            {
                sock.set_reuse_address(true).or_throw(&ctx)?;
                if std::env::var_os("NODE_UNIQUE_ID").is_some() && port_u16 != 0 {
                    let _ = sock.set_reuse_port(true);
                }
            }
            sock.set_nonblocking(true).or_throw(&ctx)?;
            sock.bind(&SockAddr::from(addr)).or_throw(&ctx)?;
            sock.listen(backlog).or_throw(&ctx)?;
            let std_listener: std::net::TcpListener = sock.into();
            let listener = TcpListener::from_std(std_listener).or_throw(&ctx)?;

            let address_object = Object::new(ctx.clone())?;

            let (address, port, family) = get_address_parts(&ctx, listener.local_addr())?;
            address_object.set("address", address)?;
            address_object.set("port", port)?;
            address_object.set("family", family)?;

            this.borrow_mut().address = address_object.into_value();

            Listener::Tcp(listener)
        } else if let Some(path) = path {
            #[cfg(unix)]
            {
                let sock = socket2::Socket::new(Domain::UNIX, Type::STREAM, None).or_throw(&ctx)?;
                sock.set_nonblocking(true).or_throw(&ctx)?;
                sock.bind(&SockAddr::unix(&path).or_throw(&ctx)?)
                    .or_throw(&ctx)?;
                sock.listen(backlog).or_throw(&ctx)?;
                let std_listener: std::os::unix::net::UnixListener = sock.into();
                let listener = UnixListener::from_std(std_listener).or_throw(&ctx)?;
                this.borrow_mut().address = path.into_js(&ctx)?;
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

    fn handle_socket_connection(
        this: Class<'js, Self>,
        ctx: Ctx<'js>,
        stream_result: Result<NetStream>,
        notify_close: Arc<Notify>,
        options: ServerOptions,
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
            let (js_socket, socket_instance) = build_accepted_socket(&ctx, options)?;

            if options.no_delay {
                let _ = Socket::set_no_delay(
                    This(socket_instance.clone()),
                    ctx.clone(),
                    Opt(Some(true)),
                );
            }
            if options.keep_alive {
                let enable = Value::new_bool(ctx.clone(), true);
                let delay = Value::new_float(ctx.clone(), options.keep_alive_initial_delay as f64);
                let _ = Socket::set_keep_alive(
                    This(socket_instance.clone()),
                    ctx.clone(),
                    Opt(Some(enable)),
                    Opt(Some(delay)),
                );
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
            let joined =
                super::join_socket_io(&ctx, &socket_instance, reader, writer, Socket::is_detached)
                    .await;
            socket_instance.borrow_mut().tcp_control = None;
            let result =
                joined.and_then(|had_error| Socket::emit_close(socket_instance, &ctx, had_error));
            {
                let mut server_borrow = this.borrow_mut();
                server_borrow.sockets.remove(socket_index);

                if server_borrow.sockets.is_empty()
                    && server_borrow.should_close.load(Ordering::Relaxed)
                {
                    trace!("Sockets empty, notify close");
                    notify_close.notify_one();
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

/// Share accepted-socket construction with HTTP so upgrades expose a Duplex,
/// rather than the native backend that lacks stream methods such as cork().
pub fn create_accepted_socket<'js>(
    ctx: &Ctx<'js>,
    allow_half_open: bool,
) -> Result<(Value<'js>, Class<'js, Socket<'js>>)> {
    build_accepted_socket(
        ctx,
        ServerOptions {
            allow_half_open,
            ..ServerOptions::default()
        },
    )
}

/// Build an accepted connection as the JS `net.Socket` class.
///
/// Returns the user-facing object plus the native handle taken out of it, so
/// both `process_stream` and the listener operate on one socket. Falls back to a
/// bare handle when the JS class is not registered yet (module still loading).
fn build_accepted_socket<'js>(
    ctx: &Ctx<'js>,
    options: ServerOptions,
) -> Result<(Value<'js>, Class<'js, Socket<'js>>)> {
    let ctor: Value = ctx.globals().get("__lexeNetSocketClass")?;
    let ctor = ctor.as_constructor().cloned();
    if let Some(ctor) = ctor {
        let opts = Object::new(ctx.clone())?;
        opts.set("allowHalfOpen", options.allow_half_open)?;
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
