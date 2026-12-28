// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{
    io,
    net::Shutdown,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, RwLock,
    },
    task::{Context, Poll},
};

use lexe_context::CtxExtension;
use lexe_events::{Emitter, EventEmitter, EventKey, EventList};
use lexe_net::{
    apply_keep_alive, apply_tcp_options, prepare_keep_alive_option, prepare_no_delay_option,
    reset_tcp_linger, TcpSocketOptions, TransportState,
};
use lexe_stream::{
    impl_stream_events,
    readable::{ReadableStream, ReadableStreamInner},
    writable::{WritableStream, WritableStreamInner},
};
use lexe_utils::{
    error::ErrorExtensions, event_loop::EventLoopRef, object::ObjectExt, result::ResultExt,
};
use rquickjs::{
    class::{Trace, Tracer},
    prelude::{Opt, Rest, This},
    CatchResultExt, Class, Ctx, Exception, Function, IntoJs, JsLifetime, Null, Object, Result,
    Value,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::oneshot::Receiver;

use crate::backend::{
    inspect_client_connection, inspect_server_connection, ClientTlsStream, ServerTlsStream,
    TlsConnectionInfo, VerifyRecord,
};
use crate::certificate::{parse_cert_chain_der, parse_cert_der, CertObject};
use lexe_buffer::Buffer;

impl_stream_events!(TlsSocket);

#[derive(PartialEq)]
pub(crate) enum TlsRole {
    Client,
    Server,
}

#[derive(PartialEq)]
#[allow(dead_code)]
enum ReadyState {
    Opening,
    Open,
    Closed,
    ReadOnly,
    WriteOnly,
}

impl ReadyState {
    fn to_string(&self) -> String {
        String::from(match self {
            ReadyState::Opening => "opening",
            ReadyState::Open => "open",
            ReadyState::Closed => "closed",
            ReadyState::ReadOnly => "readOnly",
            ReadyState::WriteOnly => "writeOnly",
        })
    }
}

#[rquickjs::class(rename = "TLSSocket")]
pub struct TlsSocket<'js> {
    emitter: EventEmitter<'js>,
    readable_stream_inner: ReadableStreamInner<'js>,
    writable_stream_inner: WritableStreamInner<'js>,
    pub(crate) connecting: bool,
    pub(crate) destroyed: bool,
    pub(crate) pending: bool,
    pub(crate) local_address: Option<String>,
    pub(crate) local_family: Option<String>,
    pub(crate) local_port: Option<u16>,
    pub(crate) remote_address: Option<String>,
    pub(crate) remote_family: Option<String>,
    pub(crate) remote_port: Option<u16>,
    ready_state: ReadyState,
    #[allow(dead_code)]
    allow_half_open: bool,
    pub(crate) issuer_certs: Option<Vec<Vec<u8>>>,
    pub(crate) secure_connecting: bool,
    pub(crate) authorized: bool,
    chain_error: Option<String>,
    pub(crate) authorization_error: Option<Value<'js>>,
    alpn_protocol: Option<String>,
    pub(crate) servername: Option<String>,
    protocol: Option<String>,
    shared_sigalgs: Vec<String>,
    cipher_name: Option<String>,
    cipher_standard_name: Option<String>,
    peer_certs: Vec<CertObject>,
    pub(crate) local_cert_der: Option<Vec<u8>>,
    pub(crate) session_reused: bool,
    // Client tickets are consumed exactly once, before the handshake.
    // secure_connecting stays true while the provider is already running.
    pub(crate) accepting_session: bool,
    pub(crate) pending_session: Option<Vec<u8>>,
    pub(crate) trace_records: Arc<AtomicBool>,
    received_ticket: bool,
    pub(crate) sessions: Option<tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>>,
    pub(crate) session_slot: Arc<Mutex<Option<Vec<u8>>>>,
    pub(crate) check_server_identity_cb: Option<Function<'js>>,
    tcp_options: TcpSocketOptions,
    pub(crate) tcp_control: Option<Arc<std::net::TcpStream>>,
    pub(crate) listener: Option<std::sync::Weak<tokio::sync::watch::Sender<bool>>>,
    transport: crate::transport::Control,
    pub(crate) transport_state: TransportState,
    pub(crate) loop_ref: Arc<EventLoopRef>,
    /// The JS `tls.TLSSocket` (a `net.Socket`, hence a Duplex) owning this
    /// handle. Same split as `net.Socket`: the native class is only the
    /// transport backend.
    js_owner: Option<Object<'js>>,
}

unsafe impl<'js> JsLifetime<'js> for TlsSocket<'js> {
    type Changed<'to> = TlsSocket<'to>;
}

