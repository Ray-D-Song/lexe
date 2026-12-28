// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{
    io,
    net::{IpAddr, Shutdown, SocketAddr},
    str::FromStr,
    sync::{Arc, RwLock},
    time::Duration,
};

use lexe_context::CtxExtension;
use lexe_events::{EmitError, Emitter, EventEmitter, EventKey, EventList};
use lexe_stream::{
    readable::{ReadableStream, ReadableStreamInner},
    writable::{WritableStream, WritableStreamInner},
    SteamEvents,
};
use lexe_utils::{
    error::{socket_error, ErrorExtensions},
    event_loop::EventLoopRef,
    object::ObjectExt,
    perf::{self, PerfEntryKind},
    result::ResultExt,
    time,
};
use rquickjs::{
    class::{Trace, Tracer},
    function::Constructor,
    prelude::{OnceFn, Opt, Rest, This},
    CatchResultExt, Class, Ctx, Error, Exception, Function, IntoJs, JsLifetime, Object, Result,
    Value,
};
use socket2::{SockRef, TcpKeepalive};
#[cfg(windows)]
use tokio::net::windows::named_pipe::ClientOptions as NamedPipeClientOptions;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{lookup_host, tcp::OwnedWriteHalf, TcpStream},
    sync::oneshot::Receiver,
};
use tracing::trace;

use super::{
    ensure_access, get_address_parts, get_default_auto_select_family,
    get_default_auto_select_family_attempt_timeout, get_hostname, join_socket_io, BlockList,
    ReadyState, LOCALHOST,
};

impl<'js> SteamEvents<'js> for Socket<'js> {
    fn emit_close(this: Class<'js, Self>, ctx: &Ctx<'js>, had_error: bool) -> Result<()> {
        // A closed socket owns no further I/O: it must stop keeping the process
        // alive, exactly like Node releasing the handle at `close`.
        this.borrow().loop_ref.unreference();
        this.borrow_mut().release_control(false);
        let owner = this.borrow().js_owner.clone();
        let result = if let Some(ref owner) = owner {
            if let Ok(hook) = owner.get::<_, Function>("_onClose") {
                hook.call::<_, ()>((This(owner.clone()), had_error, this.clone()))
            } else {
                Self::emit_str(
                    this.clone(),
                    ctx,
                    "close",
                    vec![had_error.into_js(ctx)?],
                    false,
                )
            }
        } else {
            Self::emit_str(
                this.clone(),
                ctx,
                "close",
                vec![had_error.into_js(ctx)?],
                false,
            )
        };
        this.borrow_mut().js_owner = None;
        result
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportState {
    Attached,
    HandoffPending,
    Detached,
    Closed,
}

struct TcpConnectOptions<'js> {
    family: u8,
    local_address: Option<IpAddr>,
    local_port: Option<u16>,
    auto_select_family: bool,
    attempt_timeout_ms: u32,
    lookup: Option<Function<'js>>,
    block_list: Option<Class<'js, BlockList>>,
}

#[derive(Debug, Clone, Default)]
pub struct KeepAliveOptions {
    pub enabled: bool,
    pub initial_delay: Option<Duration>,
}

#[derive(Debug, Clone, Default)]
pub struct TcpSocketOptions {
    pub no_delay: Option<bool>,
    pub keep_alive: Option<KeepAliveOptions>,
}

#[rquickjs::class]
#[allow(dead_code)]
pub struct Socket<'js> {
    emitter: EventEmitter<'js>,
    readable_stream_inner: ReadableStreamInner<'js>,
    writable_stream_inner: WritableStreamInner<'js>,
    connecting: bool,
    destroyed: bool,
    pending: bool,
    local_address: Option<String>,
    local_family: Option<String>,
    local_port: Option<u16>,
    remote_address: Option<String>,
    remote_family: Option<String>,
    remote_port: Option<u16>,
    ready_state: ReadyState,
    allow_half_open: bool,
    transport_state: TransportState,
    // A listening server owns the connection until the successor transport
    // closes, even after the plaintext reader and writer have detached.
    pub(crate) handoff_closed: Option<tokio::sync::watch::Receiver<bool>>,
    tcp_options: TcpSocketOptions,
    /// Control handle for TCP socket options and force-close.
    tcp_control: Option<Arc<std::net::TcpStream>>,
    #[cfg(unix)]
    unix_control: Option<std::os::unix::net::UnixStream>,
    loop_ref: Arc<EventLoopRef>,
    unref: bool,
    /// The JS `net.Socket` (a Duplex) owning this handle, when one exists.
    ///
    /// Released at `destroy()`/`close` so the `this <-> _handle` cycle becomes
    /// collectable before runtime teardown (see `gc_obj_list`).
    js_owner: Option<Object<'js>>,
}

unsafe impl<'js> JsLifetime<'js> for Socket<'js> {
    type Changed<'to> = Socket<'to>;
}

impl<'js> Trace<'js> for Socket<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        self.emitter.trace(tracer);
        // The owning Duplex must stay alive while the handle holds it: an
        // untraced `Persistent` lets the collector free the object, and every
        // later restore hands out a dangling reference (which surfaces as
        // `TypeError: RustClass object expected` on the next class probe).
        self.js_owner.trace(tracer);
    }
}

impl<'js> Emitter<'js> for Socket<'js> {
    fn get_event_list(&self) -> Arc<RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }

    /// A Socket is a Duplex: the listener table lives on the JS object.
    fn emits_through_js() -> bool {
        true
    }

    fn js_owner(&self, _ctx: &Ctx<'js>) -> Option<Object<'js>> {
        self.js_owner.clone()
    }

    fn on_event_changed(&mut self, event: EventKey<'js>, added: bool) -> Result<()> {
        // A JS Duplex owns its own flow state. HTTP client sockets handed
        // directly to a CONNECT listener have no wrapper to resume reads.
        if self.js_owner.is_none() {
            self.readable_stream_inner.on_event_changed(event, added)?;
        }
        Ok(())
    }
}

impl<'js> ReadableStream<'js> for Socket<'js> {
    fn inner_mut(&mut self) -> &mut ReadableStreamInner<'js> {
        &mut self.readable_stream_inner
    }

    fn inner(&self) -> &ReadableStreamInner<'js> {
        &self.readable_stream_inner
    }
}

