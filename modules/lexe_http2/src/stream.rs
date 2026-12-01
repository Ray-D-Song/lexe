// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::HashMap,
    future::poll_fn,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use bytes::Bytes;
use http::{
    header::{HeaderName, HeaderValue},
    HeaderMap, Request, Uri,
};
use lexe_buffer::Buffer;
use lexe_context::CtxExtension;
use lexe_events::{Emitter, EventEmitter, EventList};
use lexe_utils::bytes::ObjectBytes;
use rquickjs::{
    class::{Trace, Tracer},
    prelude::{Opt, Rest, This},
    Array, Class, Ctx, Exception, Function, IntoJs, JsLifetime, Null, Object, Result, Undefined,
    Value,
};
use tokio::sync::{mpsc, oneshot, Notify};

pub enum ClientStreamMsg {
    Data(Bytes),
    End(Option<Bytes>),
    Reset(u32),
}

pub type PushStreamHandle = (
    mpsc::UnboundedSender<ServerStreamMsg>,
    oneshot::Receiver<()>,
);
pub type PushPromiseReplyTx = oneshot::Sender<std::result::Result<PushStreamHandle, String>>;
pub type ClientPushStreamInit<'js> = (
    Class<'js, Http2Stream<'js>>,
    Arc<AtomicBool>,
    Arc<Notify>,
    Object<'js>,
);

pub enum ServerStreamMsg {
    Head {
        status: u16,
        headers: Vec<(String, String)>,
        end_stream: bool,
    },
    Data(Bytes),
    End {
        body: Option<Bytes>,
        trailers: Vec<(String, String)>,
    },
    PushPromise {
        request: Request<()>,
        header_pairs: Vec<(String, String)>,
        reply_tx: PushPromiseReplyTx,
    },
    Reset(u32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StreamRole {
    Request,
    Response,
}

#[rquickjs::class]
pub struct Http2Stream<'js> {
    emitter: EventEmitter<'js>,
    role: StreamRole,
    method: String,
    path: String,
    scheme: String,
    authority: String,
    pub(crate) headers: Object<'js>,
    server_response_headers: Option<Object<'js>>,
    pub(crate) status_code: u16,
    server_head_sent: bool,
    server_trailers: Vec<(String, String)>,
    pub(crate) closed: bool,
    pub(crate) destroyed: bool,
    paused: Arc<AtomicBool>,
    resume_notify: Arc<Notify>,
    write_tx: Option<mpsc::UnboundedSender<ClientStreamMsg>>,
    server_tx: Option<mpsc::UnboundedSender<ServerStreamMsg>>,
}

unsafe impl<'js> JsLifetime<'js> for Http2Stream<'js> {
    type Changed<'to> = Http2Stream<'to>;
}

impl<'js> Trace<'js> for Http2Stream<'js> {
    fn trace<'a>(&self, t: Tracer<'a, 'js>) {
        self.emitter.trace(t);
        self.headers.trace(t);
        self.server_response_headers.trace(t);
    }
}

impl<'js> Emitter<'js> for Http2Stream<'js> {
    fn get_event_list(&self) -> Arc<std::sync::RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }
}

impl<'js> Http2Stream<'js> {
    pub fn new_server_stream(
        ctx: &Ctx<'js>,
        method: String,
        path: String,
        scheme: String,
        authority: String,
        header_map: &HeaderMap,
        server_tx: mpsc::UnboundedSender<ServerStreamMsg>,
    ) -> Result<(Class<'js, Self>, Arc<AtomicBool>, Arc<Notify>)> {
        let headers = headers_to_js_object_no_status(ctx, header_map)?;
        let _ = headers.set(":method", method.as_str());
        let _ = headers.set(":path", path.as_str());
        let _ = headers.set(":scheme", scheme.as_str());
        let _ = headers.set(":authority", authority.as_str());
        let paused = Arc::new(AtomicBool::new(false));
        let resume_notify = Arc::new(Notify::new());
        let instance = Class::instance(
            ctx.clone(),
            Self {
                emitter: EventEmitter::new(),
                role: StreamRole::Response,
                method,
                path,
                scheme,
                authority,
                headers,
                server_response_headers: None,
                status_code: 200,
                server_head_sent: false,
                server_trailers: Vec::new(),
                closed: false,
                destroyed: false,
                paused: paused.clone(),
                resume_notify: resume_notify.clone(),
                write_tx: None,
                server_tx: Some(server_tx),
            },
        )?;
        Ok((instance, paused, resume_notify))
    }