impl<'js> Trace<'js> for TlsSocket<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        self.emitter.trace(tracer);
        self.authorization_error.trace(tracer);
        if let Some(cb) = &self.check_server_identity_cb {
            cb.trace(tracer);
        }
        // Keep the owning Duplex alive while this handle holds it.
        self.js_owner.trace(tracer);
    }
}

impl<'js> Emitter<'js> for TlsSocket<'js> {
    fn get_event_list(&self) -> Arc<RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }

    /// A TLSSocket is a `net.Socket`, hence a Duplex: listeners live on the JS
    /// object, exactly like `net.Socket`.
    fn emits_through_js() -> bool {
        true
    }

    fn js_owner(&self, _ctx: &Ctx<'js>) -> Option<Object<'js>> {
        self.js_owner.clone()
    }

    fn on_event_changed(&mut self, _event: EventKey<'js>, _added: bool) -> Result<()> {
        // Readable/writable state belongs to the JS Duplex; mirroring listener
        // changes here would give `ReadableStreamInner.state` a second say.
        Ok(())
    }
}

impl<'js> ReadableStream<'js> for TlsSocket<'js> {
    fn before_read(this: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        Self::drain_sessions(this, ctx)
    }

    fn read_error(ctx: &Ctx<'js>, err: io::Error) -> rquickjs::Error {
        if err.kind() == io::ErrorKind::ConnectionReset {
            return match lexe_utils::error::read_connection_reset(ctx, err.raw_os_error()) {
                Ok(error) => error.throw(),
                Err(error) => error,
            };
        }
        let message = err.to_string();
        let code = crate::error::client_error_code(&message).unwrap_or("ERR_SSL_PROTOCOL_ERROR");
        crate::error::throw_tls_error(ctx, code, &message, &[])
    }

    fn inner_mut(&mut self) -> &mut ReadableStreamInner<'js> {
        &mut self.readable_stream_inner
    }

    fn inner(&self) -> &ReadableStreamInner<'js> {
        &self.readable_stream_inner
    }
}