impl<'js> WritableStream<'js> for Socket<'js> {
    fn inner_mut(&mut self) -> &mut WritableStreamInner<'js> {
        &mut self.writable_stream_inner
    }

    fn inner(&self) -> &WritableStreamInner<'js> {
        &self.writable_stream_inner
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> Socket<'js> {
    #[qjs(get)]
    pub fn fd(&self) -> i32 {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            self.tcp_control
                .as_ref()
                .map(|s| s.as_raw_fd())
                .or_else(|| self.unix_control.as_ref().map(AsRawFd::as_raw_fd))
                .unwrap_or(-1)
        }
        #[cfg(not(unix))]
        {
            -1
        }
    }

    /// A sendHandle transfer gives the receiver a duplicate. Do not
    /// shutdown(2) the shared kernel socket when releasing our own copy.
    pub fn release_for_transfer(this: This<Class<'js, Self>>) {
        Self::destroy_inner(this, Opt(None), false);
    }

    pub fn adopt_fd(this: This<Class<'js, Self>>, ctx: Ctx<'js>, fd: i32) -> Result<bool> {
        #[cfg(unix)]
        {
            let stream = socket2::Socket::from(lexe_utils::io::duplicate_fd(fd).or_throw(&ctx)?);
            if stream.r#type().ok() != Some(socket2::Type::STREAM) {
                return Ok(false);
            }
            let Ok(addr) = stream.peer_addr() else {
                return Ok(false);
            };
            let half_open = this.borrow().allow_half_open;
            stream.set_nonblocking(true).or_throw(&ctx)?;
            let (read, write) = if addr.as_socket().is_some() {
                let stream = TcpStream::from_std(stream.into()).or_throw(&ctx)?;
                Self::set_addresses(&this, &ctx, &stream)?;
                Self::process_tcp_stream(&this, &ctx, stream, half_open)?
            } else if addr.is_unix() {
                let stream = UnixStream::from_std(stream.into()).or_throw(&ctx)?;
                Self::mark_connected(&this);
                Self::process_unix_stream(&this, &ctx, stream, half_open)?
            } else {
                return Ok(false);
            };
            let socket = this.0;
            ctx.clone().spawn_exit(async move {
                let had_error =
                    join_socket_io(&ctx, &socket, read, write, Self::is_detached).await?;
                socket.borrow_mut().release_control(false);
                Self::emit_close(socket, &ctx, had_error)
            })?;
            Ok(true)
        }
        #[cfg(not(unix))]
        {
            let _ = (this, ctx, fd);
            Ok(false)
        }
    }

    pub fn handle_factory(ctx: Ctx<'js>, opts: Opt<Object<'js>>) -> Result<Class<'js, Self>> {
        Self::ctor(ctx, opts)
    }

    /// Bind the owning JS Duplex so native events reach its EventEmitter.
    pub fn set_owner(this: This<Class<'js, Self>>, owner: Object<'js>) -> Result<Class<'js, Self>> {
        if let Some(list) = BlockList::option(&this, "blockList")? {
            owner.set("blockList", list)?;
        }
        this.borrow().loop_ref.register_owner(&owner)?;
        this.borrow_mut().js_owner = Some(owner);
        Ok(this.0)
    }

    /// The JS Duplex owning this handle. Read by the stream read loop so it can
    /// `push` into the JS object rather than the bare handle.
    #[qjs(get, enumerable)]
    pub fn js_owner_ref(&self) -> Option<Object<'js>> {
        self.js_owner.clone()
    }

    /// Whether the native writer has not started yet, so a write should wait.
    ///
    /// Only `Closed` means "no transport attached yet": the Duplex parks the
    /// write in its own `_writableState` until `connect`/`process_stream`
    /// attaches one. `Attached` writes immediately through, and
    /// `HandoffPending`/`Detached` are *permanently* unwritable (the transport
    /// belongs to a TLS/HTTP layer now), so those must reach the native write
    /// path and produce its error instead of being parked forever.
    #[qjs(get, enumerable)]
    pub fn transport_attached(&self) -> bool {
        self.transport_state != TransportState::Closed
    }

    #[qjs(get, enumerable)]
    pub fn write_queue_size(&self) -> usize {
        self.writable_stream_inner.write_queue_size()
    }

    // CONNECT hands the native socket to JS directly, without the usual
    // Duplex wrapper. Resume must also drain bytes already in the queue.
    pub fn pause(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        ReadableStream::pause(this)
    }

    pub fn resume(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<Class<'js, Self>> {
        ReadableStream::resume(this, ctx)
    }

    pub fn is_paused(this: This<Class<'js, Self>>) -> bool {
        ReadableStream::is_paused(this)
    }

    /// `_read` told us the consumer drained: let the native read loop continue.
    pub fn resume_reading(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow().readable_stream_inner.resume_reading();
        this.0
    }

    /// `pause()` told us to back off: park the native read loop.
    pub fn pause_reading(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow().readable_stream_inner.pause_reading();
        this.0
    }

    pub fn close(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        Self::destroy_inner(this, Opt(None), true)
    }

    pub fn reset_and_destroy(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        if let Some(control) = this.borrow().tcp_control.as_ref() {
            reset_tcp_linger(control);
        }
        Self::destroy_inner(this, Opt(None), false)
    }

    #[qjs(constructor)]
    pub fn ctor(ctx: Ctx<'js>, opts: Opt<Object<'js>>) -> Result<Class<'js, Self>> {
        let mut allow_half_open = false;
        let mut block_list = None;
        if let Some(opts) = opts.0 {
            block_list = BlockList::option(&opts, "blockList")?;
            if let Some(opt_allow_half_open) = opts.get_optional("allowHalfOpen")? {
                allow_half_open = opt_allow_half_open;
            }
        }

        let socket = Self::new(ctx, allow_half_open)?;
        if let Some(list) = block_list {
            socket.set("blockList", list)?;
        }
        Ok(socket)
    }

    #[qjs(get, enumerable)]
    pub fn connecting(&self) -> bool {
        self.connecting
    }

    #[qjs(get, enumerable)]
    pub fn pending(&self) -> bool {
        self.pending
    }

    /// Node-compatible: `!destroyed && !readableEnded`.
    #[qjs(get, enumerable)]
    pub fn readable(&self) -> bool {
        !self.destroyed && !self.readable_stream_inner.is_ended()
    }

    /// Node-compatible: `!destroyed && !writableFinished`.
    #[qjs(get, enumerable)]
    pub fn writable(&self) -> bool {
        !self.destroyed && !self.writable_stream_inner.is_finished()
    }

    #[qjs(get, enumerable)]
    pub fn destroyed(&self) -> bool {
        self.destroyed
    }

    #[qjs(get, enumerable)]
    pub fn readable_ended(&self) -> bool {
        self.readable_stream_inner.is_ended()
    }

    /// Node duplex semantics: finished write side that was not force-destroyed.
    #[qjs(get, enumerable)]
    pub fn writable_ended(&self) -> bool {
        self.writable_stream_inner.is_finished() && !self.writable_stream_inner.is_destroyed()
    }

    #[qjs(get, enumerable)]
    pub fn remote_address(&self) -> Option<String> {
        self.remote_address.clone()
    }

    /// Duplex serializes its writes and only re-enters after the preceding
    /// flush. Try the nonblocking TCP descriptor before copying the bytes
    /// into the asynchronous writer. TLS never uses this cleartext path.
    pub fn try_write(&self, chunk: rquickjs::TypedArray<'js, u8>) -> usize {
        use std::io::Write;
        if Self::blocks_transport_writes(self) || self.destroyed {
            return 0;
        }
        let (Some(socket), Some(bytes)) = (&self.tcp_control, chunk.as_bytes()) else {
            return 0;
        };
        socket.as_ref().write(bytes).unwrap_or(0)
    }

    pub fn write(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        value: Value<'js>,
        cb: Opt<Function<'js>>,
    ) -> Result<()> {
        if Self::blocks_transport_writes(&this.borrow()) {
            return Err(Exception::throw_message(
                &ctx,
                "Socket transport is not available for writes",
            ));
        }
        WritableStream::write_flushed(this, ctx.clone(), value, cb)?;
        Ok(())
    }

    pub fn end(this: This<Class<'js, Self>>, ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
        let mut args = args.0.into_iter();
        let first = args.next();
        let (value, callback) = match first {
            Some(value) if value.is_function() => (None, value.into_function()),
            Some(value) => (
                Some(value),
                args.next().and_then(|value| value.into_function()),
            ),
            None => (None, None),
        };
        if Self::blocks_transport_writes(&this.borrow()) {
            // A protocol that took ownership of the transport handles its
            // own shutdown. Finish the JS wrapper without a second FIN.
            if value.is_some() {
                return Err(Exception::throw_message(
                    &ctx,
                    "Socket transport is not available for writes",
                ));
            }
            if let Some(callback) = callback {
                callback.defer(())?;
            }
            return Ok(());
        }
        if let Some(value) = value {
            WritableStream::write_flushed(This(this.0.clone()), ctx.clone(), value, Opt(None))?;
        }
        let pending = WritableStream::inner_mut(&mut *this.borrow_mut()).queue_end(callback);
        if let Some(callback) = pending {
            callback.defer(())?;
        }
        Ok(())
    }

    pub fn destroy(this: This<Class<'js, Self>>, error: Opt<Value<'js>>) -> Class<'js, Self> {
        Self::destroy_inner(this, error, true)
    }

    fn destroy_inner(
        this: This<Class<'js, Self>>,
        error: Opt<Value<'js>>,
        shutdown: bool,
    ) -> Class<'js, Self> {
        {
            let mut borrow = this.borrow_mut();
            // When no I/O loop is active to call `emit_close`, release the JS owner now
            // so `this <-> _handle` doesn't pin GC objects across teardown.
            if matches!(borrow.transport_state, TransportState::Closed) && !borrow.connecting {
                borrow.js_owner = None;
            }
            borrow.release_control(shutdown);
        }
        this.borrow_mut().destroyed = true;
        // `destroy()` can happen before the connect path ever runs, so release
        // the loop reference here too (Node does it at close/destroy).
        this.borrow().loop_ref.unreference();
        ReadableStream::destroy(This(this.clone()), Opt(None));
        WritableStream::destroy(This(this.clone()), error);
        this.0
    }

    /// Node-compatible `socket.ref()` — keep the event loop alive while the socket is open.
    #[qjs(rename = "ref")]
    pub fn js_ref(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        {
            let mut handle = this.borrow_mut();
            handle.unref = false;
            if !handle.destroyed
                && (handle.connecting || !matches!(handle.ready_state, ReadyState::Closed))
            {
                handle.loop_ref.reference();
            }
        }
        this.0
    }

    /// Node-compatible `socket.unref()` — allow the process to exit if the socket is
    /// the only remaining handle.
    #[qjs(rename = "unref")]
    pub fn js_unref(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow_mut().unref = true;
        this.borrow().loop_ref.unreference();
        this.0
    }

    /// Node-compatible `socket.setNoDelay([noDelay])`. Defaults to `true`.
    pub fn set_no_delay(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        no_delay: Opt<bool>,
    ) -> Result<Class<'js, Self>> {
        let control = {
            let mut borrow = this.borrow_mut();
            let detached = borrow.transport_state == TransportState::Detached;
            match prepare_no_delay_option(&mut borrow.tcp_options, no_delay) {
                Some(enable) if !detached => borrow.tcp_control.clone().map(|c| (c, enable)),
                _ => None,
            }
        };

        if let Some((control, enable)) = control {
            control
                .set_nodelay(enable)
                .map_err(|err| Exception::throw_message(&ctx, &err.to_string()))?;
        }

        Ok(this.0)
    }

    /// Node-compatible `socket.setKeepAlive([enable[, initialDelay]])`.
    /// Only the traditional two-argument form is supported.
    #[qjs(rename = "setKeepAlive")]
    pub fn set_keep_alive_seconds(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        enable: Opt<Value<'js>>,
        delay: Opt<f64>,
    ) -> Result<Class<'js, Self>> {
        let millis = delay.0.map(|n| Value::new_float(ctx.clone(), n * 1000.0));
        Self::set_keep_alive(this, ctx, enable, Opt(millis))
    }

    #[qjs(skip)]
    pub fn set_keep_alive(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        enable: Opt<Value<'js>>,
        initial_delay: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let apply = {
            let mut borrow = this.borrow_mut();
            let detached = borrow.transport_state == TransportState::Detached;
            match prepare_keep_alive_option(&ctx, &mut borrow.tcp_options, enable, initial_delay)? {
                Some(options) if !detached => borrow.tcp_control.clone().map(|c| (c, options)),
                _ => None,
            }
        };

        if let Some((control, options)) = apply {
            apply_keep_alive(&control, &options)
                .map_err(|err| Exception::throw_message(&ctx, &err.to_string()))?;
        }

        Ok(this.0)
    }

    pub fn read(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        size: Opt<usize>,
    ) -> Result<Value<'js>> {
        ReadableStream::read(this, ctx, size)
    }

    #[qjs(get, enumerable)]
    pub fn local_address(&self) -> Option<String> {
        self.local_address.clone()
    }

    #[qjs(get, enumerable)]
    pub fn remote_family(&self) -> Option<String> {
        self.remote_family.clone()
    }

    #[qjs(get, enumerable)]
    pub fn local_family(&self) -> Option<String> {
        self.local_family.clone()
    }

    #[qjs(get, enumerable)]
    pub fn remote_port(&self) -> Option<u16> {
        self.remote_port
    }

    #[qjs(get, enumerable)]
    pub fn local_port(&self) -> Option<u16> {
        self.local_port
    }

    #[qjs(get, enumerable)]
    pub fn ready_state(&self) -> String {
        self.ready_state.to_string()
    }

    pub fn connect(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let args = args.0;

        let borrow = this.borrow();
        let allow_half_open = borrow.allow_half_open;
        if borrow.destroyed {
            return Err(Exception::throw_message(&ctx, "Socket destroyed"));
        }
        drop(borrow);

        let mut port = None;
        let mut host = String::from(LOCALHOST);
        let mut path = None;
        let mut listener = None;
        let mut last = None;
        let mut family: u8 = 0;
        let mut local_address = None;
        let mut local_port = None;
        let mut lookup = None;
        let owner = this.borrow().js_owner.clone();
        let socket = owner.as_ref().unwrap_or(&this);
        let mut block_list = BlockList::option(socket, "blockList")?;
        let mut auto_select_family = get_default_auto_select_family();
        let mut auto_select_family_attempt_timeout =
            get_default_auto_select_family_attempt_timeout();
        let mut connect_no_delay: Option<bool> = None;
        let mut connect_keep_alive: Option<bool> = None;
        let mut connect_keep_alive_initial_delay: Option<Value<'js>> = None;

        let mut args = args.into_iter();

        if let Some(first) = args.next() {
            if let Some(opts) = first.as_object() {
                if let Some(list) = BlockList::option(opts, "blockList")? {
                    socket.set("blockList", list.clone())?;
                    block_list = Some(list);
                }
                lookup = opts.get_optional("lookup")?;
                local_address = opts
                    .get_optional::<_, String>("localAddress")?
                    .and_then(|text| text.parse().ok());
                local_port = opts.get_optional("localPort")?;
                if let Some(port_val) = opts.get_optional::<_, Value>("port")? {
                    port = parse_port_value(&ctx, &port_val)?;
                }
                path = opts.get_optional("path")?;
                if let Some(host_arg) = opts.get_optional("host")? {
                    host = host_arg
                }
                if let Some(fam) = opts.get_optional::<_, i32>("family")? {
                    if !matches!(fam, 0 | 4 | 6) {
                        return Err(super::blocklist::throw_coded(
                            &ctx,
                            super::blocklist::CodedError::Type,
                            "ERR_INVALID_ARG_VALUE",
                            "The property 'options.family' must be one of: 0, 4, 6",
                        ));
                    }
                    family = fam as u8;
                }
                if let Some(asf) = opts.get_optional::<_, bool>("autoSelectFamily")? {
                    auto_select_family = asf;
                }
                if let Some(t) = opts.get_optional::<_, f64>("autoSelectFamilyAttemptTimeout")? {
                    let t = t.trunc();
                    if !(1.0..=2147483647.0).contains(&t) {
                        return Err(super::blocklist::throw_coded(
                            &ctx,
                            super::blocklist::CodedError::Range,
                            "ERR_OUT_OF_RANGE",
                            "The value of \"options.autoSelectFamilyAttemptTimeout\" is out of range",
                        ));
                    }
                    auto_select_family_attempt_timeout = t as u32;
                }
                connect_no_delay = opts.get_optional("noDelay")?;
                connect_keep_alive = opts.get_optional("keepAlive")?;
                connect_keep_alive_initial_delay = opts.get_optional("keepAliveInitialDelay")?;
            } else if let Some(path_arg) = first.as_string() {
                path = Some(path_arg.to_string()?);
            } else if let Some(port_arg) = first.as_int() {
                port = Some(port_arg as u16);
                if let Some(next) = args.next() {
                    if let Some(host_arg) = next.as_string() {
                        host = host_arg.to_string()?;
                    } else {
                        last = Some(next)
                    }
                }
            }
        }

        if let Some(last) = last.or_else(|| args.next()) {
            if let Some(cb) = last.as_function() {
                listener = Some(cb.to_owned());
            }
        }

        if path.is_none() && port.is_none() {
            return Err(Exception::throw_type(&ctx, "port or path are required"));
        }

        if let Some(path) = path.clone() {
            ensure_access(&ctx, &path)?;
        }
        if let Some(port) = port {
            let hostname = get_hostname(&host, port);
            ensure_access(&ctx, &hostname)?;
        }

        let this = this.0;

        if let Some(nd) = connect_no_delay {
            let _ = Self::set_no_delay(This(this.clone()), ctx.clone(), Opt(Some(nd)))?;
        }
        if connect_keep_alive.is_some() || connect_keep_alive_initial_delay.is_some() {
            let enable = Value::new_bool(ctx.clone(), connect_keep_alive.unwrap_or(false));
            let _ = Self::set_keep_alive(
                This(this.clone()),
                ctx.clone(),
                Opt(Some(enable)),
                Opt(connect_keep_alive_initial_delay),
            )?;
        }

        {
            let mut borrow = this.borrow_mut();
            borrow.connecting = true;
            if !borrow.unref {
                borrow.loop_ref.reference();
            }
        }

        let this2 = this.clone();

        if let Some(listener) = listener {
            Socket::add_event_listener_str(this.clone(), &ctx, "connect", listener, false, true)?;
        }

        let perf_start_ms = (port.is_some()
            && perf::has_observers(perf::rt_key_for_ctx(&ctx), PerfEntryKind::Net))
        .then(time::monotonic_elapsed_ms);

        ctx.clone().spawn_exit(async move {
            let ctx2 = ctx.clone();
            let ctx3 = ctx.clone();
            let this3 = this2.clone();
            if this3.borrow().destroyed {
                Socket::emit_close(this3.clone(), &ctx3, false)?;
                return Ok(());
            }
            let detail_path = perf_start_ms.as_ref().and_then(|_| path.clone());
            let detail_host = perf_start_ms.as_ref().map(|_| host.clone());
            let detail_port = port;
            let connect = async move {
                use lexe_utils::trace_events::{Span,json};
                let event = Span::begin("node,node.net,node.net.native", "connect", || {
                    if let Some(name) = &path {
                        json!({"path_type": if name.starts_with('\0') { "abstract" } else { "file" }, "pipe_path":name})
                    } else {
                        json!({"host":host,"port":port})
                    }
                });
                let (readable_done, writable_done) = if let Some(path) = path {
                    #[cfg(unix)]
                    {
                        let stream = match UnixStream::connect(&path).await {
                            Ok(stream) => stream,
                            Err(err) => {
                                return Err(socket_error(
                                    &ctx3, "connect", &err, &path, None, None,
                                )?
                                .throw())
                            },
                        };
                        Self::process_unix_stream(&this2, &ctx3, stream, allow_half_open)
                    }
                    #[cfg(windows)]
                    {
                        let client = loop {
                            match NamedPipeClientOptions::new().open(&path) {
                                Ok(client) => break client,
                                Err(err) if err.raw_os_error() == Some(231) => {
                                    tokio::time::sleep(Duration::from_millis(5)).await;
                                },
                                Err(err) => return Err(err).or_throw(&ctx3),
                            }
                        };
                        Self::mark_connected(&this2);
                        Self::process_io(&this2, &ctx3, client, allow_half_open)
                    }
                    #[cfg(all(not(unix), not(windows)))]
                    {
                        _ = path;
                        return Err(Exception::throw_type(
                            &ctx3,
                            "Unix domain sockets are not supported on this platform",
                        ));
                    }
                } else if let Some(port) = port {
                    let stream = Self::connect_tcp(
                        &this2,
                        &ctx3,
                        host,
                        port,
                        TcpConnectOptions {
                            family,
                            local_address,
                            local_port,
                            auto_select_family,
                            attempt_timeout_ms: auto_select_family_attempt_timeout,
                            lookup,
                            block_list,
                        },
                    )
                    .await?;
                    if this2.borrow().destroyed {
                        return Ok(());
                    }
                    Self::set_addresses(&this2, &ctx3, &stream)?;
                    Self::process_tcp_stream(&this2, &ctx3, stream, allow_half_open)
                } else {
                    unreachable!()
                }?;

                drop(event);
                // Start the join/cleanup task *before* emitting `connect`.
                // If a connect listener throws, tcp_control must still be released.
                let this4 = this2.clone();
                let ctx4 = ctx3.clone();
                ctx3.spawn_exit_simple(async move {
                    let _ = async {
                        let join_result = join_socket_io(
                            &ctx4,
                            &this4,
                            readable_done,
                            writable_done,
                            Socket::is_detached,
                        )
                        .await;
                        // Drop the option-control clone after drivers finish, even on error.
                        // This must not affect a normally closed primary stream.
                        this4.borrow_mut().release_control(false);
                        let had_error = join_result?;

                        if !matches!(
                            this4.borrow().transport_state,
                            TransportState::HandoffPending | TransportState::Detached
                        ) {
                            Socket::emit_close(this4, &ctx4, had_error)?;
                        }

                        Ok::<_, Error>(())
                    }
                    .await;
                    Ok(())
                });

                if let Some(start_ms) = perf_start_ms {
                    let dur = (time::monotonic_elapsed_ms() - start_ms).max(0.0);
                    perf::emit_node_entry(
                        &ctx3,
                        PerfEntryKind::Net,
                        "connect",
                        start_ms,
                        dur,
                        |ctx| {
                            let detail = Object::new(ctx.clone())?;
                            if let Some(p) = &detail_path {
                                detail.set("path", p.as_str())?;
                            } else {
                                if let Some(h) = &detail_host {
                                    detail.set("host", h.as_str())?;
                                }
                                if let Some(port_num) = detail_port {
                                    detail.set("port", port_num)?;
                                }
                            }
                            Ok(detail.into_value())
                        },
                    );
                }

                Socket::emit_str(this2.clone(), &ctx3, "connect", vec![], false)?;
                if !this2.borrow().destroyed {
                    Socket::emit_str(this2.clone(), &ctx3, "ready", vec![], false)?;
                }

                Ok::<_, Error>(())
            }
            .await;

            if let Err(err) = connect.catch(&ctx2) {
                if this3.borrow().destroyed || !this3.borrow().connecting {
                    return Ok(());
                }
                // A failed attempt has no I/O driver to release the handle or
                // emit close. Let Duplex.destroy deliver the error exactly once.
                let owner = {
                    let mut socket = this3.borrow_mut();
                    socket.connecting = false;
                    if socket.transport_state == TransportState::Closed {
                        socket.pending = false;
                        socket.js_owner.clone()
                    } else {
                        None
                    }
                };
                if let Some(owner) = owner {
                    let err = err.into_value(&ctx2)?;
                    let destroy: Function = owner.get("destroy")?;
                    return destroy.call((This(owner), err));
                }
                Err::<(), _>(err.throw(&ctx2)).emit_error("connect", &ctx2, this3)?;
            }
            Ok(())
        })?;

        Ok(this)
    }
}

