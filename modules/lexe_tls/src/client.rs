// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::sync::{Arc, Mutex};

use lexe_context::CtxExtension;
use lexe_events::Emitter;
use lexe_net::{check_network_access, Socket};
use lexe_utils::error::ErrorExtensions;
use rquickjs::{
    prelude::{Rest, This},
    Class, Ctx, Error, Exception, Function, IntoJs, Result, Value,
};
use tokio::net::TcpStream;

use crate::backend::{ConnectOptions, VerifyRecord};
use crate::connect_args::normalize_connect_args;
use crate::error::throw_invalid_arg_value;
use crate::options::parse_connect_options;
use crate::secure_context::SecureContext;
use crate::tls_socket::{rw_join, TlsSocket};

const LOCALHOST: &str = "localhost";

fn handshake_error(ctx: &Ctx<'_>, error: &str) -> Error {
    let Some(code) = crate::error::client_error_code(error) else {
        return Exception::throw_message(ctx, error);
    };
    let message = match code {
        "ECONNRESET" => {
            "Client network socket disconnected before secure TLS connection was established"
        },
        "ERR_SSL_WRONG_VERSION_NUMBER" => "SSL routines::wrong version number",
        "ERR_SSL_PACKET_LENGTH_TOO_LONG" => "SSL routines::packet length too long",
        "DEPTH_ZERO_SELF_SIGNED_CERT" => "self-signed certificate",
        "UNABLE_TO_VERIFY_LEAF_SIGNATURE" => "unable to verify the first certificate",
        _ => error,
    };
    crate::error::throw_tls_error(ctx, code, message, &[])
}

fn handle_connect_error<'js>(
    ctx: &Ctx<'js>,
    tls_socket: Class<'js, TlsSocket<'js>>,
    err: Error,
) -> Result<()> {
    let err_value = err.into_value(ctx)?;
    if tls_socket.borrow().destroyed {
        return Ok(());
    }
    TlsSocket::fail_connect(tls_socket, ctx, err_value)
}

/// Native backend behind a JS socket object.
///
/// `net.Socket` is a JS Duplex whose `_handle` is the Rust `Socket`; callers
/// hold the wrapper, so transport operations have to reach through it. A bare
/// native handle is still accepted for internal callers.
pub(crate) fn net_handle_of<'js>(value: &Value<'js>) -> Option<Class<'js, Socket<'js>>> {
    if let Ok(class) = Class::<Socket>::from_value(value) {
        return Some(class);
    }
    let obj = value.as_object()?;
    let handle: Value = obj.get("_handle").ok()?;
    Class::<Socket>::from_value(&handle).ok()
}

/// Wrap an already-created native TLS handle in the JS `tls.TLSSocket` object.
///
/// `tls.connect` builds the backend itself (it owns the handshake), so the JS
/// object is constructed around that handle rather than creating its own. The
/// object is still a real `net.Socket` subclass, which is what makes the three
/// `instanceof` checks hold for callers.
pub(crate) fn build_tls_socket_object<'js>(
    ctx: &Ctx<'js>,
    handle: &Class<'js, TlsSocket<'js>>,
    allow_half_open: bool,
    client_options: Option<&rquickjs::Object<'js>>,
) -> Result<Value<'js>> {
    let ctor: Value = ctx.globals().get("__lexeTlsSocketClass")?;
    let Some(ctor) = ctor.as_constructor().cloned() else {
        return Ok(handle.clone().into_value());
    };
    // The glue's constructor prefers `_handleFactory`, so hand it the handle we
    // already built instead of letting it create a second one.
    let opts = rquickjs::Object::new(ctx.clone())?;
    opts.set("allowHalfOpen", allow_half_open)?;
    if let Some(source) = client_options {
        for key in ["highWaterMark", "onread", "enableTrace", "servername"] {
            opts.set(key, source.get::<_, Value>(key)?)?;
        }
    } else {
        opts.set("isServer", true)?;
    }
    // A Rust closure capturing a JS handle hides an edge from QuickJS GC.
    // Pass it as an ordinary property so cycles through the owner are traced.
    opts.set("_nativeHandle", handle.clone())?;
    let instance: Value = ctor.construct((rquickjs::Undefined, opts))?;
    Ok(instance)
}