impl<'js> WritableStream<'js> for TlsSocket<'js> {
    fn inner_mut(&mut self) -> &mut WritableStreamInner<'js> {
        &mut self.writable_stream_inner
    }

    fn inner(&self) -> &WritableStreamInner<'js> {
        &self.writable_stream_inner
    }

    fn shutdown_complete(&self, error: &io::Error) -> bool {
        // After EOF, the peer may have gone away before our reciprocal
        // close_notify. The writer has already flushed all application bytes.
        error.kind() == io::ErrorKind::NotConnected
            || ((self.destroyed || self.readable_stream_inner.is_ended())
                && matches!(
                    error.kind(),
                    io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                ))
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> TlsSocket<'js> {
    /// Bind the owning JS `tls.TLSSocket` so native events reach it.
    pub fn set_owner(this: This<Class<'js, Self>>, owner: Object<'js>) -> Result<Class<'js, Self>> {
        this.borrow().loop_ref.register_owner(&owner)?;
        this.borrow_mut().js_owner = Some(owner);
        Ok(this.0)
    }

    /// The JS TLSSocket owning this handle.
    #[qjs(get, enumerable)]
    pub fn js_owner_ref(&self) -> Option<Object<'js>> {
        self.js_owner.clone()
    }

    #[qjs(get, enumerable)]
    pub fn write_queue_size(&self) -> usize {
        self.writable_stream_inner.write_queue_size()
    }

    /// Whether a write can reach the TLS transport right now.
    ///
    /// `tls.connect` needs the handshake to finish before bytes can flow, so
    /// this stays false while the socket is still connecting. Unlike
    /// `net.Socket`, there is no "permanently unwritable" state here: a
    /// destroyed socket is rejected by the write path itself.
    #[qjs(get, enumerable)]
    pub fn transport_attached(&self) -> bool {
        !self.secure_connecting && !self.destroyed
    }

    /// Use the same handshake driver for accepted TCP sockets, STARTTLS,
    /// tunnels and pipes. A JS Duplex supplies its own event-loop lifetime.
    pub fn starttls_server(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        source: Value<'js>,
        options: Object<'js>,
    ) -> Result<()> {
        this.borrow_mut().accepting_session = false;
        let server = match options.get::<_, Option<Class<crate::server::Server>>>("_tlsConfig")? {
            Some(config) => config.borrow().clone(),
            None => crate::server::Server::new(ctx.clone(), options)?,
        };
        if crate::client::net_handle_of(&source).is_some() {
            this.borrow().loop_ref.reference();
        }
        let target = this.0;
        ctx.clone().spawn_exit(async move {
            if let Err(err) = server.run(ctx.clone(), target.clone(), source).await {
                let value = err.into_value(&ctx)?;
                if !target.borrow().destroyed {
                    Self::fail_connect(target, &ctx, value)?;
                }
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Create the native backend for the JS `tls.TLSSocket` class.
    ///
    /// `allowHalfOpen` defaults to true: TLS sessions are half-open by nature
    /// (a `close_notify` only ends one direction), and the JS layer decides the
    /// user-visible behaviour — the same split Bun uses.
    /// `_read`/`resume` told us the consumer drained: wake the native reader.
    pub fn resume_reading(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow().readable_stream_inner.resume_reading();
        this.0
    }

    /// `pause()` told us to back off: park the native read loop.
    pub fn pause_reading(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow().readable_stream_inner.pause_reading();
        this.0
    }

    pub fn reset_and_destroy(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        if let Some(control) = this.borrow().tcp_control.as_ref() {
            reset_tcp_linger(control);
        }
        Self::destroy_inner(this, Opt(None), false)
    }

    /// Node-compatible `socket.setNoDelay([noDelay])`. Defaults to `true`.
    pub fn set_no_delay(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        no_delay: Opt<bool>,
    ) -> Result<Class<'js, Self>> {
        let control = {
            let mut borrow = this.borrow_mut();
            match prepare_no_delay_option(&mut borrow.tcp_options, no_delay) {
                Some(enable) => borrow.tcp_control.clone().map(|c| (c, enable)),
                None => None,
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
    pub fn set_keep_alive(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        enable: Opt<Value<'js>>,
        initial_delay: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let apply = {
            let mut borrow = this.borrow_mut();
            match prepare_keep_alive_option(&ctx, &mut borrow.tcp_options, enable, initial_delay)? {
                Some(options) => borrow.tcp_control.clone().map(|c| (c, options)),
                None => None,
            }
        };

        if let Some((control, options)) = apply {
            apply_keep_alive(&control, &options)
                .map_err(|err| Exception::throw_message(&ctx, &err.to_string()))?;
        }

        Ok(this.0)
    }

    #[qjs(get, enumerable)]
    pub fn encrypted(&self) -> bool {
        true
    }

    #[qjs(get, enumerable)]
    pub fn secure_connecting(&self) -> bool {
        self.secure_connecting
    }

    #[qjs(get, rename = "_secureEstablished")]
    fn secure_established(&self) -> bool {
        !self.secure_connecting && self.protocol.is_some()
    }

    #[qjs(get, enumerable)]
    pub fn authorized(&self) -> bool {
        self.authorized
    }

    #[qjs(get, enumerable)]
    pub fn authorization_error(&self) -> Option<Value<'js>> {
        self.authorization_error.clone()
    }

    #[qjs(get, enumerable)]
    pub fn alpn_protocol(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        if let Some(protocol) = &self.alpn_protocol {
            protocol.clone().into_js(&ctx)
        } else {
            false.into_js(&ctx)
        }
    }

    #[qjs(get, enumerable)]
    pub fn servername(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        match &self.servername {
            Some(name) => name.as_str().into_js(&ctx),
            None => false.into_js(&ctx),
        }
    }

    #[qjs(get, enumerable)]
    pub fn connecting(&self) -> bool {
        self.connecting
    }

    #[qjs(get, enumerable)]
    pub fn pending(&self) -> bool {
        self.pending
    }

    /// Same semantics as `net.Socket.readable`.
    #[qjs(get, enumerable)]
    pub fn readable(&self) -> bool {
        !self.destroyed && !self.readable_stream_inner.is_ended()
    }

    /// Same semantics as `net.Socket.writable`.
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

    #[qjs(get, enumerable)]
    pub fn writable_ended(&self) -> bool {
        self.writable_stream_inner.is_finished() && !self.writable_stream_inner.is_destroyed()
    }

    #[qjs(get, enumerable)]
    pub fn remote_address(&self) -> Option<String> {
        self.remote_address.clone()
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

    /// Same as `net.Socket.ref`.
    #[qjs(rename = "ref")]
    pub fn js_ref(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        {
            let socket = this.borrow();
            // A queued resume can run after destroy or a protocol handoff.
            // Such a handle has no future I/O that could release a new ref.
            if !socket.destroyed && socket.transport_state == TransportState::Attached {
                socket.loop_ref.reference();
            }
        }
        this.0
    }

    /// Same as `net.Socket.unref`.
    #[qjs(rename = "unref")]
    pub fn js_unref(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow().loop_ref.unreference();
        this.0
    }

    pub fn export_keying_material(
        &self,
        ctx: Ctx<'js>,
        length: usize,
        label: String,
        context: Opt<Value<'js>>,
    ) -> Result<Value<'js>> {
        if length == 0 || length > 65535 {
            return Err(Exception::throw_range(&ctx, "Invalid TLS exporter length"));
        }
        let bytes = context
            .0
            .filter(|v| !v.is_undefined())
            .map(|v| lexe_utils::bytes::ObjectBytes::from(&ctx, &v)?.into_bytes(&ctx))
            .transpose()?;
        let exported = self
            .transport
            .export(length, &label, bytes.as_deref())
            .map_err(|msg| Exception::throw_message(&ctx, &msg))?;
        Buffer(exported).into_js(&ctx)
    }

    pub fn finished(&self, peer: bool) -> Option<Buffer> {
        self.transport.finished(peer).map(Buffer)
    }

    pub fn negotiated_group(&self) -> Option<&'static str> {
        self.transport.group()
    }

    pub fn write(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        value: Value<'js>,
        cb: Opt<Function<'js>>,
    ) -> Result<bool> {
        WritableStream::do_write(this, ctx, value, Opt(Some(cb.0)), true)
    }

    pub fn end(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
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
        if let Some(value) = value {
            WritableStream::write_flushed(This(this.0.clone()), ctx.clone(), value, Opt(None))?;
        }
        let complete = this.borrow_mut().writable_stream_inner.queue_end(callback);
        if let Some(cb) = complete {
            cb.call::<_, ()>(())?;
        }
        Ok(this.0)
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
            // Drop the owner eagerly so the `this <-> _handle` cycle is collectable
            // before runtime teardown (same reason as `net.Socket::destroy`).
            borrow.js_owner = None;
            borrow.destroyed = true;
            if let Some(control) = borrow.tcp_control.take() {
                // Writable gives already-submitted writes one poll before
                // cancellation. Do not shut the descriptor down underneath
                // such a write. A blocked write still loses to destroy_rx.
                if shutdown
                    && borrow.writable_stream_inner.write_queue_size() == 0
                    && control.shutdown(Shutdown::Both).is_ok()
                {
                    // A destroyed idle TLS socket no longer owns an active
                    // connection. Do not wait for the read task to observe EOF.
                    if let Some(guard) = borrow.listener.take().and_then(|l| l.upgrade()) {
                        guard.send_replace(true);
                    }
                }
            }
            borrow.loop_ref.unreference();
        }
        ReadableStream::destroy(This(this.clone()), Opt(None));
        WritableStream::destroy(This(this.clone()), error);
        this.0
    }

    pub fn read(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        size: Opt<usize>,
    ) -> Result<Value<'js>> {
        ReadableStream::read(this, ctx, size)
    }

    #[qjs(get)]
    pub fn fd(&self) -> i32 {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            self.tcp_control
                .as_ref()
                .map(|s| s.as_raw_fd())
                .unwrap_or(-1)
        }
        #[cfg(not(unix))]
        {
            -1
        }
    }

    pub fn verify_error(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        // The low-level SSL verification result describes the certificate
        // chain. The subsequent hostname check has its own authorizationError.
        match &self.chain_error {
            Some(code) => Ok(crate::error::tls_error(&ctx, code, code, &[])?.into_value()),
            None => Null.into_js(&ctx),
        }
    }

    pub fn get_peer_certificate(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        detailed: Opt<bool>,
    ) -> Result<Value<'js>> {
        let borrow = this.borrow();
        let cert = borrow.peer_certs.first();
        if cert.is_none() {
            return Object::new(ctx.clone())?.into_js(&ctx);
        }
        let cert = cert.unwrap();
        let obj = if detailed.0.unwrap_or(false) {
            cert.to_js_object_detailed(&ctx)?
        } else {
            cert.to_js_object(&ctx)?
        };
        obj.into_js(&ctx)
    }

    pub fn get_certificate(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let borrow = this.borrow();
        if let Some(der) = &borrow.local_cert_der {
            if let Ok(cert) = parse_cert_der(der) {
                return cert.to_js_object(&ctx)?.into_js(&ctx);
            }
        }
        Object::new(ctx.clone())?.into_js(&ctx)
    }

    pub fn get_cipher(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let borrow = this.borrow();
        let Some(name) = &borrow.cipher_name else {
            return Null.into_js(&ctx);
        };
        let obj = Object::new(ctx.clone())?;
        obj.set("name", name.clone())?;
        let standard_name = borrow
            .cipher_standard_name
            .as_deref()
            .unwrap_or(name.as_str());
        obj.set("standardName", standard_name)?;
        let version = borrow
            .protocol
            .as_deref()
            .map(crate::version::normalize_protocol_name)
            .unwrap_or_else(|| "TLSv1.2".to_string());
        obj.set("version", version)?;
        obj.into_js(&ctx)
    }

    pub fn get_shared_sigalgs(&self) -> Vec<String> {
        self.shared_sigalgs.clone()
    }

    pub fn get_protocol(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<Value<'js>> {
        if let Some(protocol) = &this.borrow().protocol {
            protocol.clone().into_js(&ctx)
        } else {
            Null.into_js(&ctx)
        }
    }

    pub fn enable_trace(&self) {
        self.trace_records.store(true, Ordering::Relaxed);
    }

    pub fn set_session(&mut self, ctx: Ctx<'js>, session: Value<'js>) -> Result<()> {
        if self.accepting_session && !self.destroyed {
            self.pending_session = Some(
                lexe_utils::bytes::ObjectBytes::from(&ctx, &session)?
                    .as_bytes(&ctx)?
                    .to_vec(),
            );
        }
        Ok(())
    }

    pub fn is_session_reused(this: This<Class<'js, Self>>) -> bool {
        this.borrow().session_reused
    }

    pub fn get_session(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let slot = this
            .borrow()
            .session_slot
            .lock()
            .ok()
            .and_then(|g| g.clone());
        match slot {
            Some(bytes) => Buffer(bytes).into_js(&ctx),
            None => rquickjs::Undefined.into_js(&ctx),
        }
    }

    #[qjs(rename = "getTLSTicket")]
    pub fn get_tls_ticket(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<Value<'js>> {
        if !this.borrow().received_ticket && !this.borrow().session_reused {
            return Undefined.into_js(&ctx);
        }
        Self::get_session(this, ctx)
    }
}