impl<'js> Socket<'js> {
    // Dropping the plaintext halves during a handoff skips emit_close.
    // Release the duplicated descriptor there too, without shutting down
    // the transport now owned by TLS, HTTP/2 or an IPC recipient.
    pub(crate) fn release_control(&mut self, shutdown: bool) {
        if let Some(control) = self.tcp_control.take() {
            if shutdown {
                let _ = control.shutdown(Shutdown::Both);
            }
        }
        #[cfg(unix)]
        if let Some(control) = self.unix_control.take() {
            if shutdown {
                let _ = control.shutdown(Shutdown::Both);
            }
        }
    }

    /// Snapshot the socket's TCP control fd and pending TCP options (used during TLS handoff).
    pub fn tcp_control_and_options(&self) -> (Option<Arc<std::net::TcpStream>>, TcpSocketOptions) {
        (self.tcp_control.clone(), self.tcp_options.clone())
    }

    pub fn new(ctx: Ctx<'js>, allow_half_open: bool) -> Result<Class<'js, Self>> {
        let emitter = EventEmitter::new();

        let readable_stream_inner = ReadableStreamInner::new(emitter.clone(), false);
        let writable_stream_inner = WritableStreamInner::new(emitter.clone(), false);

        let rt_ptr = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        let rt_key = lexe_utils::event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
        let loop_ref = EventLoopRef::new_unreferenced_named(rt_key, "TCPSocketWrap");

        let instance = Class::instance(
            ctx,
            Self {
                emitter,
                connecting: false,
                destroyed: false,
                pending: true,
                ready_state: ReadyState::Closed,
                local_address: None,
                local_family: None,
                local_port: None,
                remote_address: None,
                remote_family: None,
                remote_port: None,
                readable_stream_inner,
                writable_stream_inner,
                allow_half_open,
                transport_state: TransportState::Closed,
                handoff_closed: None,
                tcp_options: TcpSocketOptions::default(),
                tcp_control: None,
                #[cfg(unix)]
                unix_control: None,
                loop_ref,
                unref: false,
                js_owner: None,
            },
        )?;
        Ok(instance)
    }

    pub fn is_detached(&self) -> bool {
        matches!(
            self.transport_state,
            TransportState::HandoffPending | TransportState::Detached
        )
    }

    async fn connect_tcp(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        host: String,
        port: u16,
        options: TcpConnectOptions<'js>,
    ) -> Result<TcpStream> {
        let TcpConnectOptions {
            mut family,
            auto_select_family,
            attempt_timeout_ms,
            lookup,
            block_list,
            local_address,
            local_port,
        } = options;
        if let Some(ip) = local_address {
            family = if ip.is_ipv4() { 4 } else { 6 };
        }
        let multiple = auto_select_family && family == 0;
        let resolved = if let Ok(ip) = IpAddr::from_str(&host) {
            vec![SocketAddr::new(ip, port)]
        } else {
            let custom_lookup = lookup.is_some();
            let result = if let Some(lookup) = lookup {
                lookup_addresses(ctx, lookup, &host, port, family, multiple, 0).await
            } else {
                match lookup_host((host.as_str(), port)).await {
                    Ok(list) => Ok(list
                        .filter(|addr| match family {
                            4 => addr.is_ipv4(),
                            6 => addr.is_ipv6(),
                            _ => true,
                        })
                        .collect()),
                    Err(_) => {
                        let err = lexe_utils::error::system_error(
                            ctx,
                            &format!("getaddrinfo ENOTFOUND {host}"),
                        )?;
                        err.as_object().set("code", "ENOTFOUND")?;
                        err.as_object().set("hostname", host.as_str())?;
                        err.as_object().set("syscall", "getaddrinfo")?;
                        Err(err.throw())
                    },
                }
            };
            let list = match result.catch(ctx) {
                Ok(addrs) if addrs.is_empty() && custom_lookup => {
                    this.borrow().loop_ref.unreference();
                    this.borrow_mut().connecting = false;
                    return Err(Exception::throw_message(ctx, "Lookup cancelled"));
                },
                Ok(addrs) => addrs,
                Err(caught) => {
                    let err = caught.into_value(ctx)?;
                    let absent = Value::new_undefined(ctx.clone());
                    Self::emit_str(
                        this.clone(),
                        ctx,
                        "lookup",
                        vec![
                            err.clone(),
                            absent.clone(),
                            absent,
                            host.as_str().into_js(ctx)?,
                        ],
                        false,
                    )?;
                    return Err(ctx.throw(err));
                },
            };
            let mut answers = Vec::new();
            for addr in list {
                if answers.contains(&addr) {
                    continue;
                }
                let family = if addr.is_ipv4() { 4 } else { 6 };
                Self::emit_str(
                    this.clone(),
                    ctx,
                    "lookup",
                    vec![
                        Value::new_null(ctx.clone()),
                        addr.ip().to_string().into_js(ctx)?,
                        family.into_js(ctx)?,
                        host.as_str().into_js(ctx)?,
                    ],
                    false,
                )?;
                if this.borrow().destroyed {
                    return Err(Exception::throw_message(ctx, "Socket closed during lookup"));
                }
                answers.push(addr);
                if !multiple {
                    break;
                }
            }
            answers
        };
        let Some(first) = resolved.first() else {
            return Err(crate::blocklist::throw_coded(
                ctx,
                crate::blocklist::CodedError::Type,
                "ERR_INVALID_IP_ADDRESS",
                "Invalid lookup address",
            ));
        };
        // Preserve the resolver's preferred family while alternating viable
        // IPv4 and IPv6 candidates. Only actual attempts are observable.
        let (first_family, second_family): (Vec<_>, Vec<_>) = resolved
            .iter()
            .copied()
            .partition(|addr| addr.is_ipv4() == first.is_ipv4());
        let mut ordered = Vec::with_capacity(resolved.len());
        for i in 0..first_family.len().max(second_family.len()) {
            ordered.extend(first_family.get(i).copied());
            ordered.extend(second_family.get(i).copied());
        }
        let multiple = multiple && ordered.len() > 1;
        // One live array per address race. Single-address connects never
        // install this property, and blocked destinations are not attempted.
        let attempts = if multiple {
            let addresses = rquickjs::Array::new(ctx.clone())?;
            let owner = this.borrow().js_owner.clone();
            owner
                .as_ref()
                .unwrap_or(this)
                .set("autoSelectFamilyAttemptedAddresses", addresses.clone())?;
            Some(addresses)
        } else {
            None
        };
        let mut errors = Vec::new();
        for (index, &addr) in ordered.iter().enumerate() {
            let ip = addr.ip().to_string();
            let network = if addr.is_ipv4() { 4 } else { 6 };
            let emit = |event: &str, err: Option<Value<'js>>| -> Result<()> {
                let mut args = vec![
                    ip.as_str().into_js(ctx)?,
                    port.into_js(ctx)?,
                    network.into_js(ctx)?,
                ];
                args.extend(err);
                Self::emit_str(this.clone(), ctx, event, args, false)
            };
            if BlockList::denies(block_list.as_ref(), addr.ip())? {
                let err = BlockList::blocked_error(ctx, addr.ip())?;
                if multiple {
                    emit("connectionAttemptFailed", Some(err.clone()))?;
                }
                errors.push(err);
                continue;
            }
            if let Some(attempts) = &attempts {
                attempts.set(attempts.len(), format!("{ip}:{port}"))?;
            }
            emit("connectionAttempt", None)?;
            if this.borrow().destroyed {
                break;
            }
            let local = if local_address.is_some() || local_port.is_some() {
                let wildcard = if addr.is_ipv4() {
                    IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)
                } else {
                    IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED)
                };
                Some(SocketAddr::new(
                    local_address.unwrap_or(wildcard),
                    local_port.unwrap_or(0),
                ))
            } else {
                None
            };
            let connect = async {
                if let Some(local) = local {
                    let socket = if addr.is_ipv4() {
                        tokio::net::TcpSocket::new_v4()?
                    } else {
                        tokio::net::TcpSocket::new_v6()?
                    };
                    // libuv enables SO_REUSEADDR on Unix for explicit TCP
                    // binds, including clients reusing a port in TIME_WAIT.
                    #[cfg(unix)]
                    socket.set_reuseaddr(true)?;
                    socket.bind(local)?;
                    socket.connect(addr).await
                } else {
                    TcpStream::connect(addr).await
                }
            };
            let result = if index + 1 < ordered.len() {
                match tokio::time::timeout(
                    Duration::from_millis(attempt_timeout_ms.max(10) as u64),
                    connect,
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => {
                        emit("connectionAttemptTimeout", None)?;
                        Err(io::Error::from(io::ErrorKind::TimedOut))
                    },
                }
            } else {
                connect.await
            };
            match result {
                Ok(stream) => return Ok(stream),
                Err(err) => {
                    let error =
                        socket_error(ctx, "connect", &err, &ip, Some(port), local)?.into_value();
                    if err.kind() != io::ErrorKind::TimedOut {
                        emit("connectionAttemptFailed", Some(error.clone()))?;
                    }
                    errors.push(error);
                },
            }
        }
        connect_failed(ctx, errors)
    }

    fn blocks_transport_writes(socket: &Socket<'_>) -> bool {
        matches!(
            socket.transport_state,
            TransportState::HandoffPending | TransportState::Detached
        )
    }

    pub fn track_handoff(&mut self) -> std::sync::Arc<tokio::sync::watch::Sender<bool>> {
        // Closing the last transport or explicitly shutting down the TCP
        // descriptor releases the listener. Nested owners keep weak senders.
        let (tx, rx) = tokio::sync::watch::channel(false);
        self.handoff_closed = Some(rx);
        std::sync::Arc::new(tx)
    }

    pub async fn begin_handoff(
        ctx: &Ctx<'js>,
        this: Class<'js, Socket<'js>>,
    ) -> Result<super::TransportHalves> {
        {
            let borrow = this.borrow();
            if borrow.destroyed {
                return Err(Exception::throw_message(ctx, "Socket destroyed"));
            }
            if borrow.transport_state != TransportState::Attached {
                return Err(Exception::throw_message(
                    ctx,
                    "Socket transport is not attached",
                ));
            }
            if borrow.ready_state != ReadyState::Open {
                return Err(Exception::throw_message(ctx, "Socket is not connected"));
            }
        }

        this.borrow_mut().transport_state = TransportState::HandoffPending;

        let result = super::take_transport(ctx, &this).await;
        if result.is_err() {
            ReadableStream::destroy(This(this.clone()), Opt(None));
            WritableStream::destroy(This(this.clone()), Opt(None));
        }
        let mut socket = this.borrow_mut();
        socket.loop_ref.unreference();
        socket.release_control(false);
        if result.is_ok() {
            socket.transport_state = TransportState::Detached;
        } else {
            socket.transport_state = TransportState::Closed;
            socket.destroyed = true;
        }
        result
    }

    pub fn process_tcp_stream(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        stream: TcpStream,
        allow_half_open: bool,
    ) -> Result<(Receiver<bool>, Receiver<bool>)> {
        let std_stream = stream.into_std().or_throw(ctx)?;
        let options = this.borrow().tcp_options.clone();
        apply_tcp_options(&std_stream, &options).or_throw(ctx)?;
        // A duplicate descriptor is useful for late socket options and IPC.
        // If accept just consumed the last slot, keep the original stream
        // usable and let the accept loop back off until a slot opens.
        this.borrow_mut().tcp_control = optional_control(std_stream.try_clone())
            .or_throw(ctx)?
            .map(Arc::new);

        let stream = match TcpStream::from_std(std_stream) {
            Ok(stream) => stream,
            Err(err) => {
                this.borrow_mut().release_control(false);
                return Err(Exception::throw_message(ctx, &err.to_string()));
            },
        };
        let (reader, writer) = stream.into_split();
        // Dropping Tokio's TCP write half implicitly calls shutdown(SHUT_WR).
        // That sends a FIN before SO_LINGER=0 can reset the connection on Linux.
        // End already shuts down explicitly. On destroy, just release this half
        // so the final descriptor close can apply the requested linger policy.
        match Self::process_stream(
            this,
            ctx,
            reader,
            writer,
            allow_half_open,
            OwnedWriteHalf::forget,
        ) {
            Ok(done) => Ok(done),
            Err(err) => {
                // Clear control handle if the stream driver failed to start.
                this.borrow_mut().release_control(false);
                Err(err)
            },
        }
    }

    /// Marks a socket supplied by a server listener as an already-open
    /// connection. Unlike an outbound `connect()`, there is no connect event
    /// or pending phase for an accepted socket.
    pub fn mark_connected(this: &Class<'js, Self>) {
        let mut socket = this.borrow_mut();
        socket.connecting = false;
        socket.pending = false;
        socket.ready_state = ReadyState::Open;
    }

    #[cfg(unix)]
    pub fn process_unix_stream(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        stream: UnixStream,
        allow_half_open: bool,
    ) -> Result<(Receiver<bool>, Receiver<bool>)> {
        use std::os::fd::AsRawFd;
        let copy =
            optional_control(lexe_utils::io::duplicate_fd(stream.as_raw_fd())).or_throw(ctx)?;
        this.borrow_mut().unix_control = copy.map(Into::into);
        Self::mark_connected(this);
        let (reader, writer) = stream.into_split();
        Self::process_stream(
            this,
            ctx,
            reader,
            writer,
            allow_half_open,
            tokio::net::unix::OwnedWriteHalf::forget,
        )
        .inspect_err(|_| this.borrow_mut().release_control(false))
    }

    pub fn process_io<T: AsyncRead + AsyncWrite + Send + 'static + 'js + Unpin>(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        stream: T,
        allow_half_open: bool,
    ) -> Result<(Receiver<bool>, Receiver<bool>)> {
        let (reader, writer) = tokio::io::split(stream);
        Self::process_stream(this, ctx, reader, writer, allow_half_open, drop)
    }

    fn process_stream<
        R: AsyncRead + Send + 'static + 'js + Unpin,
        W: AsyncWrite + Send + 'static + 'js + Unpin,
    >(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        reader: R,
        writer: W,
        allow_half_open: bool,
        release_write: fn(W),
    ) -> Result<(Receiver<bool>, Receiver<bool>)> {
        let loop_ref = this.borrow().loop_ref.clone();
        if !this.borrow().unref {
            loop_ref.reference();
        }
        // A JS `Duplex` owning this handle (`net.Socket`) gets the push-driven
        // loop: it owns flowing/paused and backpressure, so the classic
        // `ReadableStreamInner.state` machine must not run beside it. Everything
        // else keeps the untouched classic path.
        let owner = {
            let borrow = this.borrow();
            borrow.js_owner_ref()
        };
        // Duplex applies allowHalfOpen after its end listeners, then drains
        // queued writes through _final. Ending the native writer on EOF can
        // race the last echo writes that are still in the JS queue.
        let end_native = owner.is_none() && !allow_half_open;
        let end_this = this.clone();
        let on_end = move || {
            if end_native && !end_this.borrow().is_detached() {
                WritableStream::end(This(end_this.clone()));
            }
        };
        let readable_done = match owner.clone() {
            Some(owner) => ReadableStream::process_callback_loop_duplex(
                this.clone(),
                ctx,
                reader,
                on_end,
                owner,
                loop_ref.clone(),
            )?,
            None => ReadableStream::process_callback_loop(
                this.clone(),
                ctx,
                reader,
                on_end,
                loop_ref.clone(),
            )?,
        };
        let writable_done = WritableStream::process_loop_with_release(
            this.clone(),
            ctx,
            writer,
            Some(loop_ref),
            release_write,
        )?;

        trace!("Connected to stream");
        let mut borrow = this.borrow_mut();
        borrow.connecting = false;
        borrow.pending = false;
        borrow.ready_state = ReadyState::Open;
        borrow.transport_state = TransportState::Attached;
        drop(borrow);

        // Release a write the Duplex held back while no transport was attached.
        if let Some(owner) = owner {
            if let Ok(hook) = owner.get::<_, Value>("_onWritesReady") {
                if let Some(hook) = hook.as_function() {
                    hook.call::<_, ()>((This(owner.clone()),))?;
                }
            }
        }

        Ok((readable_done, writable_done))
    }

    pub fn set_addresses<'a>(
        this: &'a Class<'js, Self>,
        ctx: &Ctx<'js>,
        stream: &TcpStream,
    ) -> Result<()> {
        Self::set_address_pair(this, ctx, stream.peer_addr(), stream.local_addr())
    }

    pub fn set_address_pair(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        peer: std::io::Result<SocketAddr>,
        local: std::io::Result<SocketAddr>,
    ) -> Result<()> {
        let mut borrow = this.borrow_mut();

        let (remote_address, remote_port, remote_family) = get_address_parts(ctx, peer)?;
        borrow.remote_address = Some(remote_address);
        borrow.remote_port = Some(remote_port);
        borrow.remote_family = Some(remote_family);

        let (local_address, local_port, local_family) = get_address_parts(ctx, local)?;
        borrow.local_address = Some(local_address);
        borrow.local_port = Some(local_port);
        borrow.local_family = Some(local_family);

        drop(borrow);
        Ok(())
    }
}

