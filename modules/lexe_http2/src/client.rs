// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use lexe_timers::IdleTimeout;
use std::{
    future::{poll_fn, Future},
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use crate::session::Control;
use bytes::Bytes;
use h2::client::SendRequest;
use http::{header::HeaderName, Request, Uri};
use lexe_context::CtxExtension;
use lexe_events::{Emitter, EventEmitter, EventList};
use lexe_net::Socket as NetSocket;
use lexe_tls::{
    alpn::convert_alpn_protocols,
    backend::{connect as tls_connect, ConnectOptions},
    options::parse_connect_options,
    secure_context::SecureContext,
    tls_socket::TlsSocket,
};
use lexe_utils::{
    event_loop::EventLoopRef,
    perf::{self, PerfEntryKind},
    time,
};
use rquickjs::{
    class::Trace,
    prelude::{Opt, Rest, This},
    Array, Class, Ctx, Exception, Function, IntoJs, Object, Result, Undefined, Value,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    sync::{mpsc, oneshot, watch},
};

use crate::stream::{
    emit_stream_error_and_close, headers_to_js_object, pump_h2_recv_stream, ClientResponse,
    ClientStreamMsg, Http2Stream,
};

enum SessionCmd {
    Close,
    Destroy,
}

enum HandoffTarget<'js> {
    Duplex,
    Tls(Class<'js, TlsSocket<'js>>),
    Net(Class<'js, NetSocket<'js>>),
}

pub(crate) struct PrefixedSplitIo<R, W> {
    prefix: Vec<u8>,
    prefix_pos: usize,
    reader: R,
    writer: W,
}

impl<R, W> PrefixedSplitIo<R, W> {
    pub(crate) fn new(prefix: Vec<u8>, reader: R, writer: W) -> Self {
        Self {
            prefix,
            prefix_pos: 0,
            reader,
            writer,
        }
    }
}

impl<R: AsyncRead + Unpin, W: Unpin> AsyncRead for PrefixedSplitIo<R, W> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.prefix_pos < self.prefix.len() {
            let remaining = &self.prefix[self.prefix_pos..];
            let to_copy = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..to_copy]);
            self.prefix_pos += to_copy;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.reader).poll_read(cx, buf)
    }
}

impl<R: Unpin, W: AsyncWrite + Unpin> AsyncWrite for PrefixedSplitIo<R, W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.writer).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.writer).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.writer).poll_shutdown(cx)
    }
}

type RequestSender = std::result::Result<SendRequest<Bytes>, String>;

#[rquickjs::class]
pub struct ClientHttp2Session<'js> {
    idle: IdleTimeout,
    emitter: EventEmitter<'js>,
    sender_rx: oneshot::Receiver<RequestSender>,
    cmd_tx: Option<mpsc::UnboundedSender<SessionCmd>>,
    // Each response keeps a receiver until it has delivered its buffered
    // frames to JS. A successful transport shutdown can precede that delivery.
    responses: watch::Sender<bool>,
    response_ends: crate::wire::ResponseEnds,
    next_id: std::rc::Rc<std::cell::Cell<u32>>,
    pub(crate) limits: Option<crate::session::Limits>,
    reserved_pushes: usize,
    closed: bool,
    destroyed: bool,
    encrypted: bool,
    authority: String,
    loop_ref: Arc<EventLoopRef>,
    pub(crate) activity: crate::duplex::Activity,
}

impl<'js> Trace<'js> for ClientHttp2Session<'js> {
    fn trace<'a>(&self, t: rquickjs::class::Tracer<'a, 'js>) {
        self.emitter.trace(t);
    }
}

impl<'js> Emitter<'js> for ClientHttp2Session<'js> {
    fn get_event_list(&self) -> Arc<std::sync::RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }
}

impl<'js> ClientHttp2Session<'js> {
    pub fn define_module(ctx: &Ctx<'js>, default: &Object<'js>) -> Result<()> {
        Class::<Self>::define(default)?;
        Self::add_event_emitter_prototype(ctx)?;
        Ok(())
    }

    fn new_pending(
        ctx: Ctx<'js>,
        encrypted: bool,
        authority: String,
        sender_rx: oneshot::Receiver<RequestSender>,
        cmd_tx: mpsc::UnboundedSender<SessionCmd>,
    ) -> Result<Class<'js, Self>> {
        let rt_ptr = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        let rt_key = lexe_utils::event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
        Class::instance(
            ctx,
            Self {
                idle: IdleTimeout::default(),
                emitter: EventEmitter::new(),
                sender_rx,
                cmd_tx: Some(cmd_tx),
                responses: watch::Sender::new(false),
                response_ends: Default::default(),
                next_id: Default::default(),
                limits: None,
                reserved_pushes: 0,
                closed: false,
                destroyed: false,
                encrypted,
                authority,
                loop_ref: EventLoopRef::new_referenced(rt_key),
                activity: Default::default(),
            },
        )
    }
}