    pub fn new_client_request(
        ctx: &Ctx<'js>,
        method: String,
        path: String,
        scheme: String,
        authority: String,
        write_tx: mpsc::UnboundedSender<ClientStreamMsg>,
    ) -> Result<(Class<'js, Self>, Arc<AtomicBool>, Arc<Notify>)> {
        let paused = Arc::new(AtomicBool::new(false));
        let resume_notify = Arc::new(Notify::new());
        let instance = Class::instance(
            ctx.clone(),
            Self {
                emitter: EventEmitter::new(),
                role: StreamRole::Request,
                method,
                path,
                scheme,
                authority,
                headers: Object::new(ctx.clone())?,
                server_response_headers: None,
                status_code: 200,
                server_head_sent: false,
                server_trailers: Vec::new(),
                closed: false,
                destroyed: false,
                paused: paused.clone(),
                resume_notify: resume_notify.clone(),
                write_tx: Some(write_tx),
                server_tx: None,
            },
        )?;
        Ok((instance, paused, resume_notify))
    }

    pub fn new_client_push_stream(
        ctx: &Ctx<'js>,
        method: String,
        path: String,
        scheme: String,
        authority: String,
        header_map: &HeaderMap,
    ) -> Result<ClientPushStreamInit<'js>> {
        let headers = headers_to_js_object_no_status(ctx, header_map)?;
        let _ = headers.set(":method", method.as_str());
        let _ = headers.set(":path", path.as_str());
        let _ = headers.set(":scheme", scheme.as_str());
        let _ = headers.set(":authority", authority.as_str());
        let paused = Arc::new(AtomicBool::new(false));
        let resume_notify = Arc::new(Notify::new());
        let instance = Class::instance(
            ctx.clone(),
            Self {
                emitter: EventEmitter::new(),
                role: StreamRole::Request,
                method,
                path,
                scheme,
                authority,
                headers: headers.clone(),
                server_response_headers: None,
                status_code: 200,
                server_head_sent: false,
                server_trailers: Vec::new(),
                closed: false,
                destroyed: false,
                paused: paused.clone(),
                resume_notify: resume_notify.clone(),
                write_tx: None,
                server_tx: None,
            },
        )?;
        Ok((instance, paused, resume_notify, headers))
    }

    fn collect_server_headers(&self) -> Result<Vec<(String, String)>> {
        let Some(ref target) = self.server_response_headers else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for entry in target.props::<String, Value>() {
            let (key, val) = entry?;
            let lower = key.to_ascii_lowercase();
            if lower.starts_with(':') {
                continue;
            }
            if let Some(arr) = val.as_array() {
                for item in arr.iter::<Value>() {
                    let v = item?;
                    if let Some(s) = v.as_string() {
                        out.push((lower.clone(), s.to_string()?));
                    }
                }
            } else if let Some(s) = val.as_string() {
                out.push((lower, s.to_string()?));
            }
        }
        Ok(out)
    }

    fn send_server_head(&mut self, end_stream: bool) -> Result<()> {
        if self.server_head_sent {
            return Ok(());
        }
        self.server_head_sent = true;
        let headers = self.collect_server_headers()?;
        if let Some(ref tx) = self.server_tx {
            let _ = tx.send(ServerStreamMsg::Head {
                status: self.status_code,
                headers,
                end_stream,
            });
        }
        if end_stream {
            self.server_tx = None;
        }
        Ok(())
    }
}

pub fn headers_to_js_object<'js>(
    ctx: &Ctx<'js>,
    status: u16,
    map: &HeaderMap,
) -> Result<Object<'js>> {
    let obj = headers_to_js_object_no_status(ctx, map)?;
    obj.set(":status", status)?;
    Ok(obj)
}