pub async fn lookup_addresses<'js>(
    ctx: &Ctx<'js>,
    lookup: Function<'js>,
    host: &str,
    port: u16,
    family: u8,
    all: bool,
    hints: i32,
) -> Result<Vec<SocketAddr>> {
    let options = Object::new(ctx.clone())?;
    options.set(
        "family",
        if family == 0 {
            Value::new_undefined(ctx.clone())
        } else {
            Value::new_int(ctx.clone(), i32::from(family))
        },
    )?;
    options.set("hints", hints)?;
    if all {
        options.set("all", true)?;
    }
    // The callback may fire inline or after returning to the event loop.
    // Use the same address list for filtering and connecting (no second DNS lookup).
    let (tx, rx) = tokio::sync::oneshot::channel();
    let done = Function::new(
        ctx.clone(),
        OnceFn::new(
            move |err: Value<'js>, address: Opt<Value<'js>>, kind: Opt<u8>| {
                let _ = tx.send((err, address.0, kind.0));
            },
        ),
    )?;
    lookup.call::<_, ()>((host, options, done))?;
    let Ok((err, answer, kind)) = rx.await else {
        // A custom lookup may return without retaining or invoking the callback.
        return Ok(Vec::new());
    };
    if !err.is_null() && !err.is_undefined() {
        return Err(ctx.throw(err));
    }
    let invalid_address = || {
        crate::blocklist::throw_coded(
            ctx,
            crate::blocklist::CodedError::Type,
            "ERR_INVALID_IP_ADDRESS",
            "Invalid lookup address",
        )
    };
    let parse = |text: String, kind: Option<u8>| -> Result<SocketAddr> {
        let ip = text.parse::<IpAddr>().map_err(|_| invalid_address())?;
        let version = if ip.is_ipv4() { 4 } else { 6 };
        if kind != Some(version) || (family != 0 && family != version) {
            let kind = kind
                .map(|k| k.to_string())
                .unwrap_or_else(|| "undefined".into());
            let error = lexe_utils::error::system_error(
                ctx,
                &format!("Invalid address family: {kind} {host}:{port}"),
            )?;
            error
                .as_object()
                .set("code", "ERR_INVALID_ADDRESS_FAMILY")?;
            error.as_object().set("host", host)?;
            error.as_object().set("port", port)?;
            return Err(error.throw());
        }
        Ok(SocketAddr::new(ip, port))
    };
    let answer = answer.ok_or_else(invalid_address)?;
    if !all {
        return Ok(vec![parse(
            answer
                .as_string()
                .ok_or_else(invalid_address)?
                .to_string()?,
            kind,
        )?]);
    }
    let mut addresses = Vec::new();
    let records = answer.as_array().ok_or_else(invalid_address)?;
    for record in records.iter::<Object>() {
        let record = record?;
        let text: Value = record.get("address")?;
        let address = parse(
            text.as_string().ok_or_else(invalid_address)?.to_string()?,
            record.get("family")?,
        )?;
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    Ok(addresses)
}

fn connect_failed<'js>(ctx: &Ctx<'js>, mut errors: Vec<Value<'js>>) -> Result<TcpStream> {
    if errors.len() < 2 {
        return Err(match errors.pop() {
            Some(err) => ctx.throw(err),
            None => Exception::throw_message(ctx, "Connection failed"),
        });
    }
    let code = errors[0].get_optional::<_, String>("code")?;
    let ctor: Constructor = ctx.globals().get("AggregateError")?;
    let aggregate: Object = ctor.construct((errors, ""))?;
    if let Some(code) = code {
        aggregate.set("code", code)?;
    }
    Err(ctx.throw(aggregate.into_value()))
}