pub fn connect<'js>(ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<Value<'js>> {
    let (options_value, callback) = normalize_connect_args(&ctx, args.0)?;
    let options = parse_connect_options(&ctx, options_value.clone())?;

    let check_server_identity_cb = if let Some(obj) = options_value.as_object() {
        obj.get::<_, Option<Value>>("checkServerIdentity")?
            .and_then(|v| v.into_function())
    } else {
        None
    };

    let use_default_identity = check_server_identity_cb.is_none() && options.reject_unauthorized;
    let socket_opt = if let Some(obj) = options_value.as_object() {
        obj.get::<_, Option<Value>>("socket")?
    } else {
        None
    };

    let obj = options_value
        .as_object()
        .ok_or_else(|| Exception::throw_type(&ctx, "options must be an object"))?;
    let lookup: Option<Function> = obj.get("lookup")?;
    let family = match obj.get::<_, Value>("family")? {
        v if v.is_string() => match v.get::<String>()?.as_str() {
            "IPv4" => 4,
            "IPv6" => 6,
            _ => 0,
        },
        v => v.as_int().unwrap_or(0) as u8,
    };
    let local_address: Option<String> = obj.get("localAddress")?;
    let local_port = obj.get::<_, Option<u16>>("localPort")?.unwrap_or(0);
    let hints = obj.get::<_, Option<i32>>("hints")?.unwrap_or(0);
    let multiple = family == 0
        && obj
            .get::<_, Option<bool>>("autoSelectFamily")?
            .unwrap_or(true);
    let connect_host = options
        .host
        .clone()
        .unwrap_or_else(|| String::from(LOCALHOST));
    let identity_host = options
        .servername
        .clone()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| connect_host.clone());

    let sni_name = if let Some(ref servername) = options.servername {
        // An empty override suppresses SNI. Identity verification still
        // uses the connection hostname or IP address.
        (!servername.is_empty() && servername.parse::<std::net::IpAddr>().is_err())
            .then(|| servername.clone())
    } else if connect_host.parse::<std::net::IpAddr>().is_ok() {
        None
    } else {
        Some(connect_host.clone())
    };

    let context = if let Some(ctx) = options.secure_context.clone() {
        ctx
    } else {
        SecureContext::from_js_options(&ctx, &options)?
    };

    let reject_unauthorized = options.reject_unauthorized;
    let timeout = options.timeout;
    let port = options.port;
    // User-visible half-open policy. The native handle always stays half-open
    // for TLS; this option only drives the JS layer.
    let allow_half_open = options_value
        .as_object()
        .and_then(|obj| obj.get::<_, Option<bool>>("allowHalfOpen").ok().flatten())
        .unwrap_or(false);

    let verify_record = if !reject_unauthorized {
        Some(Arc::new(Mutex::new(VerifyRecord {
            ok: true,
            error: None,
        })))
    } else {
        None
    };

    // The native side is always half-open for TLS (one direction ends at a
    // time); the JS layer decides user-visible behaviour from its own option.
    let supplied: Option<rquickjs::Object> = obj.get("_tlsSocket")?;
    let tls_socket = if let Some(socket) = &supplied {
        let handle = socket.get::<_, Class<TlsSocket>>("_handle")?;
        TlsSocket::js_ref(This(handle.clone()));
        handle
    } else {
        TlsSocket::new(ctx.clone(), true)?
    };
    let session_slot = tls_socket.borrow().session_slot.clone();
    let resume_session = options.session.clone();
    let (session_tx, session_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    // STARTTLS and tunnel handoffs already have a transport resource.
    let transport = if socket_opt.is_none() {
        Some(lexe_async_hooks::NativeRequest::new(&ctx, "TCPWRAP")?)
    } else {
        None
    };
    let tls_js = match supplied {
        Some(socket) => socket.into_value(),
        None => build_tls_socket_object(&ctx, &tls_socket, allow_half_open, Some(obj))?,
    };
    if let (Some(socket), Some(opts)) = (tls_js.as_object(), options_value.as_object()) {
        let signal: Value = opts.get("signal")?;
        if !signal.is_undefined() {
            let bind: Function = socket.get("_bindAbortSignal")?;
            bind.call::<_, ()>((This(socket.clone()), signal))?;
        }
        if let Some(timeout) = timeout {
            let set: Function = socket.get("setTimeout")?;
            set.call::<_, ()>((This(socket.clone()), timeout.as_millis() as u64))?;
        }
    }
    if socket_opt.is_none() {
        lexe_utils::diagnostics::publish(&ctx, "net.client.socket", |ctx| {
            let message = rquickjs::Object::new(ctx.clone())?;
            message.set("socket", tls_js.clone())?;
            Ok(message)
        })?;
    }
    {
        let mut borrow = tls_socket.borrow_mut();
        borrow.servername = sni_name.clone();
        borrow.check_server_identity_cb = check_server_identity_cb;
        borrow.issuer_certs = context.ca.clone();
        borrow.local_cert_der = context
            .cert_chain
            .first()
            .and_then(|pem| crate::pem::pem_block_to_der(pem).ok());
        borrow.secure_connecting = true;
        borrow.accepting_session = true;
        borrow.pending = true;
    }

    if let Some(cb) = callback {
        // Register on the JS TLSSocket, not the native handle: events dispatch
        // through the owner, so a listener in the handle's own table never
        // fires (same rule as `net.Socket.connect`'s callback).
        if let Some(obj) = tls_js.as_object() {
            if let Some(once) = obj
                .get::<_, Value>("once")
                .ok()
                .and_then(|v| v.as_function().cloned())
            {
                once.call::<_, ()>((This(obj.clone()), "secureConnect", cb))?;
            }
        }
    }

    let lookup_request = if transport.is_some()
        && lookup.is_none()
        && connect_host.parse::<std::net::IpAddr>().is_err()
    {
        let key = rquickjs::Symbol::new_global(ctx.clone(), "lexe.net.asyncId")?;
        let parent = tls_js
            .as_object()
            .map(|obj| obj.get::<_, Option<u64>>(key))
            .transpose()?
            .flatten();
        Some(lexe_async_hooks::NativeRequest::with_trigger(
            &ctx,
            "GETADDRINFOREQWRAP",
            parent,
        )?)
    } else {
        None
    };
    let tls_socket2 = tls_socket.clone();
    let tls_for_error = tls_socket.clone();
    let ctx2 = ctx.clone();
    let identity_host_for_handshake = identity_host.clone();
    let metadata = rquickjs::Object::new(ctx.clone())?;
    for key in ["host", "port", "localAddress", "path"] {
        let value: Value = obj.get(key)?;
        if !value.is_undefined() {
            metadata.set(key, value)?;
        }
    }

    ctx.spawn_exit(async move {
        let connect_result = async {
            if tls_socket2.borrow().destroyed {
                return Ok(());
            }
            let mut connecting = None;
            let io: crate::transport::Io = if let Some(socket_val) = socket_opt {
                crate::transport::attach(&ctx2, &tls_socket2, &socket_val).await?
            } else if let Some(port) = port {
                check_network_access(&ctx2, &connect_host, port)?;
                let addresses = if let Some(lookup) =
                    lookup.filter(|_| connect_host.parse::<std::net::IpAddr>().is_err())
                {
                    let resolved = lexe_net::lookup_addresses(
                        &ctx2,
                        lookup,
                        &connect_host,
                        port,
                        family,
                        multiple,
                        hints,
                    )
                    .await?;
                    if resolved.is_empty() {
                        TlsSocket::js_unref(This(tls_socket2.clone()));
                        return Ok(());
                    }
                    resolved
                } else {
                    tokio::net::lookup_host((connect_host.as_str(), port))
                        .await
                        .map_err(|_| {
                            let error = Exception::throw_message(
                                &ctx2,
                                &format!("getaddrinfo ENOTFOUND {connect_host}"),
                            );
                            lexe_utils::error::with_code(&ctx2, error, "ENOTFOUND")
                        })?
                        .filter(|addr| match family {
                            4 => addr.is_ipv4(),
                            6 => addr.is_ipv6(),
                            _ => true,
                        })
                        .collect()
                };
                {
                    let _scope = lookup_request.as_ref().map(|r| r.enter()).transpose()?;
                    connecting = transport
                        .as_ref()
                        .map(|r| r.child("TCPCONNECTWRAP"))
                        .transpose()?;
                }
                drop(lookup_request);
                let tcp = connect_tcp(
                    &ctx2,
                    &mut addresses.into_iter(),
                    &connect_host,
                    port,
                    local_address.as_deref(),
                    local_port,
                )
                .await?;
                if tls_socket2.borrow().destroyed {
                    return Ok(());
                }
                let tcp = TlsSocket::attach_tcp_stream(&tls_socket2, &ctx2, tcp)?;
                crate::transport::Io::new(tcp)
            } else {
                return Err(Exception::throw_type(&ctx2, "port or socket is required"));
            };
            if tls_socket2.borrow().destroyed {
                return Ok(());
            }
            {
                let _scope = connecting.as_ref().map(|r| r.enter()).transpose()?;
                TlsSocket::mark_tcp_connected(&tls_socket2, &ctx2)?;
            }
            drop(connecting);

            let mut io = io;
            io.trace_records = Some(tls_socket2.borrow().trace_records.clone());
            let tls12 = context.max_version == crate::TlsVersion::V1_2;
            let connect_opts = ConnectOptions {
                context,
                use_default_identity,
                identity_name: identity_host_for_handshake.clone(),
                sni_name: sni_name.clone(),
                reject_unauthorized,
                timeout,
                verify_record: verify_record.clone(),
                // A connect listener can still supply a ticket before the
                // handshake starts. The provider checks peer and policy.
                session: {
                    let mut socket = tls_socket2.borrow_mut();
                    socket.accepting_session = false;
                    socket.pending_session.take().or(resume_session)
                },
                session_slot: Some(session_slot.clone()),
                session_notify: Some(session_tx.clone()),
            };
            // A socket unref'ed during connect must not hold the process
            // open on a peer that never responds to the ClientHello.
            let loop_ref = tls_socket2.borrow().loop_ref.clone();
            let handshake = async {
                #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
                let negotiated = {
                    use std::task::Poll;
                    let status = connect_opts
                        .context
                        .request_ocsp
                        .then(crate::transport::StatusSlot::default);
                    io.ocsp = status.clone();
                    let mut connect = std::pin::pin!(crate::backend::connect_with_status(
                        io,
                        connect_opts,
                        status.clone()
                    ));
                    std::future::poll_fn(|cx| {
                        let outcome = std::future::Future::poll(connect.as_mut(), cx);
                        if let Some(bytes) = status.as_ref().and_then(|s| s.lock().unwrap().take())
                        {
                            let value = if bytes.is_empty() {
                                Value::new_null(ctx2.clone())
                            } else {
                                lexe_buffer::Buffer(bytes).into_js(&ctx2)?
                            };
                            TlsSocket::emit_str(
                                tls_socket2.clone(),
                                &ctx2,
                                "OCSPResponse",
                                vec![value],
                                false,
                            )?;
                            if tls_socket2.borrow().destroyed {
                                return Poll::Ready(Ok(None));
                            }
                            cx.waker().wake_by_ref();
                        }
                        outcome.map(|r| Ok::<_, rquickjs::Error>(Some(r)))
                    })
                    .await?
                };
                #[cfg(not(any(
                    feature = "tls-ring",
                    feature = "tls-aws-lc",
                    feature = "tls-graviola"
                )))]
                let negotiated = Some(crate::backend::connect(io, connect_opts).await);
                Ok::<_, rquickjs::Error>(negotiated)
            };
            let negotiated = tokio::select! {
                biased;
                result = handshake => result?,
                _ = lexe_utils::event_loop::wait_until_io_unref(loop_ref) => return Ok(()),
            };
            let Some(negotiated) = negotiated else {
                return Ok(());
            };
            let tls_stream = negotiated.map_err(|e| {
                #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
                if let Some(err) = crate::backend::identity_exception(&ctx2, &*e) {
                    return err;
                }
                let msg = e.to_string();
                // TLS 1.2 has no certificate_required alert. Some
                // providers still use its TLS 1.3 diagnostic.
                if tls12 && msg.contains("CertificateRequired") {
                    handshake_error(&ctx2, "HandshakeFailure")
                } else {
                    handshake_error(&ctx2, &msg)
                }
            })?;

            let tls_stream = match TlsSocket::finish_client_handshake(
                tls_socket2.clone(),
                ctx2.clone(),
                tls_stream,
                reject_unauthorized,
                &identity_host_for_handshake,
                verify_record,
            ) {
                Ok(stream) => stream,
                Err(err_value) => {
                    TlsSocket::fail_connect(tls_socket2.clone(), &ctx2, err_value)?;
                    return Ok(());
                },
            };

            // The handshake and identity checks completed successfully.
            tls_socket2.borrow_mut().sessions = Some(session_rx);
            let (reader, writer) = (tls_stream.clone(), tls_stream);
            let (readable_done, writable_done) =
                TlsSocket::process_split_io(&tls_socket2, &ctx2, reader, writer, allow_half_open)?;

            // Only expose sessions after identity verification. Poll the
            // notifications alongside the stream, including tickets that
            // arrived in the last read before EOF.
            let had_error = {
                let joined = rw_join(&ctx2, &tls_socket2, readable_done, writable_done);
                tokio::pin!(joined);
                let result = loop {
                    let next = std::future::poll_fn(|cx| {
                        let mut socket = tls_socket2.borrow_mut();
                        match socket.sessions.as_mut() {
                            Some(rx) => rx.poll_recv(cx),
                            None => std::task::Poll::Ready(None),
                        }
                    });
                    tokio::select! {
                        biased;
                        Some(token) = next => TlsSocket::emit_session(&tls_socket2, &ctx2, token)?,
                        result = &mut joined => break result?,
                    }
                };
                TlsSocket::drain_sessions(&tls_socket2, &ctx2)?;
                tls_socket2.borrow_mut().sessions = None;
                result
            };
            tls_socket2.borrow_mut().tcp_control = None;
            TlsSocket::emit_close(tls_socket2, &ctx2, had_error)?;
            Ok(())
        }
        .await;

        if let Err(err) = connect_result {
            let err = if err.is_exception() {
                let value = ctx2.catch();
                if let Some(error) = value.as_object() {
                    if error.get::<_, Option<String>>("code")?.as_deref() == Some("ECONNRESET") {
                        for key in metadata.keys::<String>() {
                            let key = key?;
                            error.set(&key, metadata.get::<_, Value>(&key)?)?;
                        }
                    }
                }
                ctx2.throw(value)
            } else {
                err
            };
            handle_connect_error(&ctx2, tls_for_error, err)?;
        }
        Ok(())
    })?;

    Ok(tls_js)
}