unsafe impl<'js> rquickjs::JsLifetime<'js> for ClientHttp2Session<'js> {
    type Changed<'to> = ClientHttp2Session<'to>;
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> ClientHttp2Session<'js> {
    #[qjs(get, enumerable)]
    pub fn closed(&self) -> bool {
        self.closed
    }

    #[qjs(get, enumerable)]
    pub fn destroyed(&self) -> bool {
        self.destroyed
    }

    #[qjs(get, enumerable)]
    pub fn encrypted(&self) -> bool {
        self.encrypted
    }

    #[qjs(get, enumerable)]
    pub fn alpn_protocol(&self) -> &'static str {
        "h2"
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

    pub fn set_timeout(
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

    pub fn request(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        headers: Opt<Object<'js>>,
        options: Opt<Object<'js>>,
    ) -> Result<Class<'js, Http2Stream<'js>>> {
        let (is_encrypted, session_closed) = {
            let session = this.borrow();
            (session.encrypted, session.closed || session.destroyed)
        };
        if session_closed {
            let err = Exception::from_message(ctx.clone(), "The session has been destroyed")?;
            let err_val = err.into_value();
            if let Some(obj) = err_val.as_object() {
                let _ = obj.set("code", "ERR_HTTP2_INVALID_SESSION");
            }
            return Err(ctx.throw(err_val));
        }

        let mut end_stream = None;
        let mut wait_for_trailers = false;
        let mut signal = None;
        if let Some(options) = options.0 {
            signal = options.get::<_, Option<Value>>("signal")?;
            for (name, expected) in [
                ("endStream", "boolean"),
                ("waitForTrailers", "boolean"),
                ("parent", "number"),
                ("exclusive", "boolean"),
                ("silent", "boolean"),
            ] {
                let value: Value = options.get(name)?;
                if value.is_undefined() {
                    continue;
                }
                if (expected == "boolean" && !value.is_bool())
                    || (expected == "number" && !value.is_number())
                {
                    return Err(lexe_utils::error::invalid_arg(
                        &ctx,
                        &format!("options.{name}"),
                        expected,
                        Some(&value),
                    ));
                }
                if name == "endStream" {
                    end_stream = value.as_bool();
                } else if name == "waitForTrailers" {
                    wait_for_trailers = value.as_bool().unwrap_or(false);
                }
            }
        }

        let mut method = "GET".to_string();
        let mut path = "/".to_string();
        let mut scheme = if is_encrypted { "https" } else { "http" }.to_string();
        let mut authority = this.borrow().authority.clone();
        let headers = match headers.0 {
            Some(h) => h,
            None => Object::new(ctx.clone())?,
        };
        let mut protocol = None;
        let never = crate::headers::sensitivity(&headers)?;
        let field_order = crate::headers::field_order(&headers)?;
        let mut extra_headers: Vec<(String, String)> = Vec::new();
        for entry in headers.props::<String, Value>() {
            let (key, val) = entry?;
            let lower = key.to_ascii_lowercase();
            match lower.as_str() {
                ":method" => method = value_to_string(&ctx, val)?,
                ":path" => path = value_to_string(&ctx, val)?,
                ":scheme" => scheme = value_to_string(&ctx, val)?,
                ":authority" => authority = value_to_string(&ctx, val)?,
                ":protocol" => protocol = Some(value_to_string(&ctx, val)?),
                "connection" | "keep-alive" | "transfer-encoding" | "upgrade"
                | "proxy-connection" => {},
                _ => {
                    if let Some(arr) = val.as_array() {
                        for item in arr.iter::<Value>() {
                            extra_headers.push((lower.clone(), value_to_string(&ctx, item?)?));
                        }
                    } else if !val.is_undefined() && !val.is_null() {
                        extra_headers.push((lower, value_to_string(&ctx, val)?));
                    }
                },
            }
        }

        let end_stream = !wait_for_trailers
            && end_stream.unwrap_or(matches!(method.as_str(), "GET" | "HEAD" | "DELETE"));
        let (write_tx, mut write_rx) = mpsc::unbounded_channel::<ClientStreamMsg>();
        let req_stream = Http2Stream::new_client_request(
            &ctx,
            method.clone(),
            path.clone(),
            scheme.clone(),
            authority.clone(),
            write_tx,
        )?;
        let pending_connect = this.get::<_, bool>("connecting")?;

        req_stream.borrow_mut().session_idle = this.borrow().idle.clone();
        req_stream.borrow().activity();
        if wait_for_trailers {
            req_stream.borrow_mut().wait_for_trailers();
        }
        let sent = Object::new(ctx.clone())?;
        sent.set_prototype(None)?;
        let mut order = h2::ext::PseudoOrder::default();
        let array = headers
            .get::<_, Option<bool>>(rquickjs::Symbol::new_global(
                ctx.clone(),
                crate::headers::RAW,
            )?)?
            .unwrap_or(false);
        let defaults = |order: &mut h2::ext::PseudoOrder| -> Result<()> {
            for (key, value) in [
                (":method", &method),
                (":authority", &authority),
                (":scheme", &scheme),
                (":path", &path),
            ] {
                if method == "CONNECT" && protocol.is_none() && matches!(key, ":path" | ":scheme") {
                    continue;
                }
                if headers.contains_key(key)?
                    || (key == ":authority" && headers.contains_key("host")?)
                {
                    continue;
                }
                order.push(key);
                sent.set(key, value.as_str())?;
            }
            Ok(())
        };
        if array {
            defaults(&mut order)?;
        }
        for item in headers.props::<String, Value>() {
            let (key, value) = item?;
            order.push(&key);
            sent.set(key, value)?;
        }
        if !array {
            defaults(&mut order)?;
        }
        crate::headers::copy_sensitivity(&headers, &sent)?;
        let strict = crate::headers::strict(&this.0)?;
        let invalid_length = end_stream
            && extra_headers
                .iter()
                .any(|(k, v)| k == "content-length" && v != "0");
        let mut bytes = extra_headers
            .iter()
            .map(|(k, v)| k.len() + v.len())
            .sum::<usize>();
        let mut count = extra_headers.len();
        for key in order.names() {
            bytes += key.len() + sent.get::<_, String>(key)?.len();
            count += 1;
        }
        let too_large = this
            .borrow()
            .limits
            .as_ref()
            .is_some_and(|limits| crate::headers::block_bound(count, bytes) > limits.block);
        req_stream.set("sentHeaders", sent)?;
        req_stream.borrow_mut().headers = headers;
        // Allocate in JS call order, independently of handshake and task
        // scheduling. The h2 request extension reserves the same ID on wire.
        let reserved = this.borrow().next_id.get();
        let exhausted = reserved > 0x7fff_ffff;
        if !exhausted {
            this.borrow().next_id.set(reserved + 2);
        }
        Http2Stream::initialize(
            &req_stream,
            &ctx,
            this.0.clone().into_inner(),
            (!pending_connect && !exhausted).then_some(reserved),
            signal,
        )?;
        if exhausted {
            let stream = req_stream.clone();
            let context = ctx.clone();
            ctx.spawn_exit_simple(async move { Http2Stream::out_of_streams(&stream, &context) });
            return Ok(req_stream);
        }
        if end_stream {
            Http2Stream::finish(&req_stream, &ctx);
        }

        // Chain senders here, in JS call order. Tasks waiting for the handshake
        // can be polled in any order, but h2 assigns stream IDs in send_request.
        let (next_tx, next_rx) = oneshot::channel();
        let sender_rx = std::mem::replace(&mut this.borrow_mut().sender_rx, next_rx);

        let ctx2 = ctx.clone();
        let stream = req_stream.clone();
        let session = this.0.clone();
        let mut shutdown = session.borrow().responses.subscribe();
        ctx.spawn_exit_simple(async move {
            let perf_start_ms =
                perf::has_observers(perf::rt_key_for_ctx(&ctx2), PerfEntryKind::Http2)
                    .then(time::monotonic_elapsed_ms);

            let mut sender = match sender_rx.await {
                Ok(Ok(s)) => s.ready().await.map_err(|e| e.to_string()),
                Ok(Err(msg)) => Err(msg),
                Err(_) => Err("HTTP/2 session closed".to_string()),
            };

            if stream.borrow().closed {
                let _ = next_tx.send(sender);
                return Ok(());
            }
            // Before connect, close() cancels streams that have not yet been
            // assigned an ID. Do not submit a request and then reset it.
            if pending_connect && session.borrow().closed && sender.is_ok() {
                let _ = next_tx.send(sender);
                return Http2Stream::reject_pending(&stream, &ctx2);
            }
            if too_large {
                let _ = next_tx.send(sender);
                return Http2Stream::header_error(&stream, &ctx2, h2::Reason::REFUSED_STREAM);
            }
            let uri = if method == "CONNECT" && protocol.is_none() {
                authority.parse::<Uri>()
            } else {
                format!("{scheme}://{authority}{path}").parse::<Uri>()
            };
            let Ok(uri) = uri else {
                let _ = next_tx.send(sender);
                return Http2Stream::reset_by_peer(&stream, &ctx2, h2::Reason::PROTOCOL_ERROR.into());
            };
            if invalid_length || path.bytes().any(|b| b <= 32 || b == 127) {
                let _ = next_tx.send(sender);
                return Http2Stream::reset_by_peer(&stream, &ctx2, h2::Reason::PROTOCOL_ERROR.into());
            }
            let perf_method = method.clone();
            let perf_url = uri.to_string();
            let mut builder = Request::builder().uri(uri).method(method.as_str());
            builder = builder.extension(order).extension(h2::ext::NextStreamId(reserved));
            if let Some(fields) = field_order { builder = builder.extension(fields); }
            if let Some(proto) = protocol { builder = builder.extension(h2::ext::Protocol::from(proto.as_str())); }
            for (key, val) in extra_headers {
                if let Ok(name) = HeaderName::from_bytes(key.as_bytes()) {
                    if let Some(value) = crate::headers::wire_value(&key, &val, &never) {
                        builder = builder.header(name, value);
                    }
                }
            }
            let opened = match &mut sender {
                Ok(s) => builder
                    .body(())
                    .map_err(|e| e.to_string())
                    .and_then(|req| s.send_request(req, end_stream).map_err(|e| e.to_string())),
                Err(msg) => Err(msg.clone()),
            };
            // Release the next opener even on a request-local error. Bodies
            // and responses must proceed independently of stream creation.
            let _ = next_tx.send(sender);
            let (mut resp_future, mut send_stream) = match opened {
                Ok(pair) => pair,
                Err(msg) => {
                    emit_stream_error_and_close(&ctx2, &stream, &msg, false)?;
                    return Ok(());
                },
            };

            let id = send_stream.stream_id().as_u32();
            let end = (!end_stream).then(|| session.borrow().response_ends.track(id));
            if stream.borrow().needs_open_notification() {
                // Assignment by send_request can precede the first I/O poll.
                // A ready listener can immediately send RST_STREAM or the
                // peer's response. Wait until the opening HEADERS was sent.
                let mut opened = session.borrow().response_ends.openings();
                tokio::select! {
                    _ = opened.wait_for(|last| *last >= id) => {},
                    _ = shutdown.changed() => {},
                }
            }
            Http2Stream::ready(&stream, &ctx2, id)?;
            if stream.borrow().closed {
                send_stream.send_reset(h2::Reason::from(stream.get::<_, u32>("rstCode")?));
                return Ok(());
            }
            let writer = tokio::spawn(async move {
                let mut ended = end_stream;
                loop {
                    // A peer can reject an upload with NO_ERROR *after*
                    // finishing its response, even while JS is idle.
                    let msg = tokio::select! {
                        msg = write_rx.recv() => match msg {
                            Some(msg) => msg,
                            None => {
                                if !ended {
                                    let _ = send_stream.send_data(Bytes::new(), true);
                                }
                                return None;
                            },
                        },
                        reset = poll_fn(|cx| send_stream.poll_reset(cx)), if !ended => {
                            return Some(reset.unwrap_or(h2::Reason::CANCEL));
                        }
                    };
                    match msg {
                        ClientStreamMsg::Data(bytes) => {
                            if let Err(reason) = bytes.send(&mut send_stream, false).await {
                                return Some(reason);
                            }
                        },
                        ClientStreamMsg::End(maybe_bytes) => {
                            if !ended {
                                if let Some(data) = maybe_bytes {
                                    if let Err(reason) = data.send(&mut send_stream, true).await {
                                        return Some(reason);
                                    }
                                } else if let Err(e) = send_stream.send_data(Bytes::new(), true) {
                                    return Some(e.reason().unwrap_or(h2::Reason::CANCEL));
                                }
                                ended = true;
                            }
                        },
                        ClientStreamMsg::Trailers(fields) => {
                            if !ended {
                                let _ = send_stream.send_trailers(fields);
                                ended = true;
                            }
                        },
                        ClientStreamMsg::Reset(code) => {
                            send_stream.send_reset(h2::Reason::from(code));
                            return None;
                        },
                    }
                }
            });

            let (push_stop_tx, mut push_stop_rx) = oneshot::channel::<()>();
            let mut push_promises = resp_future.push_promises();
            let push_ctx = ctx2.clone();
            let push_session = session.clone();
            let push_shutdown = shutdown.clone();
            ctx2.spawn_exit_simple(async move {
                loop {
                    let push = tokio::select! {
                        biased;
                        res = push_promises.push_promise() => match res {
                            Some(Ok(push)) => push,
                            _ => break,
                        },
                        _ = &mut push_stop_rx => break,
                    };
                    {
                        let state = push_session.borrow();
                        // Dropping the unaccepted promise sends CANCEL. Count
                        // reservations only until the pushed response starts.
                        if state.limits.as_ref().is_some_and(|l| state.reserved_pushes >= l.reserved) {
                            continue;
                        }
                    }
                    let (push_req, push_resp_fut) = push.into_parts();
                    let p_method = push_req.method().to_string();
                    let p_path = push_req
                        .uri()
                        .path_and_query()
                        .map(|pq| pq.as_str().to_string())
                        .unwrap_or_else(|| "/".into());
                    let p_scheme = push_req.uri().scheme_str().unwrap_or("https").to_string();
                    let p_authority = push_req
                        .uri()
                        .authority()
                        .map(|a| a.as_str().to_string())
                        .unwrap_or_default();
                    let Ok((p_stream, p_headers)) = Http2Stream::new_client_push_stream(
                        &push_ctx,
                        p_method,
                        p_path,
                        p_scheme,
                        p_authority,
                        push_req.headers(),
                    ) else {
                        continue;
                    };
                    p_stream.borrow_mut().session_idle = push_session.borrow().idle.clone();
                    p_stream.borrow().activity();
                    Http2Stream::initialize(
                        &p_stream,
                        &push_ctx,
                        push_session.clone().into_inner(),
                        Some(push_resp_fut.stream_id().as_u32()),
                        None,
                    )?;
                    let _ = ClientHttp2Session::emit_str(
                        push_session.clone(),
                        &push_ctx,
                        "stream",
                        vec![
                            p_stream.clone().into_value(),
                            p_headers.into_value(),
                            0i32.into_js(&push_ctx)?,
                        ],
                        false,
                    );
                    let push_ctx2 = push_ctx.clone();
                    let mut shutdown = push_shutdown.clone();
                    push_session.borrow_mut().reserved_pushes += 1;
                    let owner = push_session.clone();
                    push_ctx.spawn_exit_simple(async move {
                        let result = push_resp_fut.await;
                        owner.borrow_mut().reserved_pushes -= 1;
                        let Ok(push_resp) = result else {
                            emit_stream_error_and_close(
                                &push_ctx2,
                                &p_stream,
                                "pushed stream failed",
                                false,
                            )?;
                            return Ok(());
                        };
                        let (p_parts, mut p_body) = push_resp.into_parts();
                        let p_status = p_parts.status.as_u16();
                        p_stream.borrow_mut().status_code = p_status;
                        let p_resp_hdrs =
                            headers_to_js_object(&push_ctx2, p_status, &p_parts.headers)?;
                        p_stream.borrow_mut().headers = p_resp_hdrs.clone();
                        let flags = if p_body.is_end_stream() { 5u32 } else { 4 };
                        Http2Stream::received_headers(&p_stream, &push_ctx2, &p_resp_hdrs, flags)?;
                        Http2Stream::emit_in_scope(
                            p_stream.clone(),
                            &push_ctx2,
                            "push",
                            vec![p_resp_hdrs.into_value(), flags.into_js(&push_ctx2)?],
                        )?;
                        let (_, completed) = pump_h2_recv_stream(
                            &push_ctx2,
                            &p_stream,
                            &mut p_body,
                            Some(ClientResponse {
                                parts: &p_parts,
                                shutdown: &mut shutdown,
                                end: None,
                            }),
                        )
                        .await?;
                        if completed {
                            Http2Stream::complete(&p_stream, &push_ctx2)?;
                        }
                        Ok(())
                    });
                }
                Ok(())
            });

            // Poll interim and final headers together. The latter may be
            // available before response EOF, so never await 1xx on its own.
            enum ResponseHead {
                Informational(http::Response<()>),
                Final(http::Response<h2::RecvStream>),
            }
            let response = loop {
                let outcome = poll_fn(|cx| {
                    // A reset can arrive in the same read as final HEADERS.
                    // The interim poll reports the reset even when the final
                    // response is queued. Let the final poll decide errors.
                    if let Poll::Ready(Some(Ok(info))) = resp_future.poll_informational(cx) {
                        return Poll::Ready(Ok(ResponseHead::Informational(info)));
                    }
                    Pin::new(&mut resp_future)
                        .poll(cx)
                        .map_ok(ResponseHead::Final)
                })
                .await;
                match outcome {
                    Ok(ResponseHead::Informational(info)) => {
                        let status = info.status().as_u16();
                        let (fields, raw) = crate::headers::response(&ctx2, status, info.headers(), strict, info.extensions().get())?;
                        if status == 100 {
                            Http2Stream::emit_in_scope(stream.clone(), &ctx2, "continue", vec![])?;
                        }
                        Http2Stream::emit_in_scope(
                            stream.clone(),
                            &ctx2,
                            "headers",
                            vec![fields.into_value(), 4.into_js(&ctx2)?,raw.into_js(&ctx2)?],
                        )?;
                    },
                    Err(e) => break Err(e),
                    Ok(ResponseHead::Final(response)) => break Ok(response),
                }
            };
            let resp = match response {
                Ok(r) => r,
                Err(e) => {
                    let _ = push_stop_tx.send(());
                    // GOAWAY can be followed by a transport EOF before h2
                    // resolves this stream. Keep an explicit RST_STREAM first.
                    let goaway = session.borrow().response_ends.goaway.get();
                    if let Some(code) = goaway.filter(|_| !e.is_reset()) {
                        if code == 0 { Http2Stream::reset_by_peer(&stream, &ctx2, 0)?; }
                        else { Http2Stream::session_error(&stream, &ctx2, code)?; }
                    } else if let Some(reason) = e.reason() {
                        if e.is_go_away() && reason != h2::Reason::NO_ERROR {
                            Http2Stream::session_error(&stream, &ctx2, reason.into())?;
                        } else {
                            Http2Stream::reset_by_peer(&stream, &ctx2, reason.into())?;
                        }
                    } else {
                        emit_stream_error_and_close(&ctx2, &stream, &e.to_string(), false)?;
                    }
                    return Ok(());
                },
            };

            stream.borrow().activity();
            let (parts, mut body) = resp.into_parts();
            if session.borrow().limits.as_ref().is_some_and(|l| !l.accepts(&parts.headers, 1, 10)) {
                return Http2Stream::reject_headers(&stream, &ctx2);
            }
            let status_u16 = parts.status.as_u16();
            {
                let mut borrow = stream.borrow_mut();
                borrow.status_code = status_u16;
            }
            let (header_obj, raw) = crate::headers::response(&ctx2, status_u16, &parts.headers, strict, parts.extensions.get())?;
            {
                let mut borrow = stream.borrow_mut();
                borrow.headers = header_obj.clone();
            }
            let flags = if body.is_end_stream() { 5u32 } else { 4 };
            Http2Stream::received_headers(&stream, &ctx2, &header_obj, flags)?;
            Http2Stream::emit_in_scope(
                stream.clone(),
                &ctx2,
                "response",
                vec![header_obj.into_value(), flags.into_js(&ctx2)?, raw.into_js(&ctx2)?],
            )?;

            let (bytes_read, completed) = pump_h2_recv_stream(
                &ctx2,
                &stream,
                &mut body,
                Some(ClientResponse {
                    parts: &parts,
                    shutdown: &mut shutdown,
                    end,
                }),
            )
            .await?;
            let _ = push_stop_tx.send(());
            if completed {
                Http2Stream::complete(&stream, &ctx2)?;
                if !stream.borrow().closed {
                    // Keep the response subscription while an upload drains.
                    // A failed writer cannot emit finish to wake this task.
                    let ended = stream.borrow().writable_ended();
                    tokio::select! {
                        result = writer => {
                            if let Some(reason) = result.unwrap_or(Some(h2::Reason::INTERNAL_ERROR)) {
                                // The response is already complete. Stopping the upload,
                                // including end(data) blocked on the peer's window, must
                                // leave any unread response bytes with the JS reader.
                                let aborted = !stream.borrow().writable_ended();
                                Http2Stream::finish_response(&stream, &ctx2, aborted, reason.into())?;
                            }
                        },
                        _ = Http2Stream::wait_for_finish(&stream), if ended => {},
                    }
                }
            }

            if let Some(start_ms) = perf_start_ms {
                let dur = (time::monotonic_elapsed_ms() - start_ms).max(0.0);
                perf::emit_node_entry(
                    &ctx2,
                    PerfEntryKind::Http2,
                    "Http2Stream",
                    start_ms,
                    dur,
                    |ctx| {
                        let detail = Object::new(ctx.clone())?;
                        detail.set("bytesRead", bytes_read as f64)?;
                        detail.set("bytesWritten", 0)?;
                        let req_obj = Object::new(ctx.clone())?;
                        req_obj.set("method", perf_method.as_str())?;
                        req_obj.set("url", perf_url.as_str())?;
                        let res_obj = Object::new(ctx.clone())?;
                        res_obj.set("statusCode", status_u16)?;
                        detail.set("req", req_obj)?;
                        detail.set("res", res_obj)?;
                        Ok(detail.into_value())
                    },
                );
            }
            Ok(())
        });

        Ok(req_stream)
    }

    pub fn close(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        cb: Opt<Function<'js>>,
    ) -> Result<()> {
        if let Some(callback) = cb.0 {
            if this.borrow().destroyed {
                callback.defer(())?;
                return Ok(());
            }
            Self::add_event_listener_str(this.0.clone(), &ctx, "close", callback, true, true)?;
        }
        let mut borrow = this.borrow_mut();
        if !borrow.closed {
            borrow.closed = true;
            borrow.idle.cancel();
            if let Some(tx) = &borrow.cmd_tx {
                let _ = tx.send(SessionCmd::Close);
            }
        }
        Ok(())
    }

    pub fn destroy(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        err: Opt<Value<'js>>,
        _code: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let already_closed = {
            let mut borrow = this.borrow_mut();
            let prev = borrow.destroyed;
            borrow.destroyed = true;
            borrow.idle.cancel();
            if let Some(tx) = borrow.cmd_tx.take() {
                let _ = tx.send(SessionCmd::Destroy);
            }
            borrow.loop_ref.unreference();
            prev
        };
        if !already_closed {
            if let Some(error) = err.0.filter(|v| v.is_object()) {
                if this.borrow().has_listener_str("error") {
                    Self::emit_str(this.0.clone(), &ctx, "error", vec![error], false)?;
                }
            }
            Self::emit_str(this.0.clone(), &ctx, "close", vec![], false)?;
        }
        Ok(this.0)
    }
}