fn value_to_bool(value: &Value<'_>) -> bool {
    if let Some(b) = value.as_bool() {
        return b;
    }
    if let Some(n) = value.as_number() {
        return n != 0.0 && !n.is_nan();
    }
    if value.is_null() || value.is_undefined() {
        return false;
    }
    if let Some(s) = value.as_string() {
        return s.to_string().map(|s| !s.is_empty()).unwrap_or(false);
    }
    true
}

fn normalize_keep_alive_delay(ctx: &Ctx<'_>, value: Option<Value<'_>>) -> Result<u64> {
    let Some(value) = value else {
        return Ok(0);
    };
    if value.is_undefined() || value.is_null() {
        return Ok(0);
    }
    let Some(n) = value.as_number() else {
        return Err(Exception::throw_type(
            ctx,
            "The \"initialDelay\" argument must be of type number.",
        ));
    };
    if !n.is_finite() || n < 0.0 {
        return Err(Exception::throw_range(
            ctx,
            "The value of \"initialDelay\" is out of range.",
        ));
    }
    // Truncate toward zero; values under 1000ms become 0 seconds.
    Ok((n as u64) / 1000)
}

pub fn parse_port_value(ctx: &Ctx<'_>, value: &Value<'_>) -> Result<Option<u16>> {
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    if let Some(n) = value.as_number() {
        if !n.is_finite() || !(0.0..=65535.0).contains(&n) {
            return Err(Exception::throw_range(
                ctx,
                "Port should be >= 0 and < 65536.",
            ));
        }
        return Ok(Some(n as u16));
    }
    if let Some(s) = value.as_string() {
        let s = s.to_string()?;
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(Exception::throw_range(
                ctx,
                "Port should be >= 0 and < 65536.",
            ));
        }
        let port = trimmed
            .parse::<u16>()
            .map_err(|_| Exception::throw_range(ctx, "Port should be >= 0 and < 65536."))?;
        return Ok(Some(port));
    }
    Err(Exception::throw_type(
        ctx,
        "The \"port\" option must be of type number or string.",
    ))
}

