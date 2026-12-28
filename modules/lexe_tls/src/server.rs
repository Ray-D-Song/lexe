// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//! Listening and socket accounting belong to net.Server. This object owns
//! the per-server handshake policy shared by TCP, pipes and STARTTLS.
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use crate::backend::{accept, new_server_shared_state, AcceptOptions, ServerSharedState};
use crate::options::parse_server_options;
use crate::secure_context::{secure_context_from_value, SecureContext};
use crate::sni::SniRegistry;
use crate::tls_socket::{rw_join, TlsSocket};
use rquickjs::{class::Trace, Class, Ctx, Exception, Function, JsLifetime, Object, Result, Value};
#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
use rquickjs::{
    prelude::{Opt, This},
    Array,
};
#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
use tokio::sync::oneshot;
#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
mod callbacks;

#[derive(Clone)]
#[rquickjs::class]
pub struct Server<'js> {
    handshake_timeout: Option<Duration>,
    session_timeout: u32,
    context: Arc<SecureContext>,
    sni_registry: Arc<RwLock<SniRegistry>>,
    sni_callback: Option<Function<'js>>,
    alpn_callback: Option<Function<'js>>,
    shared_state: Arc<ServerSharedState>,
    ticket_keys: Option<[u8; 48]>,
    session_id: String,
    request_cert: bool,
    reject_unauthorized: bool,
}

unsafe impl<'js> JsLifetime<'js> for Server<'js> {
    type Changed<'to> = Server<'to>;
}

impl<'js> Trace<'js> for Server<'js> {
    fn trace<'a>(&self, tracer: rquickjs::class::Tracer<'a, 'js>) {
        self.sni_callback.trace(tracer);
        self.alpn_callback.trace(tracer);
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> Server<'js> {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'js>, options: Object<'js>) -> Result<Self> {
        let parsed = parse_server_options(&ctx, options.clone().into_value())?;
        let context = match parsed.secure_context.clone() {
            Some(c) => c,
            None => SecureContext::from_js_options(&ctx, &parsed)?,
        };
        let ms = options
            .get::<_, Option<u64>>("handshakeTimeout")?
            .unwrap_or(120000);
        Ok(Self {
            handshake_timeout: (ms != 0).then(|| Duration::from_millis(ms)),
            session_timeout: options
                .get::<_, Option<u32>>("sessionTimeout")?
                .filter(|&seconds| seconds != 0)
                .unwrap_or(crate::backend::DEFAULT_SESSION_TIMEOUT),
            context: Arc::new(context),
            sni_registry: Default::default(),
            sni_callback: options.get("SNICallback")?,
            alpn_callback: options.get("ALPNCallback")?,
            shared_state: new_server_shared_state(),
            ticket_keys: None,
            session_id: options
                .get::<_, Option<String>>("sessionIdContext")?
                .unwrap_or_default(),
            request_cert: parsed.request_cert,
            reject_unauthorized: parsed.reject_unauthorized,
        })
    }

    pub fn get_ticket_keys(&mut self, ctx: Ctx<'js>) -> Result<lexe_buffer::Buffer> {
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        {
            if self.ticket_keys.is_none() {
                let keys = crate::backend::random_ticket_keys()
                    .map_err(|e| Exception::throw_message(&ctx, e))?;
                self.use_ticket_keys(keys, Some(self.shared_state.clone()));
            }
            Ok(lexe_buffer::Buffer(self.ticket_keys.unwrap().to_vec()))
        }
        #[cfg(not(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola")))]
        Err(crate::error::throw_option_not_supported(&ctx, "ticketKeys"))
    }

    pub fn set_ticket_keys(&mut self, ctx: Ctx<'js>, value: Value<'js>) -> Result<()> {
        let bytes = lexe_utils::bytes::ObjectBytes::from(&ctx, &value)?;
        let keys: [u8; 48] = bytes
            .as_bytes(&ctx)?
            .try_into()
            .map_err(|_| Exception::throw_range(&ctx, "Expected 48 bytes of ticket keys"))?;
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        {
            self.use_ticket_keys(keys, None);
            Ok(())
        }
        #[cfg(not(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola")))]
        {
            let _ = keys;
            Err(crate::error::throw_option_not_supported(&ctx, "ticketKeys"))
        }
    }

    pub fn set_secure_context(&mut self, ctx: Ctx<'js>, value: Value<'js>) -> Result<()> {
        self.context = secure_context_from_value(&ctx, value)?;
        self.shared_state = new_server_shared_state();
        self.ticket_keys = None;
        Ok(())
    }

    pub fn add_context(
        &mut self,
        ctx: Ctx<'js>,
        hostname: String,
        value: Value<'js>,
    ) -> Result<()> {
        let context = secure_context_from_value(&ctx, value)?;
        self.sni_registry.write().unwrap().insert(hostname, context);
        self.shared_state = new_server_shared_state();
        self.ticket_keys = None;
        Ok(())
    }
}

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
fn callback_error(ctx: &Ctx<'_>, error: rquickjs::Error) -> String {
    if error.is_exception() {
        let ex = ctx.catch();
        if let Some(msg) = ex
            .as_object()
            .and_then(|o| o.get::<_, String>("message").ok())
        {
            return msg;
        }
    }
    error.to_string()
}