fn parse_authority<'js>(ctx: &Ctx<'js>, authority: Value<'js>) -> Result<(String, u16, bool)> {
    let s: String = if let Some(str) = authority.as_string() {
        str.to_string()?
    } else if let Some(obj) = authority.as_object() {
        if let Ok(Some(href)) = obj.get::<_, Option<String>>("href") {
            href
        } else {
            return Err(Exception::throw_type(
                ctx,
                "authority must be a string or URL",
            ));
        }
    } else {
        return Err(Exception::throw_type(
            ctx,
            "authority must be a string or URL",
        ));
    };
    let trimmed = s.trim();
    let (secure, rest) = if let Some(rest) = trimmed.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        (false, rest)
    } else if let Some((protocol, _)) = trimmed.split_once("://") {
        let error = Exception::from_message(
            ctx.clone(),
            &format!("protocol \"{protocol}:\" is unsupported."),
        )?;
        error.set("code", "ERR_HTTP2_UNSUPPORTED_PROTOCOL")?;
        return Err(ctx.throw(error.into_value()));
    } else {
        (false, trimmed)
    };
    let authority_part = rest.split('/').next().unwrap_or(rest);
    let authority_part = authority_part.split('?').next().unwrap_or(authority_part);
    let (host, port) = if let Some((h, p)) = authority_part.rsplit_once(':') {
        if authority_part.starts_with('[') && !authority_part.contains("]:") {
            (authority_part.to_string(), if secure { 443 } else { 80 })
        } else {
            (
                h.to_string(),
                p.parse::<u16>()
                    .map_err(|_| Exception::throw_type(ctx, "invalid port"))?,
            )
        }
    } else {
        (authority_part.to_string(), if secure { 443 } else { 80 })
    };
    Ok((host, port, secure))
}