impl<'js> TlsSocket<'js> {
    pub(crate) fn emit_session(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        token: Vec<u8>,
    ) -> Result<()> {
        {
            let mut socket = this.borrow_mut();
            if socket.session_reused {
                return Ok(());
            }
            socket.received_ticket = true;
            if let Ok(mut slot) = socket.session_slot.lock() {
                *slot = Some(token.clone());
            };
        }
        Self::emit_str(
            this.clone(),
            ctx,
            "session",
            vec![Buffer(token).into_js(ctx)?],
            false,
        )?;
        Ok(())
    }

    // A TLS read may deliver both a session ticket and the first HTTP
    // response. A request started by the response handler must see the new
    // ticket even if the standalone notification task hasn't run yet.
    pub(crate) fn drain_sessions(this: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        loop {
            let token = this
                .borrow_mut()
                .sessions
                .as_mut()
                .and_then(|rx| rx.try_recv().ok());
            let Some(token) = token else { return Ok(()) };
            Self::emit_session(this, ctx, token)?;
        }
    }

    pub fn new(ctx: Ctx<'js>, allow_half_open: bool) -> Result<Class<'js, Self>> {
        let emitter = EventEmitter::new();
        let readable_stream_inner = ReadableStreamInner::new(emitter.clone(), false);
        let writable_stream_inner = WritableStreamInner::new(emitter.clone(), false);

        let rt_ptr = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        let rt_key = lexe_utils::event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);

        Class::instance(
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
                secure_connecting: true,
                authorized: false,
                issuer_certs: None,
                chain_error: None,
                authorization_error: None,
                alpn_protocol: None,
                servername: None,
                protocol: None,
                shared_sigalgs: Vec::new(),
                cipher_name: None,
                cipher_standard_name: None,
                peer_certs: Vec::new(),
                local_cert_der: None,
                session_reused: false,
                received_ticket: false,
                sessions: None,
                session_slot: Arc::new(Mutex::new(None)),
                accepting_session: true,
                pending_session: None,
                trace_records: Arc::default(),
                check_server_identity_cb: None,
                tcp_options: TcpSocketOptions::default(),
                tcp_control: None,
                listener: None,
                transport: Default::default(),
                transport_state: TransportState::Attached,
                loop_ref: EventLoopRef::new_referenced_named(rt_key, "TLSWrap"),
                js_owner: None,
            },
        )
    }

    pub fn handle_factory(ctx: Ctx<'js>, opts: Opt<Object<'js>>) -> Result<Class<'js, Self>> {
        let mut allow_half_open = true;
        if let Some(opts) = opts.0 {
            if let Some(v) = opts.get_optional("allowHalfOpen")? {
                allow_half_open = v;
            }
        }
        // A constructed TLSSocket may never be connected to a transport.
        let handle = Self::new(ctx, allow_half_open)?;
        handle.borrow().loop_ref.unreference();
        Ok(handle)
    }

    pub fn apply_connection_info(&mut self, ctx: &Ctx<'js>, info: &TlsConnectionInfo) {
        self.protocol = info
            .protocol
            .as_ref()
            .map(|p| crate::version::normalize_protocol_name(p));
        self.cipher_name = info.cipher.clone();
        self.cipher_standard_name = info
            .cipher_standard_name
            .clone()
            .or_else(|| info.cipher.clone());
        if let Some(alpn) = &info.alpn_protocol {
            self.alpn_protocol = Some(String::from_utf8_lossy(alpn).to_string());
        }
        if !info.peer_certs.is_empty() {
            if let Ok(certs) = parse_cert_chain_der(&info.peer_certs) {
                self.peer_certs = certs;
            }
        }
        if let Some(der) = &info.local_cert {
            self.local_cert_der = Some(der.clone());
        }
        self.session_reused = info.session_reused;
        self.chain_error = info.chain_error.as_ref().map(|err| {
            crate::error::client_error_code(err)
                .unwrap_or(err)
                .to_owned()
        });
        self.authorization_error = self
            .chain_error
            .as_ref()
            .and_then(|code| code.as_str().into_js(ctx).ok());
    }

    pub fn emit_close(this: Class<'js, Self>, ctx: &Ctx<'js>, had_error: bool) -> Result<()> {
        if matches!(
            this.borrow().transport_state,
            TransportState::HandoffPending | TransportState::Detached
        ) {
            let mut borrow = this.borrow_mut();
            borrow.tcp_control = None;
            borrow.loop_ref.unreference();
            return Ok(());
        }
        let owner = this.borrow().js_owner.clone();
        let result = if let Some(ref owner) = owner {
            if let Ok(hook) = owner.get::<_, Function>("_onClose") {
                hook.call::<_, ()>((This(owner.clone()), had_error))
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
        let mut borrow = this.borrow_mut();
        borrow.js_owner = None;
        borrow.tcp_control = None;
        borrow.loop_ref.unreference();
        result
    }

    pub fn fail_connect(this: Class<'js, Self>, ctx: &Ctx<'js>, error: Value<'js>) -> Result<()> {
        {
            let mut borrow = this.borrow_mut();
            borrow.secure_connecting = false;
            borrow.connecting = false;
            borrow.pending = false;
            borrow.ready_state = ReadyState::Closed;
            borrow.destroyed = true;
            borrow.tcp_control = None;
        }
        // Listeners live on the JS TLSSocket. Let its EventEmitter decide if
        // the error is unhandled, and release the handle even if emit throws.
        let emitted = Self::emit_str(this.clone(), ctx, "error", vec![error], false).catch(ctx);
        let closed = Self::emit_close(this, ctx, true);
        emitted.map_err(|err| err.throw(ctx))?;
        closed
    }

    pub(crate) fn finish_client_handshake(
        this: Class<'js, Self>,
        ctx: Ctx<'js>,
        stream: ClientTlsStream<crate::transport::Io>,
        reject_unauthorized: bool,
        hostname: &str,
        verify_record: Option<Arc<Mutex<VerifyRecord>>>,
    ) -> std::result::Result<crate::transport::Connection, Value<'js>> {
        let mut info = inspect_client_connection(&stream, verify_record.as_ref());
        if let Some(anchors) = &this.borrow().issuer_certs {
            if let Some(last) = info.peer_certs.last() {
                let mut chain = vec![crate::pem::der_to_pem("CERTIFICATE", last)];
                crate::certificate::append_issuers(&mut chain, anchors, true);
                info.peer_certs
                    .extend(crate::pem::pem_certs_to_der(&chain[1..]).unwrap_or_default());
            }
        }
        let stream = this.borrow_mut().transport.attach(stream);
        Self::complete_handshake(
            this,
            &ctx,
            info,
            Some(hostname),
            reject_unauthorized,
            TlsRole::Client,
        )
        .map_err(|err| {
            err.into_value(&ctx)
                .unwrap_or_else(|_| Undefined.into_value(ctx.clone()))
        })?;
        Ok(stream)
    }

    pub(crate) fn finish_server_handshake(
        this: Class<'js, Self>,
        ctx: Ctx<'js>,
        stream: ServerTlsStream<crate::transport::Io>,
        request_cert: bool,
        reject_unauthorized: bool,
        context: &crate::secure_context::SecureContext,
        selected_local_cert: Arc<Mutex<Option<Vec<u8>>>>,
    ) -> std::result::Result<crate::transport::Connection, Value<'js>> {
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        {
            this.borrow_mut().shared_sigalgs =
                crate::backend::signature_names(stream.get_ref().1.shared_signature_schemes());
        }
        let info = inspect_server_connection(
            &stream,
            request_cert,
            reject_unauthorized,
            context,
            &selected_local_cert,
        );
        // Without a certificate request the connection is allowed, but no
        // client identity has been verified.
        let stream = this.borrow_mut().transport.attach(stream);
        Self::complete_handshake(
            this,
            &ctx,
            info,
            None,
            request_cert && reject_unauthorized,
            TlsRole::Server,
        )
        .map_err(|err| {
            err.into_value(&ctx)
                .unwrap_or_else(|_| Undefined.into_value(ctx.clone()))
        })?;
        Ok(stream)
    }

    fn complete_handshake(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        info: TlsConnectionInfo,
        identity_hostname: Option<&str>,
        reject_unauthorized: bool,
        role: TlsRole,
    ) -> Result<()> {
        {
            let mut borrow = this.borrow_mut();
            borrow.apply_connection_info(ctx, &info);
        }

        let chain_authorized = info.chain_authorized;

        if !chain_authorized && reject_unauthorized {
            let err_msg = info
                .chain_error
                .unwrap_or_else(|| "certificate verification failed".to_string());
            return Err(Exception::from_message(ctx.clone(), &err_msg)?.throw());
        }

        let identity_error = if role == TlsRole::Client && chain_authorized {
            // Release the native borrow before invoking user code.
            let (leaf, cb) = {
                let state = this.borrow();
                (
                    state.peer_certs.first().cloned(),
                    state.check_server_identity_cb.clone(),
                )
            };
            crate::identity::check_peer_identity(
                ctx,
                identity_hostname.unwrap_or(""),
                leaf.as_ref(),
                cb,
            )?
        } else {
            None
        };
        let identity_ok = identity_error.is_none();
        if reject_unauthorized {
            if let Some(err) = &identity_error {
                return Err(ctx.throw(err.clone()));
            }
        }

        {
            let mut borrow = this.borrow_mut();
            borrow.authorized = if role == TlsRole::Server {
                chain_authorized
            } else {
                chain_authorized && identity_ok
            };
            if let Some(err) = identity_error {
                let code = err.as_object().and_then(|o| {
                    o.get::<_, Option<String>>("code")
                        .ok()
                        .flatten()
                        .or_else(|| o.get::<_, Option<String>>("message").ok().flatten())
                });
                borrow.authorization_error = Some(match code {
                    Some(code) => code.into_js(ctx)?,
                    None => err,
                });
            }
            borrow.secure_connecting = false;
            borrow.connecting = false;
            borrow.pending = false;
            borrow.ready_state = ReadyState::Open;
            if role == TlsRole::Server {
                borrow.servername = info.client_servername.clone();
            }
        }

        // These are user callbacks after a completed handshake. A thrown
        // exception must reach uncaughtException, never a TLS error handler.
        let owner = this.borrow().js_owner.clone();
        if let Some(owner) = owner {
            let key = rquickjs::Symbol::new_global(ctx.clone(), "lexe.tls.handshake")?;
            if let Some(notify) = owner.get::<_, Option<rquickjs::Function>>(key)? {
                if let Err(err) = notify
                    .call::<_, ()>((This(owner), role == TlsRole::Client))
                    .catch(ctx)
                {
                    lexe_context::report_callback_error(ctx, err);
                }
                return Ok(());
            }
        }
        if let Err(err) = Self::emit_str(this.clone(), ctx, "secure", vec![], false).catch(ctx) {
            lexe_context::report_callback_error(ctx, err);
        } else if role == TlsRole::Client {
            if let Err(err) = Self::emit_str(this, ctx, "secureConnect", vec![], false).catch(ctx) {
                lexe_context::report_callback_error(ctx, err);
            }
        }
        Ok(())
    }

    pub fn process_split_io<R, W>(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        reader: R,
        writer: W,
        allow_half_open: bool,
    ) -> Result<(Receiver<bool>, Receiver<bool>)>
    where
        R: AsyncRead + Send + Unpin + 'js + 'static,
        W: AsyncWrite + Send + Unpin + 'js + 'static,
    {
        let this2 = this.clone();
        let this3 = this.clone();
        let loop_ref = this.borrow().loop_ref.clone();
        // Same dispatch as `net.Socket`: a JS `tls.TLSSocket` owns flowing,
        // buffering and backpressure, so the push-driven loop runs instead of
        // the classic state machine. A bare handle keeps the classic path.
        let owner = this.borrow().js_owner.clone();
        let end_this = this3.clone();
        // With a JS owner the native read loop never shuts the write half:
        // TLS ends one direction at a time, so half-open is always honoured
        // natively and the user-visible behaviour is decided in JS
        // (`_onEof` -> `end()` + `writeAfterFIN`), as in Bun.
        let end_write_half_on_eof = owner.is_none() && !allow_half_open;
        let on_end = move || {
            if end_write_half_on_eof && !end_this.borrow().destroyed {
                WritableStream::end(This(end_this.clone()));
            }
        };
        let reader = CloseNotifyEofReader(reader);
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
        let writable_done = WritableStream::process_loop(this2, ctx, writer, Some(loop_ref))?;

        // TLS bytes can flow now; release a write the Duplex held back while
        // the handshake was still pending.
        if let Some(owner) = owner {
            if let Ok(hook) = owner.get::<_, Value>("_onWritesReady") {
                if let Some(hook) = hook.as_function() {
                    hook.call::<_, ()>((This(owner),))?;
                }
            }
        }

        Ok((readable_done, writable_done))
    }

    pub fn mark_tcp_connected(this: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        let mut borrow = this.borrow_mut();
        borrow.connecting = true;
        borrow.pending = false;
        borrow.ready_state = ReadyState::Opening;
        drop(borrow);
        Self::emit_str(this.clone(), ctx, "connect", vec![], false)?;
        Ok(())
    }

    pub fn set_addresses_from_tcp(
        this: &Class<'js, Self>,
        _ctx: &Ctx<'js>,
        stream: &tokio::net::TcpStream,
    ) -> Result<()> {
        let mut borrow = this.borrow_mut();
        if let Ok(addr) = stream.peer_addr() {
            borrow.remote_address = Some(addr.ip().to_string());
            borrow.remote_port = Some(addr.port());
            borrow.remote_family = Some(if addr.is_ipv4() {
                "IPv4".to_string()
            } else {
                "IPv6".to_string()
            });
        }
        if let Ok(addr) = stream.local_addr() {
            borrow.local_address = Some(addr.ip().to_string());
            borrow.local_port = Some(addr.port());
            borrow.local_family = Some(if addr.is_ipv4() {
                "IPv4".to_string()
            } else {
                "IPv6".to_string()
            });
        }
        drop(borrow);
        Ok(())
    }

    pub fn attach_tcp_stream(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        stream: tokio::net::TcpStream,
    ) -> Result<tokio::net::TcpStream> {
        Self::set_addresses_from_tcp(this, ctx, &stream)?;
        let std_stream = stream.into_std().or_throw(ctx)?;
        let control = Arc::new(std_stream.try_clone().or_throw(ctx)?);
        let options = this.borrow().tcp_options.clone();
        if let Err(err) = apply_tcp_options(&control, &options) {
            return Err(Exception::throw_message(ctx, &err.to_string()));
        }
        this.borrow_mut().tcp_control = Some(control);
        match tokio::net::TcpStream::from_std(std_stream) {
            Ok(stream) => Ok(stream),
            Err(err) => {
                this.borrow_mut().tcp_control = None;
                Err(Exception::throw_message(ctx, &err.to_string()))
            },
        }
    }

    pub fn adopt_tcp_control(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        control: Option<Arc<std::net::TcpStream>>,
        mut net_options: TcpSocketOptions,
    ) -> Result<()> {
        let tls_options = {
            let mut borrow = this.borrow_mut();
            let tls_only = borrow.tcp_options.clone();
            if tls_only.no_delay.is_some() {
                net_options.no_delay = tls_only.no_delay;
            }
            if tls_only.keep_alive.is_some() {
                net_options.keep_alive = tls_only.keep_alive.clone();
            }
            borrow.tcp_options = net_options;
            borrow.tcp_control = control.clone();
            tls_only
        };

        if let Some(control) = control {
            if let Err(err) = apply_tcp_options(&control, &tls_options) {
                return Err(Exception::throw_message(ctx, &err.to_string()));
            }
        }
        Ok(())
    }

    pub async fn begin_http2_handoff(
        ctx: &Ctx<'js>,
        this: Class<'js, Self>,
    ) -> Result<lexe_net::TransportHalves> {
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
        }

        this.borrow_mut().transport_state = TransportState::HandoffPending;

        let result = lexe_net::take_transport(ctx, &this).await;
        if result.is_err() {
            ReadableStream::destroy(This(this.clone()), Opt(None));
            WritableStream::destroy(This(this.clone()), Opt(None));
        }
        let mut socket = this.borrow_mut();
        socket.loop_ref.unreference();
        socket.tcp_control = None;
        if result.is_ok() {
            socket.transport_state = TransportState::Detached;
        } else {
            socket.transport_state = TransportState::Closed;
            socket.destroyed = true;
        }
        result
    }
}

struct CloseNotifyEofReader<R>(R);

impl<R: AsyncRead + Unpin> AsyncRead for CloseNotifyEofReader<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let filled_before = buf.filled().len();
        match Pin::new(&mut self.0).poll_read(cx, buf) {
            Poll::Ready(Err(err))
                if err.kind() == io::ErrorKind::UnexpectedEof
                    && err.to_string().contains("close_notify") =>
            {
                debug_assert_eq!(buf.filled().len(), filled_before);
                Poll::Ready(Ok(()))
            },
            other => other,
        }
    }
}

pub async fn rw_join<'js>(
    ctx: &Ctx<'js>,
    socket: &Class<'js, TlsSocket<'js>>,
    readable_done: Receiver<bool>,
    writable_done: Receiver<bool>,
) -> Result<bool> {
    lexe_net::join_socket_io(ctx, socket, readable_done, writable_done, |s| {
        matches!(
            s.transport_state,
            TransportState::HandoffPending | TransportState::Detached
        )
    })
    .await
}

use rquickjs::Undefined;