pub fn headers_to_js_object_no_status<'js>(ctx: &Ctx<'js>, map: &HeaderMap) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    let mut grouped: HashMap<&str, Vec<&str>> = HashMap::new();
    for (name, value) in map.iter() {
        grouped
            .entry(name.as_str())
            .or_default()
            .push(value.to_str().unwrap_or(""));
    }
    for (key, vals) in grouped {
        if vals.len() == 1 {
            obj.set(key, vals[0])?;
        } else if key == "cookie" {
            obj.set(key, vals.join("; "))?;
        } else if key == "set-cookie" {
            let arr = Array::new(ctx.clone())?;
            for (i, val) in vals.iter().enumerate() {
                arr.set(i, *val)?;
            }
            obj.set(key, arr)?;
        } else {
            obj.set(key, vals.join(", "))?;
        }
    }
    Ok(obj)
}

pub async fn send_h2_bytes(
    send_stream: &mut h2::SendStream<Bytes>,
    bytes: Bytes,
    end_stream: bool,
) -> bool {
    if bytes.is_empty() {
        return send_stream.send_data(bytes, end_stream).is_ok();
    }
    let mut offset = 0;
    while offset < bytes.len() {
        let remaining = bytes.len() - offset;
        send_stream.reserve_capacity(remaining);
        match poll_fn(|cx| send_stream.poll_capacity(cx)).await {
            Some(Ok(cap)) if cap > 0 => {
                let take = cap.min(remaining);
                let chunk = bytes.slice(offset..offset + take);
                offset += take;
                let is_end = end_stream && offset == bytes.len();
                if send_stream.send_data(chunk, is_end).is_err() {
                    return false;
                }
            },
            _ => return false,
        }
    }
    true
}

pub fn emit_stream_error_and_close<'js>(
    ctx: &Ctx<'js>,
    stream: &Class<'js, Http2Stream<'js>>,
    message: &str,
    emit_aborted: bool,
) {
    let already_closed = stream.borrow().closed || stream.borrow().destroyed;
    if already_closed {
        return;
    }
    if emit_aborted {
        let _ = Http2Stream::emit_str(stream.clone(), ctx, "aborted", vec![], false);
    }
    if stream.borrow().has_listener_str("error") {
        if let Ok(err) = Exception::from_message(ctx.clone(), message) {
            let _ =
                Http2Stream::emit_str(stream.clone(), ctx, "error", vec![err.into_value()], false);
        }
    }
    let already = {
        let mut borrow = stream.borrow_mut();
        let prev = borrow.closed;
        borrow.closed = true;
        prev
    };
    if !already {
        let _ = Http2Stream::emit_str(stream.clone(), ctx, "close", vec![], false);
    }
}