#[allow(clippy::too_many_arguments)]
async fn run_h2_session<'js, IO>(
    io: IO,
    session: Class<'js, ClientHttp2Session<'js>>,
    ctx: &Ctx<'js>,
    handshake_tx: oneshot::Sender<RequestSender>,
    mut cmd_rx: mpsc::UnboundedReceiver<SessionCmd>,
    socket_for_connect_event: Option<Value<'js>>,
    max_concurrent_cap: u32,
    mut control: Control<'js>,
) -> Result<()>
where
    IO: AsyncRead + AsyncWrite + Unpin,
{
    let builder = control.client_builder(max_concurrent_cap);
    // Keep the connection preface and initial SETTINGS together until
    // h2 flushes. Larger writes bypass this small staging buffer.
    let split = session.borrow().activity.is_duplex() && control.padding != h2::ext::Padding::None;
    let mut transport = control.wrap(tokio::io::BufWriter::with_capacity(
        if split { 0 } else { 256 },
        io,
    ));
    transport.split_frames = split;
    transport.observe_responses(session.borrow().response_ends.clone());
    let (send_request, mut conn) = match builder.handshake::<_, Bytes>(&mut transport).await {
        Ok(pair) => pair,
        Err(err) => {
            let msg = err.to_string();
            let _ = handshake_tx.send(Err(msg.clone()));
            if session.borrow().has_listener_str("error") {
                if let Ok(err_val) = Exception::from_message(ctx.clone(), &msg) {
                    let _ = ClientHttp2Session::emit_str(
                        session.clone(),
                        ctx,
                        "error",
                        vec![err_val.into_value()],
                        false,
                    );
                }
            }
            let already = {
                let mut b = session.borrow_mut();
                let prev = b.destroyed;
                b.idle.cancel();
                b.closed = true;
                b.destroyed = true;
                b.cmd_tx = None;
                b.loop_ref.unreference();
                prev
            };
            if !already {
                let _ = ClientHttp2Session::emit_str(session, ctx, "close", vec![], false);
            }
            return Ok(());
        },
    };

    conn.set_padding(control.padding);
    session.borrow().idle.touch();
    let _ = handshake_tx.send(Ok(send_request));
    control.connected()?;

    let socket_val = match socket_for_connect_event {
        Some(socket) => socket,
        None => session.get("socket")?,
    };
    let _ = ClientHttp2Session::emit_str(
        session.clone(),
        ctx,
        "connect",
        vec![session.clone().into_value(), socket_val],
        false,
    );

    // Submit requests waiting for the handshake before polling peer input.
    // Reading the peer's first response before its stream exists would
    // incorrectly turn an immediate reply into a connection protocol error.
    if session.borrow().next_id.get() > 1 {
        tokio::task::yield_now().await;
    }
    let loop_ref = session.borrow().loop_ref.clone();
    let activity = session.borrow().activity.clone();
    let mut closing = false;
    let mut releasing = false;
    let mut conn_err = None;

    loop {
        control.deliver()?;
        if let Some((id, reason, data)) = control.goaway() {
            conn.send_goaway(id, reason, data);
        }
        if let Some(window) = control.target_change() {
            conn.set_target_window_size(window);
        }
        control.submit(|window| conn.set_initial_window_size(window));
        if closing && !releasing && !control.has_update() {
            // No new requests are allowed. Drop the tail of the sender
            // chain, leaving already submitted streams to finish normally.
            let mut state = session.borrow_mut();
            state.sender_rx.close();
            let _ = state.sender_rx.try_recv();
            releasing = true;
        }
        tokio::select! {
            // Poll buffered peer frames before dropping the last request
            // sender. h2 otherwise closes an idle connection immediately.
            biased;
            _ = control.ready() => {},
            res = &mut conn => {
                control.deliver()?;
                conn_err = res.err();
                // A connection error can follow an already decoded END_STREAM
                // and RST_STREAM in the same poll. Let the stream tasks consume
                // those results before session close cancels any readers left.
                drop(conn);
                let responses = {
                    let mut state = session.borrow_mut();
                    if conn_err.is_none() { state.closed = true; }
                    state.responses.clone()
                };
                responses.send_replace(true);
                if releasing && conn_err.is_none() {
                    tokio::select! {
                        _ = transport.drain_goaway() => control.deliver()?,
                        _ = cmd_rx.recv() => {},
                    }
                }
                responses.closed().await;
                break;
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(SessionCmd::Close) => closing = true,
                    Some(SessionCmd::Destroy) | None => break,
                }
            }
            idle = activity.idle(ctx, loop_ref.clone()) => { idle?; break; },
        }
    }

    control.report(ctx)?;
    let already = {
        let mut borrow = session.borrow_mut();
        let prev = borrow.destroyed;
        borrow.idle.cancel();
        if !prev && conn_err.is_none() {
            borrow.closed = true;
        }
        borrow.destroyed = true;
        borrow.cmd_tx = None;
        borrow.loop_ref.unreference();
        prev
    };
    if let Some(error) = conn_err {
        if !already && session.borrow().has_listener_str("error") {
            let err = if let Some(reason) = error.reason().filter(|_| error.is_go_away()) {
                let message = format!("Session closed with error code {}", u32::from(reason));
                let err = lexe_utils::error::system_error(ctx, &message)?;
                err.set("code", "ERR_HTTP2_SESSION_ERROR")?;
                err
            } else if let Some(io) = error.get_io().filter(|io| {
                matches!(
                    io.kind(),
                    std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
                )
            }) {
                lexe_utils::error::read_connection_reset(ctx, io.raw_os_error())?
            } else {
                lexe_utils::error::system_error(ctx, &error.to_string())?
            };
            let _ = ClientHttp2Session::emit_str(
                session.clone(),
                ctx,
                "error",
                vec![err.into_value()],
                false,
            );
        }
    }
    if !already {
        let _ = ClientHttp2Session::emit_str(session, ctx, "close", vec![], false);
    }
    Ok(())
}