async fn connect_tcp(
    ctx: &Ctx<'_>,
    addresses: &mut impl Iterator<Item = std::net::SocketAddr>,
    host: &str,
    port: u16,
    local_address: Option<&str>,
    local_port: u16,
) -> Result<TcpStream> {
    let local = local_address
        .map(str::parse::<std::net::IpAddr>)
        .transpose()
        .map_err(|_| throw_invalid_arg_value(ctx, "localAddress", "must be an IP address"))?;
    let mut last = None;
    for addr in addresses {
        if local.is_some_and(|ip| ip.is_ipv4() != addr.is_ipv4()) {
            continue;
        }
        let connected = if local.is_some() || local_port != 0 {
            let ip = local.unwrap_or_else(|| {
                if addr.is_ipv4() {
                    std::net::Ipv4Addr::UNSPECIFIED.into()
                } else {
                    std::net::Ipv6Addr::UNSPECIFIED.into()
                }
            });
            let bind = std::net::SocketAddr::new(ip, local_port);
            let socket = if addr.is_ipv4() {
                tokio::net::TcpSocket::new_v4()
            } else {
                tokio::net::TcpSocket::new_v6()
            }
            .map_err(|e| Exception::throw_message(ctx, &e.to_string()))?;
            #[cfg(unix)]
            socket
                .set_reuseaddr(true)
                .map_err(|e| Exception::throw_message(ctx, &e.to_string()))?;
            if let Err(error) = socket.bind(bind) {
                return Err(lexe_utils::error::socket_error(
                    ctx,
                    "bind",
                    &error,
                    &ip.to_string(),
                    Some(local_port),
                    None,
                )?
                .throw());
            }
            socket.connect(addr).await
        } else {
            TcpStream::connect(addr).await
        };
        match connected {
            Ok(stream) => return Ok(stream),
            Err(error) => last = Some((addr, error)),
        }
    }
    if let Some((addr, error)) = last {
        return Err(lexe_utils::error::socket_error(
            ctx,
            "connect",
            &error,
            &addr.ip().to_string(),
            Some(port),
            None,
        )?
        .throw());
    }
    let error = Exception::throw_message(ctx, &format!("getaddrinfo ENOTFOUND {host}"));
    Err(lexe_utils::error::with_code(ctx, error, "ENOTFOUND"))
}