pub fn prepare_no_delay_option(
    options: &mut TcpSocketOptions,
    no_delay: Opt<bool>,
) -> Option<bool> {
    let enable = no_delay.0.unwrap_or(true);
    if options.no_delay == Some(enable) {
        None
    } else {
        options.no_delay = Some(enable);
        Some(enable)
    }
}

pub fn prepare_keep_alive_option(
    ctx: &Ctx<'_>,
    options: &mut TcpSocketOptions,
    enable: Opt<Value<'_>>,
    initial_delay: Opt<Value<'_>>,
) -> Result<Option<KeepAliveOptions>> {
    let enabled = match enable.0 {
        Some(value) => value_to_bool(&value),
        None => false,
    };
    let delay_secs = normalize_keep_alive_delay(ctx, initial_delay.0)?;
    let delay = if delay_secs == 0 {
        None
    } else {
        Some(Duration::from_secs(delay_secs))
    };

    let prev_delay = options.keep_alive.as_ref().and_then(|ka| ka.initial_delay);
    // Keep prior delay when disabling so re-enable can reapply it.
    let saved_delay = delay.or(prev_delay);

    let next = KeepAliveOptions {
        enabled,
        initial_delay: if enabled {
            delay.or(prev_delay)
        } else {
            saved_delay
        },
    };

    let unchanged = options
        .keep_alive
        .as_ref()
        .map(|ka| ka.enabled == next.enabled && ka.initial_delay == next.initial_delay)
        == Some(true);

    if unchanged {
        Ok(None)
    } else {
        options.keep_alive = Some(next.clone());
        Ok(Some(next))
    }
}