pub async fn pump_h2_recv_stream<'js>(
    ctx: &Ctx<'js>,
    stream: &Class<'js, Http2Stream<'js>>,
    body: &mut h2::RecvStream,
    paused: &Arc<AtomicBool>,
    resume_notify: &Arc<Notify>,
    emit_aborted_on_error: bool,
) -> Result<(u64, bool)> {
    let mut bytes_read = 0u64;
    while let Some(chunk_res) = body.data().await {
        while paused.load(Ordering::Acquire) {
            if stream.borrow().destroyed || stream.borrow().closed {
                break;
            }
            resume_notify.notified().await;
        }
        if stream.borrow().destroyed {
            return Ok((bytes_read, false));
        }
        match chunk_res {
            Ok(chunk) => {
                bytes_read += chunk.len() as u64;
                let _ = body.flow_control().release_capacity(chunk.len());
                if !chunk.is_empty() {
                    let buf = Buffer(chunk.to_vec())
                        .into_js(ctx)
                        .unwrap_or_else(|_| Undefined.into_value(ctx.clone()));
                    let _ = Http2Stream::emit_str(stream.clone(), ctx, "data", vec![buf], false);
                }
            },
            Err(e) => {
                emit_stream_error_and_close(ctx, stream, &e.to_string(), emit_aborted_on_error);
                return Ok((bytes_read, false));
            },
        }
    }

    if !stream.borrow().destroyed {
        if let Ok(Some(trailers)) = body.trailers().await {
            if let Ok(trailer_obj) = headers_to_js_object_no_status(ctx, &trailers) {
                let _ = Http2Stream::emit_str(
                    stream.clone(),
                    ctx,
                    "trailers",
                    vec![trailer_obj.into_value()],
                    false,
                );
            }
        }
        let _ = Http2Stream::emit_str(stream.clone(), ctx, "end", vec![], false);
    }
    Ok((bytes_read, true))
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> Http2Stream<'js> {
    #[qjs(get, enumerable)]
    fn method(&self) -> String {
        self.method.clone()
    }

    #[qjs(get, enumerable)]
    fn url(&self) -> String {
        self.path.clone()
    }

    #[qjs(get, enumerable)]
    fn scheme(&self) -> String {
        self.scheme.clone()
    }

    #[qjs(get, enumerable)]
    fn authority(&self) -> String {
        self.authority.clone()
    }

    #[qjs(get, enumerable)]
    fn headers(&self) -> Object<'js> {
        self.headers.clone()
    }

    #[qjs(get, enumerable)]
    fn http_version(&self) -> &'static str {
        "2.0"
    }

    #[qjs(get, enumerable)]
    fn closed(&self) -> bool {
        self.closed
    }

    #[qjs(get, enumerable)]
    fn destroyed(&self) -> bool {
        self.destroyed
    }

    #[qjs(get, enumerable)]
    fn push_allowed(&self) -> bool {
        self.role == StreamRole::Response
            && !self.closed
            && !self.destroyed
            && self.server_tx.is_some()
    }

    #[qjs(get, rename = "statusCode")]
    fn status_code_get(&self) -> u16 {
        self.status_code
    }

    #[qjs(set, rename = "statusCode")]
    fn status_code_set(&mut self, code: u16) {
        self.status_code = code;
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn pause(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow().paused.store(true, Ordering::Release);
        this.0
    }

    pub fn resume(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        let notify = {
            let borrow = this.borrow();
            borrow.paused.store(false, Ordering::Release);
            borrow.resume_notify.clone()
        };
        notify.notify_waiters();
        this.0
    }

    pub fn set_timeout(
        this: This<Class<'js, Self>>,
        _msecs: Opt<Value<'js>>,
        _cb: Opt<Function<'js>>,
    ) -> Class<'js, Self> {
        this.0
    }

    pub fn respond(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        headers: Opt<Value<'js>>,
        options: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        if this.borrow().role != StreamRole::Response {
            return Err(Exception::throw_type(
                &ctx,
                "respond is only valid on a server HTTP/2 stream",
            ));
        }
        let end_stream = options
            .0
            .as_ref()
            .and_then(|v| v.as_object())
            .and_then(|o| o.get::<_, Option<bool>>("endStream").ok().flatten())
            .unwrap_or(false);

        let mut stream = this.borrow_mut();
        let resp_headers = Object::new(ctx.clone())?;
        if let Some(hdrs) = headers.0 {
            if let Some(obj) = hdrs.as_object() {
                if let Ok(Some(status)) = obj.get::<_, Option<i32>>(":status") {
                    stream.status_code = status as u16;
                }
            }
            apply_header_value(&ctx, &resp_headers, hdrs)?;
        }
        stream.server_response_headers = Some(resp_headers);
        stream.send_server_head(end_stream)?;
        drop(stream);
        Ok(this.0)
    }

    pub fn write(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        chunk: Value<'js>,
        encoding_or_cb: Opt<Value<'js>>,
        cb: Opt<Function<'js>>,
    ) -> Result<bool> {
        let callback =
            cb.0.or_else(|| encoding_or_cb.0.and_then(|v| v.into_function()));
        let bytes = value_to_bytes(&ctx, chunk)?;
        let role = this.borrow().role;
        if role == StreamRole::Response {
            let mut stream = this.borrow_mut();
            stream.send_server_head(false)?;
            if let Some(ref tx) = stream.server_tx {
                let _ = tx.send(ServerStreamMsg::Data(Bytes::from(bytes)));
            }
        } else {
            let tx = this.borrow().write_tx.clone();
            if let Some(tx) = tx {
                let _ = tx.send(ClientStreamMsg::Data(Bytes::from(bytes)));
            }
        }
        if let Some(cb) = callback {
            cb.defer(())?;
        }
        Ok(true)
    }

    pub fn write_head(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        status: Value<'js>,
        headers: Opt<Value<'js>>,
    ) -> Result<()> {
        if this.borrow().role != StreamRole::Response {
            return Err(Exception::throw_type(
                &ctx,
                "writeHead on non-response stream",
            ));
        }
        let mut stream = this.borrow_mut();
        let code = status.as_int().unwrap_or(stream.status_code as i32) as u16;
        stream.status_code = code;
        let resp_headers = Object::new(ctx.clone())?;
        if let Some(extra) = headers.0 {
            apply_header_value(&ctx, &resp_headers, extra)?;
        }
        stream.server_response_headers = Some(resp_headers);
        stream.send_server_head(false)?;
        Ok(())
    }

    pub fn add_trailers(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        headers: Value<'js>,
    ) -> Result<()> {
        if this.borrow().role != StreamRole::Response {
            return Ok(());
        }
        let mut pairs = Vec::new();
        if let Some(obj) = headers.as_object() {
            for entry in obj.props::<String, Value>() {
                let (key, val) = entry?;
                let lower = key.to_ascii_lowercase();
                if lower.starts_with(':') {
                    continue;
                }
                if let Some(arr) = val.as_array() {
                    for item in arr.iter::<Value>() {
                        pairs.push((lower.clone(), value_to_string(&ctx, item?)?));
                    }
                } else if !val.is_undefined() {
                    pairs.push((lower, value_to_string(&ctx, val)?));
                }
            }
        }
        this.borrow_mut().server_trailers.extend(pairs);
        Ok(())
    }

    pub fn end(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let mut data_val = None;
        let mut callback = None;
        for arg in args.0 {
            if arg.is_function() {
                callback = arg.into_function();
            } else if !arg.is_undefined() && !arg.is_null() && data_val.is_none() {
                data_val = Some(arg);
            }
        }
        let body = data_val
            .map(|v| value_to_bytes(&ctx, v))
            .transpose()?
            .map(Bytes::from);

        if this.borrow().role == StreamRole::Response {
            let mut stream = this.borrow_mut();
            if stream.closed || stream.destroyed || stream.server_tx.is_none() {
                if let Some(cb) = callback {
                    cb.defer(())?;
                }
                return Ok(this.0.clone());
            }
            let trailers = std::mem::take(&mut stream.server_trailers);
            let only_empty_end = !stream.server_head_sent
                && body.as_ref().is_none_or(|b| b.is_empty())
                && trailers.is_empty();
            if only_empty_end {
                stream.send_server_head(true)?;
            } else {
                stream.send_server_head(false)?;
                if let Some(tx) = stream.server_tx.take() {
                    let _ = tx.send(ServerStreamMsg::End { body, trailers });
                }
            }
            drop(stream);
            if let Some(cb) = callback {
                cb.defer(())?;
            }
            return Ok(this.0);
        }

        let tx = this.borrow_mut().write_tx.take();
        if let Some(tx) = tx {
            let _ = tx.send(ClientStreamMsg::End(body));
        }
        if let Some(cb) = callback {
            cb.defer(())?;
        }
        Ok(this.0)
    }

    pub fn push_stream(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        headers: Object<'js>,
        options_or_cb: Opt<Value<'js>>,
        cb: Opt<Function<'js>>,
    ) -> Result<()> {
        let callback =
            cb.0.or_else(|| options_or_cb.0.and_then(|v| v.into_function()))
                .ok_or_else(|| {
                    let err = Exception::from_message(
                        ctx.clone(),
                        "The \"callback\" argument must be of type function",
                    )
                    .unwrap();
                    let _ = err.as_object().set("code", "ERR_INVALID_ARG_TYPE");
                    ctx.throw(err.into_value())
                })?;

        let (server_tx, scheme_default, authority_default, invalid) = {
            let borrow = this.borrow();
            (
                borrow.server_tx.clone(),
                borrow.scheme.clone(),
                borrow.authority.clone(),
                borrow.closed || borrow.destroyed || borrow.role != StreamRole::Response,
            )
        };

        if invalid || server_tx.is_none() {
            let err = Exception::from_message(ctx.clone(), "HTTP/2 push stream unavailable")?;
            let _ = err.as_object().set("code", "ERR_HTTP2_PUSH_DISABLED");
            let _ = callback.call::<_, ()>((err.into_value(),));
            return Ok(());
        }
        let server_tx = server_tx.unwrap();

        let mut method = "GET".to_string();
        let mut path = "/".to_string();
        let mut scheme = scheme_default;
        let mut authority = authority_default;
        let mut header_pairs = Vec::new();
        for entry in headers.props::<String, Value>() {
            let (key, val) = entry?;
            let lower = key.to_ascii_lowercase();
            match lower.as_str() {
                ":method" => method = value_to_string(&ctx, val)?,
                ":path" => path = value_to_string(&ctx, val)?,
                ":scheme" => scheme = value_to_string(&ctx, val)?,
                ":authority" => authority = value_to_string(&ctx, val)?,
                _ => {
                    if let Some(arr) = val.as_array() {
                        for item in arr.iter::<Value>() {
                            header_pairs.push((lower.clone(), value_to_string(&ctx, item?)?));
                        }
                    } else if !val.is_undefined() {
                        header_pairs.push((lower, value_to_string(&ctx, val)?));
                    }
                },
            }
        }

        let uri: Uri = format!("{scheme}://{authority}{path}")
            .parse()
            .unwrap_or_else(|_| Uri::from_static("/"));
        let mut req_builder = Request::builder().uri(uri).method(method.as_str());
        let mut header_map = HeaderMap::new();
        for (k, v) in &header_pairs {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                header_map.append(name.clone(), val.clone());
                req_builder = req_builder.header(name, val);
            }
        }
        let Ok(request) = req_builder.body(()) else {
            let err = Exception::from_message(ctx.clone(), "Invalid push promise request headers")?;
            let _ = err.as_object().set("code", "ERR_HTTP2_ERROR");
            let _ = callback.call::<_, ()>((err.into_value(),));
            return Ok(());
        };

        let (reply_tx, reply_rx) = oneshot::channel();
        if server_tx
            .send(ServerStreamMsg::PushPromise {
                request,
                header_pairs: header_pairs.clone(),
                reply_tx,
            })
            .is_err()
        {
            let err = Exception::from_message(ctx.clone(), "HTTP/2 push disabled")?;
            let _ = err.as_object().set("code", "ERR_HTTP2_PUSH_DISABLED");
            let _ = callback.call::<_, ()>((err.into_value(),));
            return Ok(());
        }

        let ctx2 = ctx.clone();
        ctx.spawn_exit_simple(async move {
            match reply_rx.await {
                Ok(Ok((push_tx, done_rx))) => {
                    let (push_stream, _, _) = Http2Stream::new_server_stream(
                        &ctx2,
                        method,
                        path,
                        scheme,
                        authority,
                        &header_map,
                        push_tx,
                    )?;
                    let hdr_obj = push_stream.borrow().headers.clone();
                    let _ = callback.call::<_, ()>((
                        Null.into_js(&ctx2)?,
                        push_stream.clone(),
                        hdr_obj,
                    ));
                    let ctx_done = ctx2.clone();
                    let p_stream_done = push_stream;
                    ctx2.spawn_exit_simple(async move {
                        let _ = done_rx.await;
                        let already_closed = {
                            let mut b = p_stream_done.borrow_mut();
                            let prev = b.closed;
                            b.closed = true;
                            prev
                        };
                        if !already_closed {
                            let _ = Http2Stream::emit_str(
                                p_stream_done,
                                &ctx_done,
                                "close",
                                vec![],
                                false,
                            );
                        }
                        Ok(())
                    });
                },
                Ok(Err(msg)) => {
                    let err = Exception::from_message(ctx2.clone(), &msg)?;
                    let _ = err.as_object().set("code", "ERR_HTTP2_PUSH_DISABLED");
                    let _ = callback.call::<_, ()>((err.into_value(),));
                },
                Err(_) => {
                    let err = Exception::from_message(ctx2.clone(), "HTTP/2 push aborted")?;
                    let _ = err.as_object().set("code", "ERR_HTTP2_PUSH_DISABLED");
                    let _ = callback.call::<_, ()>((err.into_value(),));
                },
            }
            Ok(())
        });

        Ok(())
    }

    pub fn close(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        code_or_cb: Opt<Value<'js>>,
        cb: Opt<Function<'js>>,
    ) -> Result<()> {
        let mut code = 0u32;
        let mut callback = cb.0;
        if let Some(first) = code_or_cb.0 {
            if first.is_function() {
                callback = first.into_function();
            } else if let Some(n) = first.as_int() {
                code = n.max(0) as u32;
            }
        }
        let already_closed = {
            let mut borrow = this.borrow_mut();
            let prev = borrow.closed;
            borrow.closed = true;
            borrow.paused.store(false, Ordering::Release);
            borrow.resume_notify.notify_waiters();
            if let Some(tx) = borrow.write_tx.take() {
                let _ = tx.send(ClientStreamMsg::Reset(code));
            }
            if let Some(tx) = borrow.server_tx.take() {
                let _ = tx.send(ServerStreamMsg::Reset(code));
            }
            prev
        };
        if let Some(cb) = callback {
            cb.defer(())?;
        }
        if !already_closed {
            Self::emit_str(this.0, &ctx, "close", vec![], false)?;
        }
        Ok(())
    }

    pub fn destroy(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        _err: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let already_closed = {
            let mut borrow = this.borrow_mut();
            let prev = borrow.closed;
            borrow.destroyed = true;
            borrow.closed = true;
            borrow.paused.store(false, Ordering::Release);
            borrow.resume_notify.notify_waiters();
            if let Some(tx) = borrow.write_tx.take() {
                let _ = tx.send(ClientStreamMsg::Reset(0x8)); // CANCEL
            }
            if let Some(tx) = borrow.server_tx.take() {
                let _ = tx.send(ServerStreamMsg::Reset(0x8));
            }
            prev
        };
        if !already_closed {
            Self::emit_str(this.0.clone(), &ctx, "close", vec![], false)?;
        }
        Ok(this.0)
    }
}