pub fn connect<'js>(
    ctx: Ctx<'js>,
    args: Rest<Value<'js>>,
) -> Result<Class<'js, ClientHttp2Session<'js>>> {
    let mut authority: Option<Value<'js>> = None;
    let mut options: Option<Object<'js>> = None;
    let mut listener = None;
    for value in args.0 {
        if authority.is_none()
            && (value.is_string()
                || (value.is_object()
                    && !value.is_null()
                    && value
                        .as_object()
                        .and_then(|o| o.get::<_, Option<String>>("href").ok().flatten())
                        .is_some()))
        {
            authority = Some(value);
        } else if value.is_function() {
            listener = value.into_function();
        } else if value.is_object() && !value.is_null() {
            options = value.into_object();
        }
    }
    let authority_val =
        authority.ok_or_else(|| Exception::throw_type(&ctx, "authority required"))?;
    let (mut host, mut port, secure) = parse_authority(&ctx, authority_val.clone())?;
    if let Some(options) = &options {
        if let Some(value) = options.get::<_, Option<String>>("host")? {
            host = value;
        }
        if let Some(value) = options.get::<_, Option<u16>>("port")? {
            port = value;
        }
    }

    let create_connection = options.as_ref().and_then(|o| {
        o.get::<_, Option<Function>>("createConnection")
            .ok()
            .flatten()
    });
    let max_concurrent_cap = options
        .as_ref()
        .and_then(|o| {
            o.get::<_, Option<u32>>("peerMaxConcurrentStreams")
                .ok()
                .flatten()
        })
        .unwrap_or(100);
    let (handshake_tx, sender_rx) = oneshot::channel();
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();

    let mut handoff_target: Option<HandoffTarget<'js>> = None;
    let mut custom_socket_val: Option<Value<'js>> = None;
    let mut ready_rx: Option<oneshot::Receiver<std::result::Result<(), Value<'js>>>> = None;
    let mut session_encrypted = secure;

    if let Some(create_conn) = create_connection {
        let opts_val = options
            .as_ref()
            .map(|o| o.clone().into_value())
            .unwrap_or_else(|| Undefined.into_value(ctx.clone()));
        let sock_val: Value = create_conn.call((authority_val, opts_val))?;
        let handle_val = sock_val
            .as_object()
            .and_then(|o| o.get::<_, Option<Value>>("_handle").ok().flatten())
            .unwrap_or_else(|| sock_val.clone());

        let (target, wait_event) = if let Ok(tls_cls) = Class::<TlsSocket>::from_value(&handle_val)
        {
            session_encrypted = true;
            let wait = tls_cls
                .borrow()
                .secure_connecting()
                .then_some("secureConnect");
            (HandoffTarget::Tls(tls_cls), wait)
        } else if let Ok(net_cls) = Class::<NetSocket>::from_value(&handle_val) {
            let wait = (net_cls.borrow().ready_state() != "open").then_some("connect");
            (HandoffTarget::Net(net_cls), wait)
        } else {
            (HandoffTarget::Duplex, None)
        };

        if let Some(ev_name) = wait_event {
            if let Some(sock_obj) = sock_val.as_object() {
                if let Ok(once_fn) = sock_obj.get::<_, Function>("once") {
                    let (tx, rx) = oneshot::channel();
                    let slot = std::rc::Rc::new(std::cell::Cell::new(Some(tx)));
                    let slot_ok = slot.clone();
                    let on_ready = Function::new(ctx.clone(), move || {
                        if let Some(tx) = slot_ok.take() {
                            let _ = tx.send(Ok(()));
                        }
                    })?;
                    let slot_err = slot.clone();
                    let on_close = Function::new(ctx.clone(), move || {
                        slot.take();
                    })?;
                    let on_err = Function::new(ctx.clone(), move |err: Opt<Value<'js>>| {
                        if let Some(tx) = slot_err.take() {
                            if let Some(error) = err.0 {
                                let _ = tx.send(Err(error));
                            }
                        }
                    })?;
                    let _ = once_fn.call::<_, ()>((This(sock_obj.clone()), ev_name, on_ready));
                    let _ = once_fn.call::<_, ()>((This(sock_obj.clone()), "error", on_err));
                    let _ = once_fn.call::<_, ()>((This(sock_obj.clone()), "close", on_close));
                    ready_rx = Some(rx);
                }
            }
        }

        handoff_target = Some(target);
        custom_socket_val = Some(sock_val);
    }

    let session = ClientHttp2Session::new_pending(
        ctx.clone(),
        session_encrypted,
        format!("{host}:{port}"),
        sender_rx,
        cmd_tx,
    )?;
    let idle = session.borrow().idle.clone();
    if let Some(custom) = &custom_socket_val {
        session.set("socket", custom.clone())?;
    }
    let control = Control::new(&ctx, &session, options.as_ref(), false, idle)?;
    session.borrow_mut().next_id = control.ids();
    session.borrow_mut().limits = Some(control.limits.clone());
    if let Some(listener) = listener {
        ClientHttp2Session::add_event_listener_str(
            session.clone(),
            &ctx,
            "connect",
            listener,
            false,
            false,
        )?;
    }

    let mut check_identity = None;
    let tls_opts = if handoff_target.is_none() && secure {
        Some(if let Some(obj) = options {
            check_identity = obj.get::<_, Option<Function>>("checkServerIdentity")?;
            parse_connect_options(&ctx, obj.into_value())?
        } else {
            lexe_tls::options::TlsOptions::default()
        })
    } else {
        None
    };

    let session_out = session.clone();
    let mut tls_opts = tls_opts;
    if let Some(ref mut opts) = tls_opts {
        if opts.alpn_protocols.is_none() {
            let arr = Array::new(ctx.clone())?;
            arr.set(0, "h2")?;
            opts.alpn_protocols = Some(convert_alpn_protocols(&ctx, arr.into_value())?);
        }
    }

    let ctx2 = ctx.clone();
    ctx.spawn_exit_simple(async move {
        let pending = session.clone();
        let result: Result<()> = async {
            if let Some(rx) = ready_rx {
                match rx.await {
                    Ok(Ok(())) => {},
                    Ok(Err(error)) => {
                        let message = error
                            .as_object()
                            .and_then(|o| o.get("message").ok())
                            .unwrap_or_else(|| "createConnection socket error".to_string());
                        let _ = handshake_tx.send(Err(message));
                        return Err(ctx2.throw(error));
                    },
                    Err(_) => {
                        let _ = handshake_tx.send(Err("createConnection aborted".into()));
                        return Err(Exception::throw_message(&ctx2, "createConnection aborted"));
                    },
                }
            }
            match handoff_target {
                Some(HandoffTarget::Duplex) => {
                    let (io, listeners) = crate::duplex::DuplexIo::attach(
                        &ctx2,
                        custom_socket_val.as_ref().unwrap(),
                    )?;
                    session.borrow_mut().activity = io.activity();
                    session.borrow().loop_ref.unreference();
                    run_h2_session(
                        io,
                        session,
                        &ctx2,
                        handshake_tx,
                        cmd_rx,
                        custom_socket_val,
                        max_concurrent_cap,
                        control,
                    )
                    .await?;
                    listeners.detach()?;
                },
                Some(HandoffTarget::Tls(tls_cls)) => {
                    let (reader, writer, prefix) =
                        match TlsSocket::begin_http2_handoff(&ctx2, tls_cls).await {
                            Ok(res) => res,
                            Err(e) => {
                                let _ = handshake_tx.send(Err(e.to_string()));
                                return Err(e);
                            },
                        };
                    let io = PrefixedSplitIo::new(prefix, reader, writer);
                    run_h2_session(
                        io,
                        session,
                        &ctx2,
                        handshake_tx,
                        cmd_rx,
                        custom_socket_val,
                        max_concurrent_cap,
                        control,
                    )
                    .await?;
                },
                Some(HandoffTarget::Net(net_cls)) => {
                    let (reader, writer, prefix) =
                        match NetSocket::begin_handoff(&ctx2, net_cls).await {
                            Ok(res) => res,
                            Err(e) => {
                                let _ = handshake_tx.send(Err(e.to_string()));
                                return Err(e);
                            },
                        };
                    let io = PrefixedSplitIo::new(prefix, reader, writer);
                    run_h2_session(
                        io,
                        session,
                        &ctx2,
                        handshake_tx,
                        cmd_rx,
                        custom_socket_val,
                        max_concurrent_cap,
                        control,
                    )
                    .await?;
                },
                None => {
                    let host = host
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .to_owned();
                    let tcp = TcpStream::connect((host.as_str(), port))
                        .await
                        .map_err(|e| Exception::throw_message(&ctx2, &e.to_string()))?;
                    if let Some(socket) = session.get::<_, Option<Object>>("socket")? {
                        for (kind, address) in
                            [("local", tcp.local_addr()), ("remote", tcp.peer_addr())]
                        {
                            if let Ok(addr) = address {
                                socket.set(format!("{kind}Address"), addr.ip().to_string())?;
                                socket.set(format!("{kind}Port"), addr.port())?;
                                socket.set(
                                    format!("{kind}Family"),
                                    if addr.is_ipv4() { "IPv4" } else { "IPv6" },
                                )?;
                            }
                        }
                    }
                    if secure {
                        let tls_opts = tls_opts.unwrap();
                        let context = if let Some(sc) = tls_opts.secure_context.clone() {
                            sc
                        } else {
                            SecureContext::from_options(&tls_opts)
                                .map_err(|e| Exception::throw_message(&ctx2, &e))?
                        };
                        let send_sni = tls_opts.servername.as_deref() != Some("");
                        let name = tls_opts
                            .servername
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| host.clone());
                        let connect_opts = ConnectOptions {
                            use_default_identity: false,
                            context,
                            identity_name: name.clone(),
                            sni_name: send_sni.then(|| name.clone()),
                            reject_unauthorized: tls_opts.reject_unauthorized,
                            timeout: None,
                            verify_record: (!tls_opts.reject_unauthorized).then(|| {
                                Arc::new(std::sync::Mutex::new(lexe_tls::backend::VerifyRecord {
                                    ok: true,
                                    error: None,
                                }))
                            }),
                            session: tls_opts.session.clone(),
                            session_slot: None,
                            session_notify: None,
                        };
                        let tls = tls_connect(tcp, connect_opts)
                            .await
                            .map_err(|e| Exception::throw_message(&ctx2, &e.to_string()))?;
                        if tls_opts.reject_unauthorized {
                            // This direct connection never passes through TLSSocket.
                            let info = lexe_tls::backend::inspect_client_connection(&tls, None);
                            let certs =
                                lexe_tls::certificate::parse_cert_chain_der(&info.peer_certs)
                                    .map_err(|e| Exception::throw_message(&ctx2, &e.to_string()))?;
                            if let Some(err) = lexe_tls::identity::check_peer_identity(
                                &ctx2,
                                &name,
                                certs.first(),
                                check_identity,
                            )? {
                                return Err(ctx2.throw(err));
                            }
                        }
                        run_h2_session(
                            tls,
                            session,
                            &ctx2,
                            handshake_tx,
                            cmd_rx,
                            None,
                            max_concurrent_cap,
                            control,
                        )
                        .await?;
                    } else {
                        run_h2_session(
                            tcp,
                            session,
                            &ctx2,
                            handshake_tx,
                            cmd_rx,
                            None,
                            max_concurrent_cap,
                            control,
                        )
                        .await?;
                    }
                },
            }
            Ok(())
        }
        .await;

        if let Err(err) = result {
            let error = if err.is_exception() {
                ctx2.catch()
            } else {
                Exception::from_message(ctx2.clone(), &err.to_string())?.into_value()
            };
            let cancelled = {
                let mut state = pending.borrow_mut();
                let closed = state.destroyed;
                state.idle.cancel();
                state.closed = true;
                state.destroyed = true;
                state.loop_ref.unreference();
                state.cmd_tx = None;
                closed
            };
            if !cancelled {
                if pending.borrow().has_listener_str("error") {
                    ClientHttp2Session::emit_str(
                        pending.clone(),
                        &ctx2,
                        "error",
                        vec![error],
                        false,
                    )?;
                }
                ClientHttp2Session::emit_str(pending, &ctx2, "close", vec![], false)?;
            }
        }
        Ok(())
    });

    Ok(session_out)
}

fn value_to_string<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<String> {
    if let Some(s) = value.as_string() {
        return s.to_string();
    }
    if let Some(n) = value.as_number() {
        return Ok(n.to_string());
    }
    let s: String = ctx.eval::<Function, _>("String")?.call((value,))?;
    Ok(s)
}