pub fn reset_tcp_linger(stream: &std::net::TcpStream) {
    let _ = SockRef::from(stream).set_linger(Some(Duration::ZERO));
}

pub fn apply_keep_alive(
    stream: &std::net::TcpStream,
    options: &KeepAliveOptions,
) -> io::Result<()> {
    let sock = SockRef::from(stream);
    sock.set_keepalive(options.enabled)?;
    if options.enabled {
        if let Some(delay) = options.initial_delay {
            if !delay.is_zero() {
                let ka = TcpKeepalive::new().with_time(delay);
                sock.set_tcp_keepalive(&ka)?;
            }
            // delay == 0: enable keepalive only; keep the OS default idle timeout.
        }
    }
    Ok(())
}

fn optional_control<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    use lexe_utils::accept::{classify_accept_error, AcceptErrorAction};
    match result {
        Err(error) if classify_accept_error(&error) == AcceptErrorAction::BackoffAndRetry => {
            Ok(None)
        },
        result => result.map(Some),
    }
}

pub fn apply_tcp_options(
    stream: &std::net::TcpStream,
    options: &TcpSocketOptions,
) -> io::Result<()> {
    if let Some(no_delay) = options.no_delay {
        stream.set_nodelay(no_delay)?;
    }
    if let Some(ref keep_alive) = options.keep_alive {
        apply_keep_alive(stream, keep_alive)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lexe_test::{call_test, ModuleEvaluator};
    use rquickjs::{
        function::IntoArgs, module::Evaluated, prelude::Opt, prelude::This, Class, Ctx, FromJs,
        Module, Value,
    };
    use socket2::SockRef;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use crate::test_net;

    async fn server() -> u16 {
        // Use port 0 to let the OS assign an available port
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();

        // Spawn the accept loop so we can return the port immediately
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.set_nodelay(true).unwrap();

            // Read
            let mut buf = vec![0; 1024];
            let n = stream.read(&mut buf).await.unwrap();

            // Write
            stream.write_all(&buf[..n]).await.unwrap();
            stream.flush().await.unwrap();
        });

        port
    }

    async fn call_test_delay<'js, T, A>(
        ctx: &Ctx<'js>,
        module: &Module<'js, Evaluated>,
        args: A,
    ) -> T
    where
        T: FromJs<'js>,
        A: IntoArgs<'js>,
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
        call_test::<T, _>(ctx, module, args).await
    }

    #[tokio::test]
    async fn test_server_echo() {
        test_net(|ctx| {
            Box::pin(async move {
                // Start server and get OS-assigned port
                let port = server().await;

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test",
                    r#"
                        import { connect } from 'net';

                        export async function test(port) {
                            const socket = connect({ port });
                            const txData = "Hello World";
                            return new Promise((resolve, reject) => {
                                socket.on('connect', () => {
                                    socket.write(txData, (err) => {
                                        if (err) {
                                            reject(err);
                                        }
                                    });
                                });
                                socket.on('data', (rxData) => {
                                    resolve(rxData.toString() === txData);
                                });
                            });
                        }
                    "#,
                )
                .await
                .unwrap();

                let ok: bool = call_test_delay(&ctx, &module, (port,)).await;
                assert!(ok)
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_set_no_delay_default_and_pre_connect() {
        test_net(|ctx| {
            Box::pin(async move {
                let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                let port = listener.local_addr().unwrap().port();
                let (hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();
                tokio::spawn(async move {
                    let (_stream, _) = listener.accept().await.unwrap();
                    let _ = hold_rx.await;
                });

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test",
                    r#"
                        import { Socket } from 'net';
                        export async function test(port) {
                            const socket = new Socket();
                            const ret = socket.setNoDelay();
                            if (ret !== socket) return 'not-this';
                            return new Promise((resolve, reject) => {
                                socket.on('connect', () => {
                                    resolve(socket._handle);
                                });
                                socket.on('error', reject);
                                socket.setNoDelay(true);
                                socket.connect(port, '127.0.0.1');
                            });
                        }
                    "#,
                )
                .await
                .unwrap();

                let socket: Class<crate::Socket> = call_test_delay(&ctx, &module, (port,)).await;
                {
                    let borrow = socket.borrow();
                    assert_eq!(borrow.tcp_options.no_delay, Some(true));
                    let control = borrow.tcp_control.as_ref().expect("tcp_control");
                    assert!(control.nodelay().unwrap());
                }
                socket.borrow_mut().tcp_control = None;
                let _ = hold_tx.send(());
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_set_no_delay_toggle_after_connect() {
        test_net(|ctx| {
            Box::pin(async move {
                let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                let port = listener.local_addr().unwrap().port();
                let (hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();
                tokio::spawn(async move {
                    let (_stream, _) = listener.accept().await.unwrap();
                    let _ = hold_rx.await;
                });

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test",
                    r#"
                        import { connect } from 'net';
                        export async function test(port) {
                            const socket = connect({ port, host: '127.0.0.1' });
                            return new Promise((resolve, reject) => {
                                socket.on('connect', () => {
                                    // The OS and JS both default to Nagle enabled.
                                    // Force a genuine transition before checking the control socket.
                                    socket.setNoDelay(true);
                                    socket.setNoDelay(false);
                                    resolve(socket._handle);
                                });
                                socket.on('error', reject);
                            });
                        }
                    "#,
                )
                .await
                .unwrap();

                let socket: Class<crate::Socket> = call_test_delay(&ctx, &module, (port,)).await;
                {
                    let borrow = socket.borrow();
                    assert_eq!(borrow.tcp_options.no_delay, Some(false));
                    assert!(!borrow.tcp_control.as_ref().unwrap().nodelay().unwrap());
                }
                // Toggle back to true
                {
                    let this = This(socket.clone());
                    crate::Socket::set_no_delay(this, ctx.clone(), Opt(Some(true))).unwrap();
                    assert!(socket
                        .borrow()
                        .tcp_control
                        .as_ref()
                        .unwrap()
                        .nodelay()
                        .unwrap());
                }
                socket.borrow_mut().tcp_control = None;
                let _ = hold_tx.send(());
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_set_keep_alive_pre_and_post_connect() {
        test_net(|ctx| {
            Box::pin(async move {
                let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                let port = listener.local_addr().unwrap().port();
                let (hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();
                tokio::spawn(async move {
                    let (_stream, _) = listener.accept().await.unwrap();
                    let _ = hold_rx.await;
                });

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test",
                    r#"
                        import { Socket } from 'net';
                        export async function test(port) {
                            const socket = new Socket();
                            socket.setKeepAlive(true, 0);
                            return new Promise((resolve, reject) => {
                                socket.on('connect', () => {
                                    resolve(socket._handle);
                                });
                                socket.on('error', reject);
                                socket.connect(port, '127.0.0.1');
                            });
                        }
                    "#,
                )
                .await
                .unwrap();

                let socket: Class<crate::Socket> = call_test_delay(&ctx, &module, (port,)).await;
                {
                    let borrow = socket.borrow();
                    let ka = borrow.tcp_options.keep_alive.as_ref().unwrap();
                    assert!(ka.enabled);
                    assert!(ka.initial_delay.is_none());
                    let control = borrow.tcp_control.as_ref().unwrap();
                    assert!(SockRef::from(control.as_ref()).keepalive().unwrap());
                }

                // Immediately on connect path: set again with positive delay.
                {
                    let this = This(socket.clone());
                    crate::Socket::set_keep_alive(
                        this,
                        ctx.clone(),
                        Opt(Some(Value::new_bool(ctx.clone(), true))),
                        Opt(Some(Value::new_int(ctx.clone(), 3000))),
                    )
                    .unwrap();
                    let borrow = socket.borrow();
                    let ka = borrow.tcp_options.keep_alive.as_ref().unwrap();
                    assert_eq!(ka.initial_delay, Some(Duration::from_secs(3)));
                    assert!(SockRef::from(borrow.tcp_control.as_ref().unwrap().as_ref())
                        .keepalive()
                        .unwrap());
                }

                socket.borrow_mut().tcp_control = None;
                let _ = hold_tx.send(());
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_native_keep_alive_rejects_invalid_delay() {
        test_net(|ctx| {
            Box::pin(async move {
                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test",
                    r#"
                        import { Socket } from 'net';
                        export async function test() {
                            const socket = new Socket();
                            const cases = [];
                            for (const d of [-1, NaN, Infinity, -Infinity]) {
                                try {
                                    socket._handle.setKeepAlive(true, d);
                                    cases.push('ok');
                                } catch (e) {
                                    cases.push(e.name || 'Error');
                                }
                            }
                            return cases;
                        }
                    "#,
                )
                .await
                .unwrap();

                let cases: Vec<String> = call_test(&ctx, &module, ()).await;
                assert_eq!(cases.len(), 4);
                for c in cases {
                    assert_eq!(c, "RangeError");
                }
            })
        })
        .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_set_options_on_unix_socket_noop() {
        test_net(|ctx| {
            Box::pin(async move {
                let dir = std::env::temp_dir();
                let path = dir.join(format!("lexe-net-ka-{}.sock", std::process::id()));
                let _ = std::fs::remove_file(&path);
                let listener = tokio::net::UnixListener::bind(&path).unwrap();
                let path_str = path.to_string_lossy().to_string();
                let (hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();
                tokio::spawn(async move {
                    let (_stream, _) = listener.accept().await.unwrap();
                    let _ = hold_rx.await;
                });

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test",
                    r#"
                        import { connect } from 'net';
                        export async function test(path) {
                            const socket = connect(path);
                            return new Promise((resolve, reject) => {
                                socket.on('connect', () => {
                                    const a = socket.setNoDelay(true);
                                    const b = socket.setKeepAlive(true, 0);
                                    resolve(a === socket && b === socket);
                                });
                                socket.on('error', reject);
                            });
                        }
                    "#,
                )
                .await
                .unwrap();

                let ok: bool = call_test_delay(&ctx, &module, (path_str,)).await;
                assert!(ok);
                let _ = hold_tx.send(());
                let _ = std::fs::remove_file(&path);
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_connect_listener_throw_still_clears_tcp_control() {
        test_net(|ctx| {
            Box::pin(async move {
                let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                let port = listener.local_addr().unwrap().port();
                tokio::spawn(async move {
                    let (_stream, _) = listener.accept().await.unwrap();
                    // Hold until the client destroys / remote EOF completes join.
                    tokio::time::sleep(Duration::from_secs(5)).await;
                });

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test",
                    r#"
                        import { Socket } from 'net';
                        export async function test(port) {
                            const socket = new Socket();
                            return new Promise((resolve) => {
                                socket.on('connect', () => {
                                    // Join cleanup is scheduled before emit invokes this listener.
                                    throw new Error('connect listener boom');
                                });
                                socket.on('error', () => {
                                    // Tear down so rw_join completes and clears tcp_control.
                                    socket.destroy();
                                });
                                socket.on('close', () => resolve(socket._handle));
                                socket.connect(port, '127.0.0.1');
                            });
                        }
                    "#,
                )
                .await
                .unwrap();

                let socket: Class<crate::Socket> = call_test_delay(&ctx, &module, (port,)).await;

                assert!(
                    socket.borrow().tcp_control.is_none(),
                    "tcp_control must be cleared even if connect listener throws"
                );
            })
        })
        .await;
    }
}