fn apply_header_value<'js>(ctx: &Ctx<'js>, target: &Object<'js>, value: Value<'js>) -> Result<()> {
    if let Some(obj) = value.as_object() {
        for entry in obj.props::<String, Value>() {
            let (key, val) = entry?;
            set_header_field(ctx, target, key, val)?;
        }
    } else if let Some(arr) = value.as_array() {
        for item in arr.iter::<Value>() {
            let item = item?;
            if let Some(pair) = item.as_array() {
                let mut iter = pair.iter::<Value>();
                let name = iter
                    .next()
                    .transpose()?
                    .and_then(|v| v.as_string().map(|s| s.to_string()))
                    .transpose()?
                    .unwrap_or_default();
                let val = iter
                    .next()
                    .transpose()?
                    .unwrap_or(Undefined.into_value(ctx.clone()));
                set_header_field(ctx, target, name, val)?;
            }
        }
    }
    Ok(())
}

fn set_header_field<'js>(
    ctx: &Ctx<'js>,
    target: &Object<'js>,
    name: String,
    value: Value<'js>,
) -> Result<()> {
    if name.eq_ignore_ascii_case(":status") {
        return Ok(());
    }
    if value.is_array() {
        let arr = value.as_array().unwrap();
        let js_arr = Array::new(ctx.clone())?;
        for (i, item) in arr.iter::<Value>().enumerate() {
            js_arr.set(i, value_to_string(ctx, item?)?)?;
        }
        let _ = target.set(name, js_arr);
    } else {
        let _ = target.set(name, value_to_string(ctx, value)?);
    }
    Ok(())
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

fn value_to_bytes<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Vec<u8>> {
    ObjectBytes::from(ctx, &value)?.into_bytes(ctx)
}