fn handshake_error(ctx: &Ctx<'_>, error: &str) -> rquickjs::Error {
    let code = crate::error::server_error_code(error).unwrap_or("ERR_SSL_HANDSHAKE_FAILURE");
    let message = match code {
        "ERR_SSL_WRONG_VERSION_NUMBER" => "SSL routines::wrong version number",
        "ERR_SSL_NO_SUITABLE_SIGNATURE_ALGORITHM" => {
            "SSL routines::no suitable signature algorithm"
        },
        "ECONNRESET" => "socket hang up",
        _ => error,
    };
    crate::error::throw_tls_error(ctx, code, message, &[])
}

impl<'js> Server<'js> {
    #[cfg(all(
        unix,
        any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola")
    ))]
    pub fn cluster_sessions(&mut self, ctx: Ctx<'js>, fd: i32) -> Result<()> {
        if self.ticket_keys.is_none()
            && !self.request_cert
            && self.sni_callback.is_none()
            && self.alpn_callback.is_none()
            && self.context.crls.is_empty()
            && self.sni_registry.read().unwrap().is_empty()
        {
            let scope = crate::backend::session_namespace(
                &self.context,
                &self.session_id,
                self.reject_unauthorized,
            );
            self.shared_state = crate::cluster::state(&ctx, fd, scope)?;
        }
        Ok(())
    }

    #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
    fn use_ticket_keys(&mut self, keys: [u8; 48], existing: Option<Arc<ServerSharedState>>) {
        // Callback-selected contexts and SNI mappings are private to this
        // server. Equal bytes alone do not make those policies equivalent.
        self.shared_state = if self.sni_callback.is_some()
            || self.alpn_callback.is_some()
            || !self.sni_registry.read().unwrap().is_empty()
        {
            existing.unwrap_or_else(new_server_shared_state)
        } else {
            crate::backend::scoped_server_state(
                &self.context,
                self.request_cert,
                self.reject_unauthorized,
                &self.session_id,
                &keys,
                existing,
            )
        };
        self.ticket_keys = Some(keys);
    }

    async fn negotiate(
        self,
        ctx: &Ctx<'js>,
        tls_socket: &Class<'js, TlsSocket<'js>>,
        owner: Object<'js>,
        tcp_stream: crate::transport::Io,
    ) -> Result<crate::transport::Connection> {
        let Self {
            sni_registry,
            sni_callback,
            alpn_callback,
            shared_state,
            session_timeout,
            request_cert,
            reject_unauthorized,
            context,
            ..
        } = self;
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        let mut active_context = context;
        #[cfg(feature = "tls-openssl")]
        let active_context = context;
        // The outer timeout includes JS callbacks as well as transport IO.
        let handshake_timeout = None;
        let selected_local_cert = Arc::new(Mutex::new(None));
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        let callbacks = callbacks::Callbacks::from_owner(&owner)?;
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        let accept_result: std::result::Result<
            crate::backend::ServerTlsStream<crate::transport::Io>,
            Box<dyn std::error::Error + Send + Sync>,
        > = if callbacks.is_some()
            || sni_callback.is_some()
            || alpn_callback.is_some()
            || !sni_registry.read().unwrap().is_empty()
        {
            match crate::backend::accept_client_hello(tcp_stream, handshake_timeout).await {
                Ok(start) => {
                    let (servername, offered_alpn) = {
                        let ch = start.client_hello();
                        let sn = ch.server_name().unwrap_or("").to_string();
                        let protos: Vec<String> = ch
                            .alpn()
                            .map(|it| it.map(|p| String::from_utf8_lossy(p).to_string()).collect())
                            .unwrap_or_default();
                        (sn, protos)
                    };

                    if !servername.is_empty() {
                        tls_socket.borrow_mut().servername = Some(servername.clone());
                        // The SNI callback can fail before a secure event. Its
                        // owner and tlsClientError must still expose the name.
                        owner.set("servername", servername.as_str())?;
                    }
                    let mut sni_err: Option<Box<dyn std::error::Error + Send + Sync>> = None;
                    if let Some(sni_cb) = sni_callback.filter(|_| !servername.is_empty()) {
                        let (tx, rx) = oneshot::channel::<
                            std::result::Result<Option<Arc<SecureContext>>, String>,
                        >();
                        let tx_slot = Arc::new(Mutex::new(Some(tx)));
                        let resolve_fn = Function::new(
                            ctx.clone(),
                            move |err_val: Opt<Value<'js>>,
                                  ctx_val: Opt<Value<'js>>|
                                  -> Result<()> {
                                let outcome = if let Some(err_val) =
                                    err_val.0.filter(|v| !v.is_null() && !v.is_undefined())
                                {
                                    let msg = err_val
                                        .as_object()
                                        .and_then(|o| o.get::<_, String>("message").ok())
                                        .or_else(|| {
                                            err_val.as_string().and_then(|s| s.to_string().ok())
                                        })
                                        .unwrap_or_else(|| "SNICallback failed".to_string());
                                    Err(msg)
                                } else if let Some(val) = ctx_val.0 {
                                    if val.is_null() || val.is_undefined() {
                                        Ok(None)
                                    } else {
                                        SecureContext::from_handle(&val)
                                            .map_err(|e| callback_error(val.ctx(), e))
                                            .and_then(|context| {
                                                context.map(|c| Some(Arc::new(c))).ok_or_else(
                                                    || "Invalid SNI context".to_string(),
                                                )
                                            })
                                    }
                                } else {
                                    Ok(None)
                                };
                                if let Ok(mut guard) = tx_slot.lock() {
                                    if let Some(sender) = guard.take() {
                                        let _ = sender.send(outcome);
                                    }
                                }
                                Ok(())
                            },
                        )?;
                        if let Err(e) = sni_cb.call::<_, ()>((
                            This(owner.clone()),
                            servername.clone(),
                            resolve_fn,
                        )) {
                            sni_err = Some(callback_error(ctx, e).into());
                        } else {
                            match rx.await {
                                Ok(Ok(Some(resolved))) => active_context = resolved,
                                Ok(Ok(None)) => {
                                    if !servername.is_empty() {
                                        if let Some(reg_ctx) =
                                            sni_registry.read().unwrap().resolve(&servername)
                                        {
                                            active_context = reg_ctx;
                                        }
                                    }
                                },
                                Ok(Err(msg)) => sni_err = Some(msg.into()),
                                Err(_) => {
                                    // With no callback, wait for the handshake deadline
                                    // or for an unreferenced JS stream to become idle.
                                    let life = tls_socket.borrow().loop_ref.clone();
                                    lexe_utils::event_loop::wait_until_io_unref(life).await;
                                    TlsSocket::destroy(This(tls_socket.clone()), Opt(None));
                                    sni_err = Some("Socket closed".into());
                                },
                            }
                        }
                    } else if !servername.is_empty() {
                        if let Some(reg_ctx) = sni_registry.read().unwrap().resolve(&servername) {
                            active_context = reg_ctx;
                        }
                    }

                    let mut chosen_alpn: Option<Vec<u8>> = None;
                    if sni_err.is_none() {
                        if let Some(alpn_cb) = alpn_callback.filter(|_| !offered_alpn.is_empty()) {
                            let arg = Object::new(ctx.clone())?;
                            arg.set("servername", servername)?;
                            let arr = Array::new(ctx.clone())?;
                            for (i, p) in offered_alpn.iter().enumerate() {
                                arr.set(i, p.clone())?;
                            }
                            arg.set("protocols", arr)?;
                            match alpn_cb.call::<_, Value>((This(owner.clone()), arg)) {
                                Ok(ret) if !ret.is_undefined() && !ret.is_null() => {
                                    if let Some(s) = ret.as_string() {
                                        chosen_alpn = Some(s.to_string()?.into_bytes());
                                    }
                                },
                                Ok(_) => {
                                    sni_err = Some("no application protocol".into());
                                },
                                Err(e) => sni_err = Some(callback_error(ctx, e).into()),
                            }
                        }
                    }

                    if let Some(replacement) = owner.get::<_, Option<
                        Class<crate::secure_context::JsSecureContext>,
                    >>("_replacementContext")?
                    {
                        active_context = Arc::new(replacement.borrow().inner.clone());
                    }
                    let mut shared_state = shared_state;
                    if let Some(events) = callbacks.as_ref().filter(|_| sni_err.is_none()) {
                        if !start.accepted.offers_tls13()
                            || active_context.max_version == crate::TlsVersion::V1_2
                        {
                            shared_state = events
                                .sessions(shared_state, start.accepted.client_session_id())
                                .await?;
                        }
                        if events.ocsp && start.accepted.requests_certificate_status() {
                            if let Some(identity) = crate::backend::select_identity(
                                &active_context,
                                &start.client_hello(),
                            ) {
                                Arc::make_mut(&mut active_context).stapled_ocsp =
                                    events.status(&identity).await?;
                            }
                        }
                        if tls_socket.borrow().destroyed {
                            return Err(Exception::throw_message(ctx, "Socket closed"));
                        }
                    }
                    if let Some(err) = sni_err {
                        Err(err)
                    } else {
                        let accept_opts = AcceptOptions {
                            context: (*active_context).clone(),
                            request_cert,
                            reject_unauthorized,
                            timeout: handshake_timeout,
                            session_timeout,
                            sni_registry,
                            selected_local_cert: selected_local_cert.clone(),
                            server_state: Some(shared_state),
                            chosen_alpn,
                        };
                        crate::backend::finish_lazy_accept(start, accept_opts).await
                    }
                },
                Err(e) => Err(e),
            }
        } else {
            let accept_opts = AcceptOptions {
                context: (*active_context).clone(),
                request_cert,
                reject_unauthorized,
                timeout: handshake_timeout,
                session_timeout,
                sni_registry,
                selected_local_cert: selected_local_cert.clone(),
                server_state: Some(shared_state),
                chosen_alpn: None,
            };
            accept(tcp_stream, accept_opts).await
        };

        #[cfg(all(
            feature = "tls-openssl",
            not(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))
        ))]
        let accept_result = {
            let _ = (owner, sni_callback, alpn_callback);
            let accept_opts = AcceptOptions {
                context: (*active_context).clone(),
                request_cert,
                reject_unauthorized,
                timeout: handshake_timeout,
                session_timeout,
                sni_registry,
                selected_local_cert: selected_local_cert.clone(),
                server_state: Some(shared_state),
                chosen_alpn: None,
            };
            accept(tcp_stream, accept_opts).await
        };

        let tls_stream = accept_result.map_err(|e| {
            let message = e.to_string();
            // Malformed records still fail the handshake. Closing an idle
            // connection need not force a reset with zero SO_LINGER.
            handshake_error(ctx, &message)
        })?;
        if tls_socket.borrow().destroyed {
            return Err(Exception::throw_message(ctx, "Socket closed"));
        }
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        if let Some(events) = callbacks {
            events.notify().await?;
            if tls_socket.borrow().destroyed {
                return Err(Exception::throw_message(ctx, "Socket closed"));
            }
        }
        TlsSocket::finish_server_handshake(
            tls_socket.clone(),
            ctx.clone(),
            tls_stream,
            request_cert,
            reject_unauthorized,
            &active_context,
            selected_local_cert,
        )
        .map_err(|value| ctx.throw(value))
    }

    pub(crate) async fn run(
        self,
        ctx: Ctx<'js>,
        target: Class<'js, TlsSocket<'js>>,
        source: Value<'js>,
    ) -> Result<()> {
        if target.borrow().destroyed {
            return Ok(());
        }
        let owner = target
            .borrow()
            .js_owner_ref()
            .ok_or_else(|| Exception::throw_message(&ctx, "Socket closed"))?;
        let mut io = crate::transport::attach(&ctx, &target, &source).await?;
        io.trace_records = Some(target.borrow().trace_records.clone());
        if target.borrow().destroyed {
            return Ok(());
        }
        let timeout = self.handshake_timeout;
        let handshake = self.negotiate(&ctx, &target, owner, io);
        let stream = match timeout {
            Some(t) => tokio::time::timeout(t, handshake)
                .await
                .map_err(|_| handshake_error(&ctx, "TLS handshake timeout"))??,
            None => handshake.await?,
        };
        let (reader, writer) = (stream.clone(), stream);
        let (readable, writable) =
            TlsSocket::process_split_io(&target, &ctx, reader, writer, true)?;
        let had_error = rw_join(&ctx, &target, readable, writable).await?;
        target.borrow_mut().tcp_control = None;
        TlsSocket::emit_close(target, &ctx, had_error)
    }
}
