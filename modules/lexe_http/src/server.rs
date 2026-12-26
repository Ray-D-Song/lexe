//! The Node-compatible HTTP/1 server deliberately owns its Hyper listener
//! (with an opt-in lenient HTTP/1.1 parser when `insecureHTTPParser: true` is set).
//! This mirrors Bun's architecture: `node:http` is an HTTP server, not a
//! parser bolted onto the public `node:net` server.
use std::{
    cell::RefCell,
    collections::HashMap,
    convert::Infallible,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full, StreamBody};
use hyper::{
    body::{Frame, Incoming},
    header::{HeaderName, HeaderValue},
    server::conn::http1,
    service::service_fn,
    HeaderMap, Request as HyperRequest, Response as HyperResponse, StatusCode,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use lexe_async_hooks::{NativeAsyncResource, NativeAsyncScope};
use lexe_buffer::Buffer;
use lexe_context::CtxExtension;
use lexe_events::{Emitter, EventEmitter, EventList};
use lexe_net::Socket;
use lexe_timers::{poll_timers, resume_timer_loop_if_idle, ExecutingTimer};
use lexe_utils::{
    accept::{
        classify_accept_error, warn_accept_fatal, warn_connection_init, AcceptBackoff,
        AcceptErrorAction,
    },
    ctx::next_tick,
    event_loop::{self, EventLoopRef},
    module::{export_default, ModuleInfo},
    object::ObjectExt,
    perf::{self, PerfEntryKind},
    time,
};
use rquickjs::{
    class::{Trace, Tracer},
    module::{Declarations, Exports, ModuleDef},
    prelude::{Func, Opt, Rest, This},
    qjs, Array, Class, Ctx, Exception, Function, IntoJs, JsLifetime, Null, Object, Result,
    Undefined, Value,
};
#[cfg(windows)]
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions as NamedPipeServerOptions};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    net::TcpListener,
    sync::{broadcast, mpsc, oneshot, watch},
};
use tokio_stream::{wrappers::UnboundedReceiverStream, StreamExt};

use crate::{
    headers::{
        early_hint_link, header_value_to_list_with_kind, parse_write_or_end_args, reject_write,
        throw_coded, throw_content_length_mismatch, throw_headers_sent, validate_header_name,
        validate_header_name_str, validate_header_value, ErrorKind, HeaderStore,
    },
    io::{wait_destroy, HttpServerIo, ResponseTrailers, WriteCmd},
    lenient_http1::{serve_lenient_connection, LenientClientError, LenientConnConfig},
};

pub const MAX_HEADER_SIZE: usize = 16 * 1024;
pub(crate) const DEFAULT_HIGH_WATER_MARK: usize = if cfg!(windows) { 16 * 1024 } else { 64 * 1024 };

pub const HTTP_METHODS: [&str; 35] = [
    "ACL",
    "BIND",
    "CHECKOUT",
    "CONNECT",
    "COPY",
    "DELETE",
    "GET",
    "HEAD",
    "LINK",
    "LOCK",
    "M-SEARCH",
    "MERGE",
    "MKACTIVITY",
    "MKCALENDAR",
    "MKCOL",
    "MOVE",
    "NOTIFY",
    "OPTIONS",
    "PATCH",
    "POST",
    "PROPFIND",
    "PROPPATCH",
    "PURGE",
    "PUT",
    "QUERY",
    "REBIND",
    "REPORT",
    "SEARCH",
    "SOURCE",
    "SUBSCRIBE",
    "TRACE",
    "UNBIND",
    "UNLINK",
    "UNLOCK",
    "UNSUBSCRIBE",
];

/// The JS runtime serializes callbacks. Never hold a per-runtime lock or an
/// active async context while waiting for another request or network I/O.
pub(crate) struct HttpContext<'js> {
    ctx: Ctx<'js>,
    object: Object<'js>,
    resource: NativeAsyncResource,
}

impl<'js> HttpContext<'js> {
    pub(crate) fn incoming(ctx: &Ctx<'js>, object: Object<'js>) -> Result<Self> {
        Self::new(ctx, object, "HTTPINCOMINGMESSAGE")
    }

    fn new(ctx: &Ctx<'js>, object: Object<'js>, kind: &str) -> Result<Self> {
        let resource = NativeAsyncResource::new(ctx, object.clone(), kind)?;
        Ok(Self {
            ctx: ctx.clone(),
            object,
            resource,
        })
    }

    pub(crate) fn enter(&self) -> Result<NativeAsyncScope<'js>> {
        self.resource.enter(&self.ctx, self.object.clone())
    }
}

impl Drop for HttpContext<'_> {
    fn drop(&mut self) {
        self.resource.destroy(&self.ctx);
    }
}

pub(crate) fn build_incoming_headers_js<'js, I>(
    ctx: &Ctx<'js>,
    pairs: I,
) -> Result<(Object<'js>, Vec<String>)>
where
    I: IntoIterator<Item = (String, String)>,
{
    let headers_obj = Object::new(ctx.clone())?;
    let mut raw = Vec::new();
    let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
    for (name, value) in pairs {
        raw.push(name.clone());
        raw.push(value.clone());
        grouped
            .entry(name.to_ascii_lowercase())
            .or_default()
            .push(value);
    }
    for (name, values) in grouped {
        if name == "set-cookie" {
            let cookies = Array::new(ctx.clone())?;
            for (index, value) in values.into_iter().enumerate() {
                cookies.set(index, value)?;
            }
            headers_obj.set(name, cookies)?;
        } else {
            let separator = if name == "cookie" { "; " } else { ", " };
            headers_obj.set(name, values.join(separator))?;
        }
    }
    Ok((headers_obj, raw))
}

// Keep the original field lines even for headers whose normal representation
// is joined. Most requests never ask for this second view.
fn distinct_fields<'js>(
    ctx: Ctx<'js>,
    raw: &[String],
    cached: &mut Option<Object<'js>>,
) -> Result<Object<'js>> {
    if let Some(fields) = cached {
        return Ok(fields.clone());
    }
    let fields = Object::new_proto(ctx.clone(), None)?;
    for pair in raw.chunks_exact(2) {
        let name = pair[0].to_ascii_lowercase();
        let values = match fields.get::<_, Option<Array>>(name.as_str())? {
            Some(values) => values,
            None => {
                let values = Array::new(ctx.clone())?;
                fields.set(name, values.clone())?;
                values
            },
        };
        values.set(values.len(), pair[1].as_str())?;
    }
    *cached = Some(fields.clone());
    Ok(fields)
}

pub(crate) fn create_server<'js>(
    ctx: Ctx<'js>,
    args: Rest<Value<'js>>,
) -> Result<Class<'js, Server<'js>>> {
    Server::new(ctx, args)
}

enum Listener {
    Tcp(TcpListener),
    #[cfg(unix)]
    Unix(UnixListener),
    #[cfg(windows)]
    NamedPipe {
        path: String,
        server: NamedPipeServer,
    },
}

enum AcceptedStream {
    Tcp(tokio::net::TcpStream, std::net::SocketAddr),
    #[cfg(unix)]
    Unix(UnixStream),
    #[cfg(windows)]
    NamedPipe(NamedPipeServer),
}

impl AcceptedStream {
    fn drop_info<'js>(&self, ctx: &Ctx<'js>) -> Result<Object<'js>> {
        let obj = Object::new(ctx.clone())?;
        if let Self::Tcp(stream, remote) = self {
            if let Ok(local) = stream.local_addr() {
                obj.set("localAddress", local.ip().to_string())?;
                obj.set("localPort", local.port())?;
                obj.set("localFamily", if local.is_ipv4() { "IPv4" } else { "IPv6" })?;
            }
            obj.set("remoteAddress", remote.ip().to_string())?;
            obj.set("remotePort", remote.port())?;
            obj.set(
                "remoteFamily",
                if remote.is_ipv4() { "IPv4" } else { "IPv6" },
            )?;
        }
        Ok(obj)
    }
}

pub(crate) enum ResponseFrame {
    Data(Bytes),
    Trailers(HeaderMap),
}

pub(crate) struct RawResponseHead {
    pub(crate) status_code: u16,
    pub(crate) status_message: Option<String>,
    pub(crate) headers: HeaderStore,
    pub(crate) body_rx: std::pin::Pin<Box<dyn tokio_stream::Stream<Item = ResponseFrame> + Send>>,
    pub(crate) is_head: bool,
}

pub(crate) enum ResponseSink {
    Hyper(oneshot::Sender<HyperResponse<BoxBody<Bytes, Infallible>>>),
    Raw(oneshot::Sender<RawResponseHead>),
}

// Hyper owns at most one unfinished HTTP/1 response per connection. Keep
// its JS owner reachable until we can notify an interrupted pipeline.
type PendingResponse<'js> = Rc<RefCell<Option<Class<'js, ServerResponse<'js>>>>>;

pub(crate) struct ActiveResponseGuard {
    active_requests: Arc<AtomicUsize>,
    activity_tx: mpsc::UnboundedSender<()>,
}

impl ActiveResponseGuard {
    pub(crate) fn new(
        active_requests: Arc<AtomicUsize>,
        activity_tx: mpsc::UnboundedSender<()>,
    ) -> Self {
        active_requests.fetch_add(1, Ordering::Relaxed);
        Self {
            active_requests,
            activity_tx,
        }
    }
}

impl Drop for ActiveResponseGuard {
    fn drop(&mut self) {
        self.active_requests.fetch_sub(1, Ordering::Relaxed);
        let _ = self.activity_tx.send(());
    }
}

struct TrackedResponseBody {
    inner: BoxBody<Bytes, Infallible>,
    trailers: Option<ResponseTrailers>,
    before_end: Option<oneshot::Receiver<()>>,
    _guard: ActiveResponseGuard,
}

impl hyper::body::Body for TrackedResponseBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<std::result::Result<Frame<Self::Data>, Self::Error>>> {
        use std::{future::Future, pin::Pin, task::Poll};
        if self.before_end.is_none() {
            let item = Pin::new(&mut self.inner).poll_frame(cx);
            if let (Some(control), Poll::Ready(Some(Ok(frame)))) = (&self.trailers, &item) {
                if let Some(fields) = frame.trailers_ref() {
                    self.before_end = Some(control.stage(fields));
                }
            }
            if self.before_end.is_none() {
                return item;
            }
        }
        if let Some(wait) = &mut self.before_end {
            let _ = std::task::ready!(Pin::new(wait).poll(cx));
            self.before_end = None;
        }
        Poll::Ready(None)
    }

    fn is_end_stream(&self) -> bool {
        self.before_end.is_none() && self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}

impl Listener {
    async fn accept(&mut self) -> std::io::Result<AcceptedStream> {
        match self {
            Self::Tcp(listener) => listener
                .accept()
                .await
                .map(|(stream, peer)| AcceptedStream::Tcp(stream, peer)),
            #[cfg(unix)]
            Self::Unix(listener) => listener
                .accept()
                .await
                .map(|(stream, _)| AcceptedStream::Unix(stream)),
            #[cfg(windows)]
            Self::NamedPipe { path, server } => {
                server.connect().await?;
                let next = NamedPipeServerOptions::new().create(path.as_str())?;
                let connected = std::mem::replace(server, next);
                Ok(AcceptedStream::NamedPipe(connected))
            },
        }
    }
}

#[rquickjs::class]
pub struct IncomingMessage<'js> {
    emitter: EventEmitter<'js>,
    method: String,
    url: String,
    headers: Object<'js>,
    raw_headers: Vec<String>,
    headers_distinct: Option<Object<'js>>,
    trailers: Object<'js>,
    raw_trailers: Vec<String>,
    trailers_distinct: Option<Object<'js>>,
    body: Vec<u8>,
    total_body_bytes: usize,
    decoder: lexe_string_decoder::StreamDecoder,
    complete: bool,
    end_emitted: bool,
    paused: bool,
    pub(crate) flow_changed: Arc<tokio::sync::Notify>,
    flowing: Option<bool>,
    destroyed: bool,
    closed: bool,
    did_read: bool,
    aborted: bool,
    errored: Value<'js>,
    socket: Value<'js>,
    response_status_code: Option<u16>,
    response_status_message: Option<String>,
}

unsafe impl<'js> JsLifetime<'js> for IncomingMessage<'js> {
    type Changed<'to> = IncomingMessage<'to>;
}

impl<'js> Trace<'js> for IncomingMessage<'js> {
    fn trace<'a>(&self, t: Tracer<'a, 'js>) {
        self.emitter.trace(t);
        self.headers.trace(t);
        self.trailers.trace(t);
        self.headers_distinct.trace(t);
        self.trailers_distinct.trace(t);
        self.errored.trace(t);
        self.socket.trace(t);
    }
}

impl<'js> Emitter<'js> for IncomingMessage<'js> {
    fn get_event_list(&self) -> Arc<std::sync::RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> IncomingMessage<'js> {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'js>, socket: Opt<Value<'js>>) -> Result<Self> {
        let sock = socket.0.unwrap_or_else(|| Value::new_null(ctx.clone()));
        Ok(Self {
            emitter: EventEmitter::new(),
            method: String::new(),
            url: String::new(),
            headers: Object::new(ctx.clone())?,
            raw_headers: Vec::new(),
            trailers: Object::new(ctx.clone())?,
            raw_trailers: Vec::new(),
            headers_distinct: None,
            trailers_distinct: None,
            body: Vec::new(),
            decoder: Default::default(),
            total_body_bytes: 0,
            complete: false,
            end_emitted: false,
            paused: false,
            flow_changed: Arc::default(),
            flowing: None,
            destroyed: false,
            closed: false,
            did_read: false,
            aborted: false,
            errored: Null.into_value(ctx),
            socket: sock,
            response_status_code: None,
            response_status_message: None,
        })
    }

    #[qjs(get, enumerable)]
    fn method(&self) -> String {
        self.method.clone()
    }
    #[qjs(set, rename = "method")]
    fn set_method(&mut self, value: String) {
        self.method = value;
    }
    #[qjs(get, enumerable)]
    fn url(&self) -> String {
        self.url.clone()
    }
    /// Node allows rewriting `req.url` during routing/middleware.
    #[qjs(set, rename = "url")]
    fn set_url(&mut self, value: String) {
        self.url = value;
    }
    #[qjs(get, enumerable)]
    fn headers(&self) -> Object<'js> {
        self.headers.clone()
    }
    #[qjs(get, enumerable)]
    fn headers_distinct(&mut self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        distinct_fields(ctx, &self.raw_headers, &mut self.headers_distinct)
    }
    #[qjs(get, enumerable)]
    fn trailers_distinct(&mut self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        distinct_fields(ctx, &self.raw_trailers, &mut self.trailers_distinct)
    }
    #[qjs(get, enumerable)]
    fn raw_headers(&self) -> Vec<String> {
        self.raw_headers.clone()
    }
    #[qjs(get, enumerable)]
    fn trailers(&self) -> Object<'js> {
        self.trailers.clone()
    }
    #[qjs(get, enumerable)]
    fn raw_trailers(&self) -> Vec<String> {
        self.raw_trailers.clone()
    }
    #[qjs(get, enumerable)]
    fn http_version(&self) -> &'static str {
        "1.1"
    }
    #[qjs(get, enumerable)]
    fn http_version_major(&self) -> u8 {
        1
    }
    #[qjs(get, enumerable)]
    fn http_version_minor(&self) -> u8 {
        1
    }
    #[qjs(get, enumerable)]
    fn complete(&self) -> bool {
        self.complete
    }
    #[qjs(get, enumerable)]
    fn aborted(&self) -> bool {
        self.aborted
    }
    #[qjs(get, enumerable)]
    fn socket(&self) -> Value<'js> {
        self.socket.clone()
    }
    #[qjs(get, enumerable)]
    fn connection(&self) -> Value<'js> {
        self.socket.clone()
    }
    #[qjs(get, enumerable)]
    fn readable_encoding(&self) -> Option<&'static str> {
        self.decoder.encoding()
    }
    pub fn set_encoding(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        label: Opt<Option<rquickjs::CString<'js>>>,
    ) -> Result<Class<'js, Self>> {
        this.borrow_mut().decoder.set(ctx, label)?;
        Ok(this.0)
    }
    pub fn read(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        size: Opt<Option<usize>>,
    ) -> Result<Value<'js>> {
        let size = size.0.flatten();
        lexe_string_decoder::StreamDecoder::check_size(&ctx, size)?;
        if size == Some(0) {
            return Ok(Null.into_value(ctx));
        }
        let mut m = this.borrow_mut();
        let chunk = {
            if m.body.is_empty()
                && m.decoder.buffered_units() == 0
                && !(m.complete && m.decoder.has_pending())
            {
                return Ok(Null.into_value(ctx));
            }
            m.did_read = true;
            m.flow_changed.notify_one();
            match size {
                Some(n) if n <= m.decoder.buffered_units() => Vec::new(),
                Some(n) if m.decoder.encoding().is_none() && n < m.body.len() => {
                    m.body.drain(..n).collect()
                },
                _ => std::mem::take(&mut m.body),
            }
        };
        let eof = m.complete && m.body.is_empty();
        m.decoder.read(&ctx, chunk, eof, size)
    }
    pub fn pause(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        {
            let mut m = this.borrow_mut();
            m.paused = true;
            m.flow_changed.notify_one();
            m.flowing = Some(false);
        }
        this.0
    }
    pub fn resume(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        {
            let mut m = this.borrow_mut();
            m.paused = false;
            m.flow_changed.notify_one();
            m.flowing = Some(true);
        }
        this.0
    }
    #[qjs(rename = "isPaused")]
    pub fn is_paused_js(&self) -> bool {
        self.paused
    }
    pub fn destroy(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        error: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let (should_emit, aborted) = {
            let mut m = this.borrow_mut();
            let already_closed = m.closed;
            m.flow_changed.notify_one();
            let aborted = m.response_status_code.is_some() && !m.complete && !m.aborted;
            m.aborted |= aborted;
            m.destroyed = true;
            m.closed = true;
            let err = error.0.filter(|v| !v.is_undefined() && !v.is_null());
            if let Some(ref e) = err {
                if m.errored.is_null() {
                    m.errored = e.clone();
                }
            }
            ((!already_closed).then_some(err), aborted)
        };
        if aborted {
            Self::emit_str(this.0.clone(), &ctx, "aborted", vec![], false)?;
        }
        if let Some(err_to_emit) = should_emit {
            if let Some(err) = err_to_emit {
                let _ = Self::emit_str(this.0.clone(), &ctx, "error", vec![err], false);
            }
            let _ = Self::emit_str(this.0.clone(), &ctx, "close", vec![], false);
        }
        Ok(this.0)
    }
    pub fn set_timeout(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        _msecs: Opt<Value<'js>>,
        callback: Opt<Function<'js>>,
    ) -> Result<Class<'js, Self>> {
        if let Some(cb) = callback.0 {
            Self::add_event_listener_str(this.0.clone(), &ctx, "timeout", cb, true, false)?;
        }
        Ok(this.0)
    }
    #[qjs(get, rename = "statusCode")]
    fn status_code(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        match self.response_status_code {
            Some(code) => code.into_js(&ctx),
            None => Ok(Undefined.into_value(ctx)),
        }
    }
    #[qjs(get, rename = "statusMessage")]
    fn status_message(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        match self.response_status_message.as_ref() {
            Some(msg) => msg.clone().into_js(&ctx),
            None => Ok(Undefined.into_value(ctx)),
        }
    }
}

impl<'js> IncomingMessage<'js> {
    pub(crate) fn from_server_request(
        ctx: &Ctx<'js>,
        method: String,
        url: String,
        headers: Object<'js>,
        raw_headers: Vec<String>,
        socket: Value<'js>,
    ) -> Result<Self> {
        Ok(Self {
            emitter: EventEmitter::new(),
            method,
            url,
            headers,
            raw_headers,
            trailers: Object::new(ctx.clone())?,
            raw_trailers: Vec::new(),
            headers_distinct: None,
            trailers_distinct: None,
            body: Vec::new(),
            decoder: Default::default(),
            total_body_bytes: 0,
            complete: false,
            end_emitted: false,
            paused: false,
            flow_changed: Arc::default(),
            flowing: None,
            destroyed: false,
            closed: false,
            did_read: false,
            aborted: false,
            errored: Null.into_value(ctx.clone()),
            socket,
            response_status_code: None,
            response_status_message: None,
        })
    }

    pub(crate) fn from_client_response(
        ctx: &Ctx<'js>,
        status_code: u16,
        status_message: Option<String>,
        headers: Object<'js>,
        raw_headers: Vec<String>,
        socket: Value<'js>,
    ) -> Result<Self> {
        Ok(Self {
            emitter: EventEmitter::new(),
            method: String::new(),
            url: String::new(),
            headers,
            raw_headers,
            trailers: Object::new(ctx.clone())?,
            raw_trailers: Vec::new(),
            headers_distinct: None,
            trailers_distinct: None,
            body: Vec::new(),
            decoder: Default::default(),
            total_body_bytes: 0,
            complete: false,
            end_emitted: false,
            paused: false,
            flow_changed: Arc::default(),
            flowing: None,
            destroyed: false,
            closed: false,
            did_read: false,
            aborted: false,
            errored: Null.into_value(ctx.clone()),
            socket,
            response_status_code: Some(status_code),
            response_status_message: status_message,
        })
    }

    /// Push a wire body chunk into `IncomingMessage`, emitting `'data'` if flowing or buffering otherwise.
    pub(crate) fn push_body_chunk(this: &Class<'js, Self>, ctx: &Ctx<'js>, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        enum Action {
            EmitData,
            EmitReadable,
            Ignore,
        }
        let action = {
            let mut m = this.borrow_mut();
            if m.destroyed || m.aborted {
                Action::Ignore
            } else {
                m.total_body_bytes = m.total_body_bytes.saturating_add(data.len());
                let flowing = !m.paused && (m.flowing == Some(true) || m.has_listener_str("data"));
                if flowing {
                    m.flowing = Some(true);
                    m.did_read = true;
                    Action::EmitData
                } else {
                    m.body.extend_from_slice(data);
                    if m.has_listener_str("readable") {
                        Action::EmitReadable
                    } else {
                        Action::Ignore
                    }
                }
            }
        };
        match action {
            Action::EmitData => {
                Self::emit_data(this, ctx, data.to_vec(), false);
            },
            Action::EmitReadable => {
                let _ = Self::emit_str(this.clone(), ctx, "readable", vec![], false);
            },
            Action::Ignore => {},
        }
    }

    /// Mark wire EOF on `IncomingMessage`, emitting `'end'` and `'close'` when drained or `'end'`-only.
    pub(crate) fn finish_body(this: &Class<'js, Self>, ctx: &Ctx<'js>) {
        let (emit_end, emit_readable) = {
            let mut m = this.borrow_mut();
            m.complete = true;
            let has_end_only = m.has_listener_str("end")
                && !m.has_listener_str("data")
                && !m.has_listener_str("readable");
            if m.end_emitted || m.destroyed || m.aborted {
                (false, false)
            } else if !m.paused && (m.body.is_empty() || has_end_only) {
                m.end_emitted = true;
                (true, false)
            } else {
                (false, m.has_listener_str("readable"))
            }
        };
        if emit_readable {
            let _ = Self::emit_str(this.clone(), ctx, "readable", vec![], false);
        }
        if emit_end {
            Self::emit_end_and_close(this, ctx);
        }
    }

    fn emit_data(this: &Class<'js, Self>, ctx: &Ctx<'js>, bytes: Vec<u8>, eof: bool) {
        let chunk = this.borrow_mut().decoder.read(ctx, bytes, eof, None);
        if let Ok(value) = chunk {
            if !value.is_null() {
                let _ = Self::emit_str(this.clone(), ctx, "data", vec![value], false);
            }
        }
    }

    fn emit_end_and_close(this: &Class<'js, Self>, ctx: &Ctx<'js>) {
        if this.borrow().decoder.has_pending() {
            if this.borrow().has_listener_str("readable") && !this.borrow().has_listener_str("data")
            {
                let _ = Self::emit_str(this.clone(), ctx, "readable", vec![], false);
            } else {
                Self::emit_data(this, ctx, Vec::new(), true);
            }
        }
        let _ = Self::emit_str(this.clone(), ctx, "end", vec![], false);
        let should_close = {
            let mut m = this.borrow_mut();
            if m.closed {
                false
            } else {
                m.closed = true;
                m.destroyed = true;
                true
            }
        };
        if should_close {
            let _ = Self::emit_str(this.clone(), ctx, "close", vec![], false);
        }
    }

    fn drain_for_js(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<()> {
        loop {
            let chunk_opt = {
                let mut m = this.borrow_mut();
                if m.destroyed || m.paused {
                    return Ok(());
                }
                let can_flow = m.flowing == Some(true) || m.has_listener_str("data");
                if can_flow && (!m.body.is_empty() || m.decoder.buffered_units() > 0) {
                    m.did_read = true;
                    m.flow_changed.notify_one();
                    Some(std::mem::take(&mut m.body))
                } else {
                    None
                }
            };
            if let Some(bytes) = chunk_opt {
                Self::emit_data(&this, &ctx, bytes, false);
                continue;
            }
            let should_end = {
                let mut m = this.borrow_mut();
                if !m.destroyed && !m.paused && m.complete && m.body.is_empty() && !m.end_emitted {
                    m.end_emitted = true;
                    true
                } else {
                    false
                }
            };
            if should_end {
                Self::emit_end_and_close(&this.0, &ctx);
            }
            return Ok(());
        }
    }

    fn set_flowing_for_js(this: This<Class<'js, Self>>, flowing: Option<bool>) {
        let mut m = this.borrow_mut();
        if flowing == Some(true) && !m.paused {
            m.flowing = Some(true);
        } else if let Some(val) = flowing {
            m.flowing = Some(val);
        }
    }

    fn get_readable_flags(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let m = this.borrow();
        let arr = Array::new(ctx.clone())?;
        arr.set(0, m.complete)?;
        arr.set(1, m.end_emitted)?;
        arr.set(2, m.paused)?;
        let flowing: Value<'js> = match m.flowing {
            None => Null.into_value(ctx.clone()),
            Some(b) => b.into_js(&ctx)?,
        };
        arr.set(3, flowing)?;
        arr.set(4, m.destroyed)?;
        arr.set(5, m.closed)?;
        arr.set(6, m.did_read)?;
        arr.set(7, (m.body.len() + m.decoder.buffered_units()) as f64)?;
        arr.set(8, m.errored.clone())?;
        arr.into_js(&ctx)
    }

    /// Initialize `IncomingMessage.prototype` with `EventEmitter` + Node `Readable` stream semantics.
    pub(crate) fn init_prototype(ctx: &Ctx<'js>) -> Result<()> {
        let proto = Class::<Self>::prototype(ctx)?
            .ok_or_else(|| Exception::throw_type(ctx, "IncomingMessage prototype missing"))?;
        if proto
            .get::<_, Option<bool>>("__lexeReadableHooked")?
            .unwrap_or(false)
        {
            return Ok(());
        }
        Self::add_event_emitter_prototype(ctx)?;
        let state_fn = Function::new(ctx.clone(), Self::get_readable_flags)?;
        let drain_fn = Function::new(ctx.clone(), Self::drain_for_js)?;
        let flowing_fn = Function::new(ctx.clone(), Self::set_flowing_for_js)?;
        let install: Function = ctx.eval(
            r#"(function (proto, stateFn, drainFn, flowingFn) {
  if (proto.__lexeReadableHooked) return;
  Object.defineProperty(proto, "__lexeReadableHooked", { value: true });

  if (typeof require === "function") {
    try {
      const { Readable } = require("node:stream");
      if (Readable && Readable.prototype && Object.getPrototypeOf(proto) !== Readable.prototype) {
        Object.setPrototypeOf(proto, Readable.prototype);
      }
    } catch {}
  }

  const kPipes = Symbol("lexe.http.incoming.pipes");
  function makeState(stream) {
    const s = stateFn.call(stream);
    const len = s[7];
    return {
      objectMode: false,
      highWaterMark: 16384,
      buffer: { length: len > 0 ? 1 : 0 },
      length: len,
      pipes: stream[kPipes] ? stream[kPipes].map((p) => p.dest) : [],
      flowing: s[3],
      ended: s[0],
      endEmitted: s[1],
      reading: false,
      constructed: true,
      sync: false,
      needReadable: false,
      emittedReadable: false,
      readableListening: typeof stream.listenerCount === "function" ? stream.listenerCount("readable") > 0 : false,
      resumeScheduled: false,
      errorEmitted: s[8] !== null && s[8] !== undefined,
      emitClose: true,
      autoDestroy: true,
      destroyed: s[4],
      errored: s[8],
      closed: s[5],
      closeEmitted: s[5],
    };
  }

  Object.defineProperties(proto, {
    readable: { get() { const s = stateFn.call(this); return !s[1] && !s[4] && !s[5]; }, enumerable: true, configurable: true },
    readableEnded: { get() { return stateFn.call(this)[1]; }, enumerable: true, configurable: true },
    readableFlowing: { get() { return stateFn.call(this)[3]; }, enumerable: true, configurable: true },
    destroyed: { get() { return stateFn.call(this)[4]; }, enumerable: true, configurable: true },
    closed: { get() { return stateFn.call(this)[5]; }, enumerable: true, configurable: true },
    readableDidRead: { get() { return stateFn.call(this)[6]; }, enumerable: true, configurable: true },
    readableAborted: { get() { const s = stateFn.call(this); return Boolean(this.aborted || (s[4] && !s[1])); }, enumerable: true, configurable: true },
    readableObjectMode: { value: false, enumerable: true, configurable: true },
    readableHighWaterMark: { value: 16384, enumerable: true, configurable: true },
    errored: { get() { return stateFn.call(this)[8]; }, enumerable: true, configurable: true },
    readableErrored: { get() { return stateFn.call(this)[8]; }, enumerable: true, configurable: true },
    _readableState: { get() { return makeState(this); }, configurable: true },
  });

  const origRead = proto.read;
  if (typeof origRead === "function") {
    proto.read = function (size) {
      const out = origRead.call(this, size);
      const s = stateFn.call(this);
      if (s[0] && s[7] === 0 && !s[1] && !s[2] && !s[4]) {
        queueMicrotask(() => {
          try { drainFn.call(this); } catch {}
        });
      }
      return out;
    };
  }

  proto.pipe = function (dest, options) {
    const src = this;
    if (!dest || typeof dest.write !== "function") {
      throw new TypeError("dest must be a writable stream");
    }
    const endDest = !options || options.end !== false;
    let list = src[kPipes];
    if (!list) {
      list = [];
      src[kPipes] = list;
    }

    let cleaned = false;
    const cleanup = () => {
      if (cleaned) return;
      cleaned = true;
      src.off("data", onData);
      src.off("end", onEnd);
      src.off("close", onClose);
      if (typeof dest.off === "function") {
        dest.off("drain", onDrain);
        dest.off("close", onDestClose);
        dest.off("finish", onDestClose);
      }
      const arr = src[kPipes];
      if (arr) {
        const idx = arr.indexOf(pipe);
        if (idx !== -1) arr.splice(idx, 1);
      }
    };

    const pipe = { dest, cleanup, waiting: false };
    const onDrain = () => {
      if (!pipe.waiting) return;
      pipe.waiting = false;
      if (!list.some((p) => p.waiting)) src.resume();
    };

    const onDestClose = () => {
      cleanup();
      // A closed destination cannot emit the drain we were waiting for.
      onDrain();
    };

    const onData = (chunk) => {
      const ok = dest.write(chunk);
      if (ok === false && !cleaned) {
        // A proxy can receive headers after its downstream has disconnected.
        // In that case write() rejects the chunk, it is not backpressure.
        if (dest.destroyed || dest.writableFinished) {
          cleanup();
          return;
        }
        pipe.waiting = true;
        src.pause();
      }
    };

    const onEnd = () => {
      cleanup();
      if (endDest && typeof dest.end === "function") {
        dest.end();
      }
    };

    const onClose = () => {
      cleanup();
    };

    list.push(pipe);
    if (typeof dest.on === "function") {
      dest.on("drain", onDrain);
      dest.once("close", onDestClose);
      dest.once("finish", onDestClose);
    }
    if (typeof dest.emit === "function") {
      dest.emit("pipe", src);
    }
    src.on("data", onData);
    src.once("end", onEnd);
    src.once("close", onClose);
    if (src.readableEnded) {
      queueMicrotask(onEnd);
    }
    return dest;
  };

  proto.unpipe = function (dest) {
    const arr = this[kPipes];
    if (!arr || arr.length === 0) return this;
    if (dest === undefined) {
      for (const item of arr.slice()) {
        item.cleanup();
        if (typeof item.dest.emit === "function") {
          item.dest.emit("unpipe", this);
        }
      }
      return this;
    }
    for (let i = arr.length - 1; i >= 0; i--) {
      if (arr[i].dest === dest) {
        const item = arr[i];
        item.cleanup();
        if (typeof dest.emit === "function") {
          dest.emit("unpipe", this);
        }
      }
    }
    return this;
  };

  const origResume = proto.resume;
  if (typeof origResume === "function") {
    proto.resume = function () {
      const ret = origResume.call(this);
      queueMicrotask(() => {
        try { drainFn.call(this); } catch {}
      });
      return ret;
    };
  }

  for (const m of ["on", "once", "addListener", "prependListener", "prependOnceListener"]) {
    const orig = proto[m];
    if (typeof orig !== "function") continue;
    proto[m] = function (ev, listener) {
      if (ev === "data" && typeof listener === "function") {
        flowingFn.call(this, true);
        const ret = orig.call(this, ev, listener);
        queueMicrotask(() => {
          try {
            if (!this.isPaused()) drainFn.call(this);
          } catch {}
        });
        return ret;
      }
      if (ev === "readable" && typeof listener === "function") {
        const ret = orig.call(this, ev, listener);
        const s = stateFn.call(this);
        if ((s[7] > 0 || s[0]) && !s[1] && !s[4]) {
          queueMicrotask(() => {
            try {
              const cur = stateFn.call(this);
              if (!cur[1] && !cur[4] && this.listenerCount("readable") > 0) {
                this.emit("readable");
              }
            } catch {}
          });
        }
        return ret;
      }
      return orig.call(this, ev, listener);
    };
  }

  proto[Symbol.asyncIterator] = async function* () {
    const queue = [];
    let ended = Boolean(this.readableEnded);
    let err = this.errored ?? null;
    let notify = null;
    const wake = () => {
      if (notify) {
        const fn = notify;
        notify = null;
        fn();
      }
    };
    const onData = (chunk) => { this.pause(); queue.push(chunk); wake(); };
    const onEnd = () => { ended = true; wake(); };
    const onClose = () => { ended = true; wake(); };
    const onError = (e) => { err = e; ended = true; wake(); };
    this.on("data", onData);
    this.once("end", onEnd);
    this.once("close", onClose);
    this.once("error", onError);
    try {
      while (true) {
        while (queue.length > 0) {
          yield queue.shift();
          this.resume();
        }
        if (err !== null && err !== undefined) throw err;
        if (ended) return;
        await new Promise((resolve) => { notify = resolve; });
      }
    } finally {
      this.off("data", onData);
      this.off("end", onEnd);
      this.off("close", onClose);
      this.off("error", onError);
      if (!ended && !this.destroyed) this.destroy();
    }
  };
})"#,
        )?;
        install.call::<_, ()>((proto, state_fn, drain_fn, flowing_fn))?;
        Ok(())
    }

    pub(crate) fn client_can_read(&self) -> bool {
        !self.paused && self.body.len() < 16 * 1024
    }

    pub(crate) fn discard_unread(&mut self) {
        // Without a response handler nobody can call resume(). Likewise an
        // end-only consumer doesn't need a copy of the entire body.
        self.flowing = Some(true);
    }

    pub(crate) fn is_paused(&self) -> bool {
        self.paused
    }

    pub(crate) fn is_destroyed(&self) -> bool {
        self.destroyed
    }

    pub(crate) fn body_len(&self) -> usize {
        self.total_body_bytes
    }

    pub(crate) fn push_trailer(&mut self, name: &str, value: String) {
        self.trailers_distinct = None;
        self.raw_trailers.push(name.to_string());
        self.raw_trailers.push(value.clone());
        let _ = self.trailers.set(name, value);
    }
}

#[rquickjs::class]
pub struct OutgoingMessage<'js> {
    emitter: EventEmitter<'js>,
    headers: HeaderStore,
    headers_sent: bool,
    writable_finished: bool,
    destroyed: bool,
    strict_content_length: bool,
    written_body_bytes: usize,
    trailers: Option<HeaderMap>,
    socket: Value<'js>,
}

unsafe impl<'js> JsLifetime<'js> for OutgoingMessage<'js> {
    type Changed<'to> = OutgoingMessage<'to>;
}

impl<'js> Trace<'js> for OutgoingMessage<'js> {
    fn trace<'a>(&self, t: Tracer<'a, 'js>) {
        self.emitter.trace(t);
        self.socket.trace(t);
    }
}

impl<'js> Emitter<'js> for OutgoingMessage<'js> {
    fn get_event_list(&self) -> Arc<std::sync::RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> OutgoingMessage<'js> {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'js>) -> Self {
        Self {
            emitter: EventEmitter::new(),
            headers: HeaderStore::default(),
            headers_sent: false,
            writable_finished: false,
            destroyed: false,
            strict_content_length: false,
            written_body_bytes: 0,
            trailers: None,
            socket: Value::new_null(ctx),
        }
    }

    #[qjs(get, enumerable)]
    fn headers_sent(&self) -> bool {
        self.headers_sent
    }

    #[qjs(get, rename = "_header")]
    fn header_flag(&self) -> Option<bool> {
        self.headers_sent.then_some(true)
    }

    #[qjs(rename = "_implicitHeader")]
    fn implicit_header(&mut self) {
        self.headers_sent = true;
    }

    #[qjs(get, enumerable)]
    fn strict_content_length(&self) -> bool {
        self.strict_content_length
    }

    #[qjs(set, rename = "strictContentLength")]
    fn set_strict_content_length(&mut self, value: bool) {
        self.strict_content_length = value;
    }

    #[qjs(get, enumerable)]
    fn writable_finished(&self) -> bool {
        self.writable_finished
    }

    #[qjs(get, enumerable)]
    fn writable_ended(&self) -> bool {
        self.writable_finished
    }

    #[qjs(get, enumerable)]
    fn finished(&self) -> bool {
        self.writable_finished
    }

    #[qjs(get, enumerable)]
    fn destroyed(&self) -> bool {
        self.destroyed
    }

    #[qjs(get, enumerable)]
    fn socket(&self) -> Value<'js> {
        self.socket.clone()
    }

    #[qjs(get, enumerable)]
    fn connection(&self) -> Value<'js> {
        self.socket.clone()
    }

    pub fn set_header(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        name: String,
        value: Value<'js>,
    ) -> Result<Class<'js, Self>> {
        if this.borrow().headers_sent {
            return Err(throw_headers_sent(&ctx, "set"));
        }
        validate_header_name_str(&ctx, &name)?;
        let (values, is_array) = header_value_to_list_with_kind(&ctx, &name, value)?;
        this.borrow_mut().headers.set(&name, values, is_array);
        Ok(this.0)
    }

    pub fn append_header(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        name: String,
        value: Value<'js>,
    ) -> Result<Class<'js, Self>> {
        if this.borrow().headers_sent {
            return Err(throw_headers_sent(&ctx, "append"));
        }
        validate_header_name_str(&ctx, &name)?;
        let (values, is_array) = header_value_to_list_with_kind(&ctx, &name, value)?;
        this.borrow_mut().headers.append(&name, values, is_array);
        Ok(this.0)
    }

    pub fn get_header(&self, ctx: Ctx<'js>, name: String) -> Result<Value<'js>> {
        self.headers.get_js(&ctx, &name)
    }

    pub fn has_header(&self, name: String) -> bool {
        self.headers.has(&name)
    }

    pub fn get_header_names(&self) -> Vec<String> {
        self.headers.get_header_names()
    }

    pub fn get_raw_header_names(&self) -> Vec<String> {
        self.headers.get_raw_header_names()
    }

    pub fn get_headers(&self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        self.headers.get_headers_object(&ctx)
    }

    pub fn set_headers(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        headers: Value<'js>,
    ) -> Result<Class<'js, Self>> {
        if this.borrow().headers_sent {
            return Err(throw_headers_sent(&ctx, "set"));
        }
        this.borrow_mut().headers.set_from_js(&ctx, headers)?;
        Ok(this.0)
    }

    pub fn remove_header(&mut self, ctx: Ctx<'js>, name: String) -> Result<()> {
        if self.headers_sent {
            return Err(throw_headers_sent(&ctx, "remove"));
        }
        self.headers.remove(&name);
        Ok(())
    }

    pub fn flush_headers(&mut self) {
        self.headers_sent = true;
    }

    pub fn add_trailers(&mut self, trailers: Object<'js>) -> Result<()> {
        let map = parse_trailers_object(trailers)?;
        self.trailers = Some(map);
        Ok(())
    }

    pub fn write(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<bool> {
        let (bytes, cb) = parse_write_or_end_args(&ctx, &args.0, false)?;
        let ended = this.borrow().writable_finished;
        if ended || this.borrow().destroyed {
            return reject_write(&ctx, &this, cb, ended);
        }
        let bytes = bytes.unwrap_or_default();
        let mut msg = this.borrow_mut();
        if msg.strict_content_length {
            if let Some(expected) = msg.headers.get_content_length() {
                let next = msg.written_body_bytes.saturating_add(bytes.len());
                if next > expected {
                    return Err(throw_content_length_mismatch(&ctx, next, expected));
                }
            }
        }
        msg.headers_sent = true;
        msg.written_body_bytes = msg.written_body_bytes.saturating_add(bytes.len());
        drop(msg);
        if let Some(cb) = cb {
            let _ = cb.defer::<()>(());
        }
        Ok(true)
    }

    pub fn end(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let (bytes, cb) = parse_write_or_end_args(&ctx, &args.0, true)?;
        let add_len = bytes.as_ref().map(|b| b.len()).unwrap_or(0);
        {
            let mut msg = this.borrow_mut();
            if msg.writable_finished || msg.destroyed {
                drop(msg);
                if let Some(cb) = cb {
                    let _ = cb.defer::<()>(());
                }
                return Ok(this.0);
            }
            if msg.strict_content_length {
                if let Some(expected) = msg.headers.get_content_length() {
                    let total = msg.written_body_bytes.saturating_add(add_len);
                    if total != expected {
                        return Err(throw_content_length_mismatch(&ctx, total, expected));
                    }
                }
            }
            msg.headers_sent = true;
            msg.written_body_bytes = msg.written_body_bytes.saturating_add(add_len);
            msg.writable_finished = true;
        }
        let _ = OutgoingMessage::emit_str(this.0.clone(), &ctx, "finish", vec![], false);
        if let Some(cb) = cb {
            cb.call::<_, ()>(())?;
        }
        Ok(this.0)
    }

    pub fn set_timeout(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        _msecs: Opt<Value<'js>>,
        cb: Opt<Function<'js>>,
    ) -> Result<Class<'js, Self>> {
        if let Some(cb) = cb.0 {
            Self::add_event_listener_str(this.0.clone(), &ctx, "timeout", cb, true, false)?;
        }
        Ok(this.0)
    }

    pub fn destroy(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        _err: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let already = {
            let mut msg = this.borrow_mut();
            if msg.destroyed {
                true
            } else {
                msg.destroyed = true;
                false
            }
        };
        if !already {
            let _ = OutgoingMessage::emit_str(this.0.clone(), &ctx, "close", vec![], false);
        }
        Ok(this.0)
    }
}

fn parse_trailers_object<'js>(trailers: Object<'js>) -> Result<HeaderMap> {
    let mut result = HeaderMap::new();
    for name in trailers.keys::<String>() {
        let name = name?;
        let value = trailers.get::<_, String>(&name)?;
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
            rquickjs::Error::new_from_js_message(
                "header name",
                "HeaderName",
                "Invalid trailer name",
            )
        })?;
        let value = HeaderValue::from_str(&value).map_err(|_| {
            rquickjs::Error::new_from_js_message(
                "header value",
                "HeaderValue",
                "Invalid trailer value",
            )
        })?;
        result.append(name, value);
    }
    Ok(result)
}

#[rquickjs::class]
pub struct ServerResponse<'js> {
    emitter: EventEmitter<'js>,
    status_code: u16,
    status_message: Option<String>,
    headers: HeaderStore,
    headers_sent: bool,
    /// Mirrors Node `res.writableFinished` — true after `end()` completes.
    writable_finished: bool,
    /// Mirrors Node `res.destroyed`.
    destroyed: bool,
    /// Node OutgoingMessage internal: truthy once headers have been written.
    /// Compression middleware checks `if (!this._header) this._implicitHeader()`.
    header_sent_flag: bool,
    strict_content_length: bool,
    written_body_bytes: usize,
    high_water_mark: usize,
    need_drain: bool,
    write_callbacks: Vec<Function<'js>>,
    consumed: Option<watch::Receiver<usize>>,
    writer: Option<mpsc::WeakUnboundedSender<WriteCmd>>,
    sink: Option<ResponseSink>,
    body_tx: Option<mpsc::UnboundedSender<ResponseFrame>>,
    write_tx: Option<mpsc::UnboundedSender<WriteCmd>>,
    trailers: Option<HeaderMap>,
    continue_requested: bool,
    /// True when the request was a HEAD: Node never sends a body for it, and
    /// must not advertise a `Content-Length` for one either.
    is_head: bool,
    /// True once `write()` has queued body bytes. After that the framing is
    /// already committed (chunked), so `end()` must not add `Content-Length`.
    body_started: bool,
    req_value: Value<'js>,
    socket_value: Value<'js>,
    diag_server: Option<Value<'js>>,
    track_finish_diag: bool,
    perf_start_ms: Option<f64>,
}

unsafe impl<'js> JsLifetime<'js> for ServerResponse<'js> {
    type Changed<'to> = ServerResponse<'to>;
}

impl<'js> Trace<'js> for ServerResponse<'js> {
    fn trace<'a>(&self, t: Tracer<'a, 'js>) {
        self.emitter.trace(t);
        self.req_value.trace(t);
        self.socket_value.trace(t);
        self.write_callbacks.trace(t);
        if let Some(server) = &self.diag_server {
            server.trace(t);
        }
    }
}

impl<'js> Emitter<'js> for ServerResponse<'js> {
    fn get_event_list(&self) -> Arc<std::sync::RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }
}

impl<'js> ServerResponse<'js> {
    pub(crate) fn new_internal(
        sink: ResponseSink,
        write_tx: Option<mpsc::UnboundedSender<WriteCmd>>,
        is_head: bool,
        req_value: Value<'js>,
        socket_value: Value<'js>,
        diag_server: Option<Value<'js>>,
        track_finish_diag: bool,
    ) -> Self {
        Self {
            emitter: EventEmitter::new(),
            status_code: StatusCode::OK.as_u16(),
            status_message: None,
            headers: HeaderStore::default(),
            headers_sent: false,
            writable_finished: false,
            destroyed: false,
            header_sent_flag: false,
            strict_content_length: false,
            written_body_bytes: 0,
            high_water_mark: DEFAULT_HIGH_WATER_MARK,
            need_drain: false,
            write_callbacks: Vec::new(),
            consumed: None,
            writer: write_tx.as_ref().map(|tx| tx.downgrade()),
            sink: Some(sink),
            body_tx: None,
            write_tx,
            trailers: None,
            continue_requested: false,
            is_head,
            body_started: false,
            req_value,
            socket_value,
            diag_server,
            track_finish_diag,
            perf_start_ms: None,
        }
    }

    pub(crate) fn set_perf_start_ms(&mut self, start_ms: Option<f64>) {
        self.perf_start_ms = start_ms;
    }

    pub(crate) fn set_high_water_mark(&mut self, n: usize) {
        self.high_water_mark = n;
    }

    // Hyper and the lenient parser both pull body frames before the writer
    // flushes them. Wait for both stages, including writes made after false.
    // A disconnected peer drops the receiver or the flush acknowledgement.
    fn wait_for_writes(this: Class<'js, Self>, ctx: Ctx<'js>) -> Result<()> {
        let (Some(mut consumed), writer) = ({
            let res = this.borrow();
            (res.consumed.clone(), res.writer.clone())
        }) else {
            return Ok(());
        };
        let write = HttpContext::new(&ctx, this.clone().into_inner(), "WRITEWRAP")?;
        ctx.clone().spawn_exit_simple(async move {
            loop {
                let target = {
                    let res = this.borrow();
                    if res.is_terminal() {
                        return Ok(());
                    }
                    res.written_body_bytes
                };
                if consumed.wait_for(|n| *n >= target).await.is_err() {
                    return Ok(());
                }
                if let Some(writer) = &writer {
                    let (tx, rx) = oneshot::channel();
                    let Some(sender) = writer.upgrade() else {
                        return Ok(());
                    };
                    if sender.send(WriteCmd::Flush(tx)).is_err() || !matches!(rx.await, Ok(Ok(())))
                    {
                        return Ok(());
                    }
                }
                let (drain, callbacks) = {
                    let mut res = this.borrow_mut();
                    if res.is_terminal() {
                        return Ok(());
                    }
                    if target != res.written_body_bytes {
                        continue;
                    }
                    (
                        std::mem::take(&mut res.need_drain),
                        std::mem::take(&mut res.write_callbacks),
                    )
                };
                let _scope = write.enter()?;
                if drain {
                    Self::emit_str(this, &ctx, "drain", vec![], false)?;
                }
                for cb in callbacks {
                    cb.call::<_, ()>(())?;
                }
                return Ok(());
            }
        });
        Ok(())
    }

    fn is_terminal(&self) -> bool {
        self.writable_finished || self.destroyed
    }

    pub(crate) fn is_bodyless(&self) -> bool {
        self.is_head
            || matches!(self.status_code, 204 | 304)
            || (100..200).contains(&self.status_code)
    }

    pub(crate) fn set_default_header(&mut self, name: &str, value: String) {
        if !self.headers.has(name) {
            self.headers.set(name, vec![value], false);
        }
    }

    pub(crate) fn has_continue_requested(&self) -> bool {
        self.continue_requested
    }

    pub(crate) fn is_headers_sent(&self) -> bool {
        self.headers_sent
    }

    fn start(&mut self) {
        if let Some(sink) = self.sink.take() {
            let (body_tx, body_rx) = mpsc::unbounded_channel();
            let progress = (!self.is_terminal() && !self.is_bodyless()).then(|| {
                let (tx, rx) = watch::channel(0);
                self.consumed = Some(rx);
                tx
            });
            let body_rx = UnboundedReceiverStream::new(body_rx).map(move |frame| {
                if let (Some(progress), ResponseFrame::Data(bytes)) = (&progress, &frame) {
                    progress.send_modify(|n| *n += bytes.len());
                }
                frame
            });
            match sink {
                ResponseSink::Hyper(tx) => {
                    let mut builder = HyperResponse::builder().status(self.status_code);
                    if let Some(message) = &self.status_message {
                        if let Ok(message) = hyper::ext::ReasonPhrase::try_from(message.clone()) {
                            builder = builder.extension(message);
                        }
                    }
                    for (name, value) in self.headers.iter_pairs() {
                        builder = builder.header(name, value);
                    }
                    let body = StreamBody::new(body_rx.map(|frame| {
                        Ok::<_, Infallible>(match frame {
                            ResponseFrame::Data(bytes) => Frame::data(bytes),
                            ResponseFrame::Trailers(trailers) => Frame::trailers(trailers),
                        })
                    }))
                    .boxed();
                    let response = builder
                        .body(body)
                        .unwrap_or_else(|_| HyperResponse::new(Full::new(Bytes::new()).boxed()));
                    let _ = tx.send(response);
                },
                ResponseSink::Raw(tx) => {
                    let _ = tx.send(RawResponseHead {
                        status_code: self.status_code,
                        status_message: self.status_message.clone(),
                        headers: self.headers.clone(),
                        body_rx: Box::pin(body_rx),
                        is_head: self.is_head,
                    });
                },
            }
            self.body_tx = Some(body_tx);
            self.write_tx.take();
            self.headers_sent = true;
            self.header_sent_flag = true;
        } else {
            self.write_tx.take();
            self.headers_sent = true;
            self.header_sent_flag = true;
        }
    }

    fn finish(&mut self) {
        if let (Some(tx), Some(trailers)) = (&self.body_tx, self.trailers.take()) {
            let _ = tx.send(ResponseFrame::Trailers(trailers));
        }
        self.body_tx.take();
        self.write_tx.take();
    }

    fn notify_finished(
        this: Class<'js, Self>,
        ctx: Ctx<'js>,
        cb: Option<Function<'js>>,
    ) -> Result<()> {
        let (
            diag_request,
            diag_socket,
            diag_server,
            track_finish,
            perf_start_ms,
            perf_req_val,
            perf_status_code,
            perf_status_msg,
            perf_res_headers,
        ) = {
            let mut res = this.borrow_mut();
            if res.destroyed {
                return Ok(());
            }
            let perf_start_ms = res.perf_start_ms.take();
            let perf_res_headers = if perf_start_ms.is_some() {
                res.headers.get_headers_object(&ctx).ok()
            } else {
                None
            };
            (
                res.track_finish_diag.then(|| res.req_value.clone()),
                res.track_finish_diag.then(|| res.socket_value.clone()),
                res.diag_server.take(),
                res.track_finish_diag,
                perf_start_ms,
                perf_start_ms.map(|_| res.req_value.clone()),
                res.status_code,
                res.status_message.clone(),
                perf_res_headers,
            )
        };
        // If end() overtook a pending drain, it owns those write callbacks.
        let callbacks = std::mem::take(&mut this.borrow_mut().write_callbacks);
        for callback in callbacks {
            callback.call::<_, ()>(())?;
        }
        // Node emits `finish` after the response has been fully handed off.
        // Next's pipe-readable waits on this event before completing pipeTo.
        let _ = ServerResponse::emit_str(this.clone(), &ctx, "finish", vec![], false);
        if let Some(cb) = cb {
            cb.call::<_, ()>(())?;
        }
        if track_finish {
            let _ = lexe_utils::diagnostics::publish(&ctx, "http.server.response.finish", |ctx| {
                let msg = Object::new(ctx.clone())?;
                if let Some(req) = diag_request {
                    msg.set("request", req)?;
                }
                msg.set("response", this.clone().into_value())?;
                if let Some(sock) = diag_socket {
                    msg.set("socket", sock)?;
                }
                if let Some(srv) = diag_server {
                    msg.set("server", srv)?;
                }
                Ok(msg)
            });
        }
        if let Some(start_ms) = perf_start_ms {
            let dur = (time::monotonic_elapsed_ms() - start_ms).max(0.0);
            perf::emit_node_entry(
                &ctx,
                PerfEntryKind::Http,
                "HttpRequest",
                start_ms,
                dur,
                |ctx| {
                    let detail = Object::new(ctx.clone())?;
                    let req_obj = Object::new(ctx.clone())?;
                    if let Some(req_o) = perf_req_val.as_ref().and_then(|v| v.as_object()) {
                        if let Ok(m) = req_o.get::<_, Value>("method") {
                            req_obj.set("method", m)?;
                        }
                        if let Ok(u) = req_o.get::<_, Value>("url") {
                            req_obj.set("url", u)?;
                        }
                        if let Ok(h) = req_o.get::<_, Value>("headers") {
                            req_obj.set("headers", h)?;
                        }
                    }
                    let res_obj = Object::new(ctx.clone())?;
                    res_obj.set("statusCode", perf_status_code)?;
                    let status_msg = perf_status_msg.unwrap_or_else(|| {
                        StatusCode::from_u16(perf_status_code)
                            .ok()
                            .and_then(|s| s.canonical_reason())
                            .unwrap_or("")
                            .to_string()
                    });
                    res_obj.set("statusMessage", status_msg)?;
                    if let Some(h) = perf_res_headers {
                        res_obj.set("headers", h)?;
                    } else {
                        res_obj.set("headers", Object::new(ctx.clone())?)?;
                    }
                    detail.set("req", req_obj)?;
                    detail.set("res", res_obj)?;
                    Ok(detail.into_value())
                },
            );
        }
        let _ = ServerResponse::emit_str(this.clone(), &ctx, "close", vec![], false);
        Ok(())
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> ServerResponse<'js> {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'js>, req: Opt<Value<'js>>) -> Result<Self> {
        let req_val = req.0.unwrap_or_else(|| Value::new_undefined(ctx.clone()));
        let is_head = req_val
            .as_object()
            .and_then(|o| o.get_optional::<_, String>("method").ok().flatten())
            .is_some_and(|m| m.eq_ignore_ascii_case("HEAD"));
        let socket_value = req_val
            .as_object()
            .and_then(|o| o.get_optional::<_, Value>("socket").ok().flatten())
            .unwrap_or_else(|| Value::new_null(ctx.clone()));
        Ok(Self {
            emitter: EventEmitter::new(),
            status_code: StatusCode::OK.as_u16(),
            status_message: None,
            headers: HeaderStore::default(),
            headers_sent: false,
            writable_finished: false,
            destroyed: false,
            header_sent_flag: false,
            strict_content_length: false,
            written_body_bytes: 0,
            high_water_mark: DEFAULT_HIGH_WATER_MARK,
            need_drain: false,
            write_callbacks: Vec::new(),
            consumed: None,
            writer: None,
            sink: None,
            body_tx: None,
            write_tx: None,
            trailers: None,
            continue_requested: false,
            is_head,
            body_started: false,
            req_value: req_val,
            socket_value,
            diag_server: None,
            track_finish_diag: false,
            perf_start_ms: None,
        })
    }

    #[qjs(get, enumerable)]
    fn status_code(&self) -> u16 {
        self.status_code
    }
    #[qjs(set, rename = "statusCode")]
    fn set_status_code(&mut self, value: u16) {
        if !self.headers_sent {
            self.status_code = value;
        }
    }
    #[qjs(get, enumerable)]
    fn headers_sent(&self) -> bool {
        self.headers_sent
    }
    /// Node OutgoingMessage internal flag (used by `compression` and similar).
    #[qjs(get, rename = "_header")]
    fn header_flag(&self) -> Option<bool> {
        if self.header_sent_flag {
            Some(true)
        } else {
            None
        }
    }
    /// Node OutgoingMessage internal — send headers if not already sent.
    #[qjs(rename = "_implicitHeader")]
    pub fn implicit_header(this: This<Class<'js, Self>>) {
        let mut res = this.borrow_mut();
        if !res.headers_sent {
            res.start();
        }
    }
    #[qjs(get, enumerable)]
    fn status_message(&self) -> String {
        self.status_message.clone().unwrap_or_else(|| {
            StatusCode::from_u16(self.status_code)
                .ok()
                .and_then(|status| status.canonical_reason().map(str::to_owned))
                .unwrap_or_default()
        })
    }
    #[qjs(set, rename = "statusMessage")]
    fn set_status_message(&mut self, value: String) {
        if !self.headers_sent {
            self.status_message = Some(value);
        }
    }
    #[qjs(get, enumerable)]
    fn strict_content_length(&self) -> bool {
        self.strict_content_length
    }
    #[qjs(set, rename = "strictContentLength")]
    fn set_strict_content_length(&mut self, value: bool) {
        self.strict_content_length = value;
    }
    #[qjs(get, enumerable)]
    fn req(&self) -> Value<'js> {
        self.req_value.clone()
    }
    #[qjs(get, enumerable)]
    fn socket(&self) -> Value<'js> {
        self.socket_value.clone()
    }
    #[qjs(get, enumerable)]
    fn connection(&self) -> Value<'js> {
        self.socket_value.clone()
    }

    pub fn assign_socket(&mut self, socket: Value<'js>) {
        self.socket_value = socket;
    }

    pub fn detach_socket(&mut self, ctx: Ctx<'js>, _socket: Opt<Value<'js>>) {
        self.socket_value = Value::new_null(ctx);
    }

    /// Node `res.setHeader(name, value)` accepts string, number, or string[].
    pub fn set_header(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        name: String,
        value: Value<'js>,
    ) -> Result<Class<'js, Self>> {
        if this.borrow().headers_sent {
            return Err(throw_headers_sent(&ctx, "set"));
        }
        validate_header_name_str(&ctx, &name)?;
        let (values, is_array) = header_value_to_list_with_kind(&ctx, &name, value)?;
        this.borrow_mut().headers.set(&name, values, is_array);
        Ok(this.0)
    }

    /// Node `res.appendHeader(name, value)` — adds without replacing prior values.
    pub fn append_header(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        name: String,
        value: Value<'js>,
    ) -> Result<Class<'js, Self>> {
        if this.borrow().headers_sent {
            return Err(throw_headers_sent(&ctx, "append"));
        }
        validate_header_name_str(&ctx, &name)?;
        let (values, is_array) = header_value_to_list_with_kind(&ctx, &name, value)?;
        this.borrow_mut().headers.append(&name, values, is_array);
        Ok(this.0)
    }

    pub fn get_header(&self, ctx: Ctx<'js>, name: String) -> Result<Value<'js>> {
        self.headers.get_js(&ctx, &name)
    }

    pub fn has_header(&self, name: String) -> bool {
        self.headers.has(&name)
    }

    pub fn get_header_names(&self) -> Vec<String> {
        self.headers.get_header_names()
    }

    pub fn get_raw_header_names(&self) -> Vec<String> {
        self.headers.get_raw_header_names()
    }

    pub fn get_headers(&self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        self.headers.get_headers_object(&ctx)
    }

    pub fn set_headers(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        headers: Value<'js>,
    ) -> Result<Class<'js, Self>> {
        if this.borrow().headers_sent {
            return Err(throw_headers_sent(&ctx, "set"));
        }
        this.borrow_mut().headers.set_from_js(&ctx, headers)?;
        Ok(this.0)
    }

    pub fn remove_header(&mut self, ctx: Ctx<'js>, name: String) -> Result<()> {
        if self.headers_sent {
            return Err(throw_headers_sent(&ctx, "remove"));
        }
        self.headers.remove(&name);
        Ok(())
    }

    pub fn write(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<bool> {
        let (bytes, cb) = parse_write_or_end_args(&ctx, &args.0, false)?;
        let ended = this.borrow().writable_finished;
        if ended || this.borrow().destroyed {
            return reject_write(&ctx, &this, cb, ended);
        }
        let bytes = bytes.unwrap_or_default();
        let mut cb = cb;
        let mut watch_writes = false;
        let writable = {
            let mut res = this.borrow_mut();
            if res.strict_content_length && !res.is_bodyless() {
                if let Some(expected) = res.headers.get_content_length() {
                    let next = res.written_body_bytes.saturating_add(bytes.len());
                    if next > expected {
                        return Err(throw_content_length_mismatch(&ctx, next, expected));
                    }
                }
            }
            res.written_body_bytes = res.written_body_bytes.saturating_add(bytes.len());
            res.body_started = true;
            res.start();
            if res.is_bodyless() || bytes.is_empty() {
                true
            } else if res
                .body_tx
                .as_ref()
                .is_none_or(|tx| tx.send(ResponseFrame::Data(Bytes::from(bytes))).is_err())
            {
                false
            } else {
                let writable = res.writable_length() < res.high_water_mark;
                watch_writes = (cb.is_some() || !writable)
                    && !res.need_drain
                    && res.write_callbacks.is_empty();
                res.write_callbacks.extend(cb.take());
                res.need_drain |= !writable;
                writable
            }
        };
        if let Some(cb) = cb {
            next_tick(&ctx, cb.into_value(), ())?;
        }
        if watch_writes {
            Self::wait_for_writes(this.0, ctx)?;
        }
        Ok(writable)
    }

    #[qjs(get, enumerable)]
    fn writable_length(&self) -> usize {
        if self.destroyed || self.is_bodyless() {
            return 0;
        }
        self.consumed
            .as_ref()
            .map_or(0, |rx| self.written_body_bytes.saturating_sub(*rx.borrow()))
    }

    #[qjs(get, enumerable)]
    fn writable_need_drain(&self) -> bool {
        self.need_drain && !self.is_terminal()
    }

    #[qjs(get, enumerable)]
    fn writable_high_water_mark(&self) -> usize {
        self.high_water_mark
    }

    pub fn end(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let (raw_bytes, cb) = parse_write_or_end_args(&ctx, &args.0, true)?;
        let progress = {
            let mut res = this.borrow_mut();
            if res.is_terminal() {
                drop(res);
                if let Some(cb) = cb {
                    let _ = cb.defer::<()>(());
                }
                return Ok(this.0);
            }
            let bytes = raw_bytes.map(Bytes::from);
            let chunk_len = bytes.as_ref().map(|b| b.len()).unwrap_or(0);
            if res.strict_content_length && !res.is_bodyless() {
                if let Some(expected) = res.headers.get_content_length() {
                    let total = res.written_body_bytes.saturating_add(chunk_len);
                    if total != expected {
                        return Err(throw_content_length_mismatch(&ctx, total, expected));
                    }
                }
            }
            res.written_body_bytes = res.written_body_bytes.saturating_add(chunk_len);
            // Node decides the framing here: if headers are still unsent, nothing
            // has been written yet, and the body length is known, it emits an
            // exact `Content-Length` instead of degrading to chunked. A response
            // that already started streaming (`write()` called) or one that must
            // not carry a body (HEAD, 204, 304) keeps the existing behaviour.
            if !res.headers_sent
                && !res.body_started
                && !res.is_bodyless()
                && !res.headers.has("content-length")
            {
                let len = bytes.as_ref().map(|b| b.len()).unwrap_or(0);
                res.headers
                    .set("content-length", vec![len.to_string()], false);
            }
            res.writable_finished = true;
            res.start();
            if let Some(bytes) = bytes {
                if let Some(tx) = &res.body_tx {
                    let _ = tx.send(ResponseFrame::Data(bytes));
                }
            }
            res.finish();
            res.consumed.take().map(|rx| (rx, res.written_body_bytes))
        };
        // Keep finish and the end callback in the same job, behind every
        // write callback. Streaming responses must first hand off their data.
        let response = this.0.clone();
        if let Some((mut rx, target)) = progress {
            let write = HttpContext::new(&ctx, response.clone().into_inner(), "WRITEWRAP")?;
            ctx.clone().spawn_exit_simple(async move {
                let handed_off = rx.wait_for(|n| *n >= target).await.is_ok();
                let _scope = write.enter()?;
                if handed_off {
                    Self::notify_finished(response, ctx, cb)?;
                } else {
                    // end() already marked this response finished. The connection
                    // cleanup no longer owns it if the body was dropped in flight.
                    Self::destroy(This(response), ctx, Opt(None))?;
                }
                Ok(())
            });
        } else {
            let finish = Function::new(ctx.clone(), Self::notify_finished)?;
            next_tick(&ctx, finish.into_value(), (response, cb))?;
        }
        Ok(this.0)
    }

    #[qjs(get, enumerable)]
    fn writable_finished(&self) -> bool {
        self.writable_finished
    }
    #[qjs(get, enumerable)]
    fn destroyed(&self) -> bool {
        self.destroyed
    }
    #[qjs(get, enumerable)]
    fn writable_ended(&self) -> bool {
        self.writable_finished
    }
    #[qjs(get, enumerable)]
    fn finished(&self) -> bool {
        self.writable_finished
    }

    pub fn set_timeout(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        _msecs: Opt<Value<'js>>,
        callback: Opt<Function<'js>>,
    ) -> Result<Class<'js, Self>> {
        if let Some(cb) = callback.0 {
            Self::add_event_listener_str(this.0.clone(), &ctx, "timeout", cb, true, false)?;
        }
        Ok(this.0)
    }

    /// A failed response terminates its socket with the caller's error.
    pub fn destroy(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        err: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let already = {
            let mut res = this.borrow_mut();
            if res.destroyed {
                true
            } else {
                res.destroyed = true;
                res.body_tx.take();
                res.sink.take();
                res.write_callbacks.clear();
                res.diag_server.take();
                false
            }
        };
        if !already {
            let socket = this.borrow().socket_value.clone();
            if let (Some(error), Some(obj)) = (
                err.0.filter(|e| !e.is_undefined() && !e.is_null()),
                socket.as_object(),
            ) {
                if let Some(raw) = Class::<Socket>::from_object(obj) {
                    Socket::destroy(This(raw.clone()), Opt(None));
                    Socket::emit_str(raw, &ctx, "error", vec![error], true)?;
                } else if let Some(destroy) = obj.get_optional::<_, Function>("destroy")? {
                    destroy.call::<_, ()>((This(obj.clone()), error))?;
                }
            } else if let Ok(socket) = socket_class(&ctx, &socket) {
                Socket::destroy(This(socket), Opt(None));
            }
            let _ = ServerResponse::emit_str(this.0.clone(), &ctx, "close", vec![], false);
        }
        Ok(this.0)
    }

    pub fn add_trailers(&mut self, trailers: Object<'js>) -> Result<()> {
        self.trailers = Some(parse_trailers_object(trailers)?);
        Ok(())
    }

    pub fn write_head(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        if this.borrow().headers_sent {
            return Err(throw_headers_sent(&ctx, "render"));
        }
        let mut args = args.0.into_iter();
        let status_code = args
            .next()
            .and_then(|value| value.as_int())
            .ok_or_else(|| Exception::throw_type(&ctx, "statusCode is required"))?
            as u16;
        let second = args.next();
        let third = args.next();
        let (status_message, headers_val) = match second {
            Some(value) if value.is_string() => (
                value
                    .as_string()
                    .map(|value| value.to_string())
                    .transpose()?,
                third.filter(|v| !v.is_undefined() && !v.is_null()),
            ),
            other => {
                // Node `writeHead(statusCode[, statusMessage][, headers])`:
                // when `statusMessage` is omitted/undefined, the third argument still provides `headers`.
                let headers = match third {
                    Some(v) if !v.is_undefined() && !v.is_null() => Some(v),
                    _ => other.filter(|v| !v.is_undefined() && !v.is_null()),
                };
                (None, headers)
            },
        };
        enum ParsedHeadHeaders {
            None,
            Pairs(Vec<(String, Vec<String>, bool)>),
            Map(Vec<(String, Vec<String>, bool)>),
        }
        let parsed_headers = match headers_val {
            Some(val) if val.as_array().is_some() => {
                let arr = val.as_array().expect("checked array");
                if arr.len() % 2 != 0 {
                    return Err(throw_coded(
                        &ctx,
                        ErrorKind::Type,
                        "ERR_INVALID_ARG_VALUE",
                        "headers array must have an even number of elements",
                    ));
                }
                let mut pairs = Vec::with_capacity(arr.len() / 2);
                for idx in (0..arr.len()).step_by(2) {
                    let name_val: Value = arr.get(idx)?;
                    let Some(name_s) = name_val.as_string() else {
                        return Err(throw_coded(
                            &ctx,
                            ErrorKind::Type,
                            "ERR_INVALID_HTTP_TOKEN",
                            "Header name must be a valid HTTP token",
                        ));
                    };
                    let name = name_s.to_string()?;
                    validate_header_name_str(&ctx, &name)?;
                    let value: Value = arr.get(idx + 1)?;
                    let (values, is_array) = header_value_to_list_with_kind(&ctx, &name, value)?;
                    pairs.push((name, values, is_array));
                }
                ParsedHeadHeaders::Pairs(pairs)
            },
            Some(val) if val.as_object().is_some() => {
                let headers = val.as_object().expect("checked object");
                let mut entries = Vec::new();
                for name in headers.keys::<String>() {
                    let name = name?;
                    validate_header_name_str(&ctx, &name)?;
                    let value: Value = headers.get(&name)?;
                    let (values, is_array) = header_value_to_list_with_kind(&ctx, &name, value)?;
                    entries.push((name, values, is_array));
                }
                ParsedHeadHeaders::Map(entries)
            },
            _ => ParsedHeadHeaders::None,
        };
        let mut response = this.borrow_mut();
        response.status_code = status_code;
        if let Some(status_message) = status_message {
            response.status_message = Some(status_message);
        }
        match parsed_headers {
            ParsedHeadHeaders::Pairs(pairs) => {
                for (name, _, _) in &pairs {
                    response.headers.remove(name);
                }
                for (name, values, is_array) in pairs {
                    if !name.is_empty() {
                        response.headers.append(&name, values, is_array);
                    }
                }
            },
            ParsedHeadHeaders::Map(entries) => {
                for (name, values, is_array) in entries {
                    response.headers.set(&name, values, is_array);
                }
            },
            ParsedHeadHeaders::None => {},
        }
        response.start();
        drop(response);
        Ok(this.0)
    }

    pub fn write_header(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        Self::write_head(this, ctx, args)
    }

    pub fn flush_headers(&mut self) {
        self.start();
    }

    /// Hyper emits the actual interim response when its request body is first
    /// polled. `dispatch` uses this flag to decide whether that poll is
    /// permitted for a `checkContinue` request.
    pub fn write_continue(&mut self) {
        self.continue_requested = true;
    }

    pub fn write_processing(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        cb: Opt<Value<'js>>,
    ) -> Result<()> {
        let cb_fn = cb.0.and_then(|v| v.into_function());
        let write_tx = {
            let res = this.borrow();
            if res.headers_sent || res.destroyed {
                None
            } else {
                res.write_tx.clone()
            }
        };
        if let Some(write_tx) = write_tx {
            let _ = write_tx.send(WriteCmd::Bytes(b"HTTP/1.1 102 Processing\r\n\r\n".to_vec()));
            if let Some(cb_fn) = cb_fn {
                let (ack_tx, ack_rx) = oneshot::channel();
                let _ = write_tx.send(WriteCmd::Flush(ack_tx));
                ctx.spawn_exit_simple(async move {
                    let _ = ack_rx.await;
                    let _ = cb_fn.call::<_, ()>(());
                    Ok(())
                });
            }
        } else if let Some(cb_fn) = cb_fn {
            let _ = cb_fn.defer::<()>(());
        }
        Ok(())
    }

    pub fn write_early_hints(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        hints: Value<'js>,
        cb: Opt<Value<'js>>,
    ) -> Result<()> {
        let cb_fn = cb.0.and_then(|v| v.into_function());
        if hints.is_null() || !hints.is_object() || hints.is_array() {
            let received = if hints.is_null() {
                "null"
            } else {
                hints.type_name()
            };
            return Err(throw_coded(
                &ctx,
                ErrorKind::Type,
                "ERR_INVALID_ARG_TYPE",
                &format!("The \"hints\" argument must be of type object. Received {received}"),
            ));
        }
        let hints_obj = hints.as_object().expect("hints checked object");
        let link_val: Value = hints_obj.get("link")?;
        if link_val.is_undefined() || link_val.is_null() {
            return Ok(());
        }
        let link_header = if let Some(arr) = link_val.as_array() {
            let mut parts = Vec::with_capacity(arr.len().min(64));
            for item in arr.iter::<Value>() {
                parts.push(early_hint_link(&ctx, &item?)?);
            }
            parts.join(", ")
        } else {
            early_hint_link(&ctx, &link_val)?
        };

        if link_header.is_empty() {
            return Ok(());
        }

        let mut head = format!("HTTP/1.1 103 Early Hints\r\nLink: {link_header}\r\n");
        for key in hints_obj.keys::<String>() {
            let key = key?;
            if key == "link" {
                continue;
            }
            validate_header_name_str(&ctx, &key)?;
            let val: Value = hints_obj.get(&key)?;
            if val.is_undefined() {
                continue;
            }
            let (values, _) = header_value_to_list_with_kind(&ctx, &key, val)?;
            for v in values {
                head.push_str(&key);
                head.push_str(": ");
                head.push_str(&v);
                head.push_str("\r\n");
            }
        }
        head.push_str("\r\n");

        let write_tx = {
            let res = this.borrow();
            if res.headers_sent || res.destroyed {
                None
            } else {
                res.write_tx.clone()
            }
        };
        if let Some(write_tx) = write_tx {
            let _ = write_tx.send(WriteCmd::Bytes(head.into_bytes()));
            if let Some(cb_fn) = cb_fn {
                let (ack_tx, ack_rx) = oneshot::channel();
                let _ = write_tx.send(WriteCmd::Flush(ack_tx));
                ctx.spawn_exit_simple(async move {
                    let _ = ack_rx.await;
                    let _ = cb_fn.call::<_, ()>(());
                    Ok(())
                });
            }
        } else if let Some(cb_fn) = cb_fn {
            let _ = cb_fn.defer::<()>(());
        }
        Ok(())
    }
}

#[rquickjs::class]
pub struct Server<'js> {
    emitter: EventEmitter<'js>,
    address: Value<'js>,
    close_tx: broadcast::Sender<()>,
    connection_close_tx: broadcast::Sender<()>,
    idle_close_tx: broadcast::Sender<()>,
    listening: Arc<AtomicBool>,
    connections: Arc<AtomicUsize>,
    closing: Arc<AtomicBool>,
    close_emitted: Arc<AtomicBool>,
    max_headers_count: usize,
    max_header_size: usize,
    max_request_body_size: usize,
    max_requests_per_socket: usize,
    insecure_http_parser: bool,
    max_connections: Value<'js>,
    headers_timeout: u64,
    request_timeout: u64,
    keep_alive_timeout: u64,
    pub(crate) high_water_mark: usize,
    /// Node's `server.timeout`: per-socket inactivity limit in ms, `0` disables.
    /// Stored as the raw JS number so `setTimeout` keeps values like `-5` or
    /// `"50"` untouched, matching Node, which does not coerce or clamp.
    timeout: Value<'js>,
    loop_ref: Arc<EventLoopRef>,
}

unsafe impl<'js> JsLifetime<'js> for Server<'js> {
    type Changed<'to> = Server<'to>;
}

impl<'js> Trace<'js> for Server<'js> {
    fn trace<'a>(&self, t: Tracer<'a, 'js>) {
        self.emitter.trace(t);
        self.address.trace(t);
        self.max_connections.trace(t);
        self.timeout.trace(t);
    }
}

impl<'js> Emitter<'js> for Server<'js> {
    fn get_event_list(&self) -> Arc<std::sync::RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> Server<'js> {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<Class<'js, Self>> {
        let mut server_options: Option<Object<'js>> = None;
        for value in &args.0 {
            if let Some(option) = value.as_object().filter(|_| value.as_function().is_none()) {
                server_options = Some(option.clone());
            }
        }
        let listener = args
            .0
            .into_iter()
            .rev()
            .find_map(|value| value.into_function());

        let (close_tx, _) = broadcast::channel(1);
        let (connection_close_tx, _) = broadcast::channel(1);
        let (idle_close_tx, _) = broadcast::channel(1);
        let rt_ptr = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        let rt_key = lexe_utils::event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
        let loop_ref = EventLoopRef::new_referenced(rt_key);
        let mut state = Self {
            emitter: EventEmitter::new(),
            address: Undefined.into_value(ctx.clone()),
            close_tx,
            connection_close_tx,
            idle_close_tx,
            listening: Arc::new(AtomicBool::new(false)),
            connections: Arc::new(AtomicUsize::new(0)),
            closing: Arc::new(AtomicBool::new(false)),
            close_emitted: Arc::new(AtomicBool::new(false)),
            max_headers_count: 100,
            max_header_size: MAX_HEADER_SIZE,
            max_request_body_size: 16 * 1024 * 1024,
            max_requests_per_socket: 0,
            insecure_http_parser: false,
            max_connections: Undefined.into_value(ctx.clone()),
            headers_timeout: 60_000,
            request_timeout: 300_000,
            keep_alive_timeout: 5_000,
            high_water_mark: DEFAULT_HIGH_WATER_MARK,
            timeout: 0i32.into_js(&ctx)?,
            loop_ref,
        };
        if let Some(options) = server_options {
            if let Some(val) = options.get_optional::<_, Value>("maxHeadersCount")? {
                if val.is_null() {
                    state.max_headers_count = 0;
                } else if let Some(n) = val.as_number() {
                    if n >= 0.0 {
                        state.max_headers_count = n as usize;
                    }
                }
            }
            if let Some(value) = options.get_optional("headersTimeout")? {
                state.headers_timeout = value;
            }
            if let Some(value) = options.get_optional("requestTimeout")? {
                state.request_timeout = value;
            }
            if let Some(value) = options.get_optional("keepAliveTimeout")? {
                state.keep_alive_timeout = value;
            }
            if let Some(value) = options.get_optional("highWaterMark")? {
                state.high_water_mark = value;
            }
            if let Some(value) = options.get_optional("maxHeaderSize")? {
                state.max_header_size = value;
            }
            if let Some(value) = options.get_optional("maxBodySize")? {
                state.max_request_body_size = value;
            }
            if let Some(value) = options.get_optional("maxRequestsPerSocket")? {
                state.max_requests_per_socket = value;
            }
            if let Some(value) = options.get_optional("insecureHTTPParser")? {
                state.insecure_http_parser = value;
            }
            if let Some(value) = options.get_optional::<_, Value>("maxConnections")? {
                if !value.is_undefined() {
                    state.max_connections = value;
                }
            }
        }
        let instance = Class::instance(ctx.clone(), state)?;
        if let Some(listener) = listener {
            Self::add_event_listener_str(
                instance.clone(),
                &ctx,
                "request",
                listener,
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
    pub fn max_headers_count(&self) -> usize {
        self.max_headers_count
    }
    #[qjs(set, rename = "maxHeadersCount")]
    pub fn set_max_headers_count(&mut self, value: Value<'js>) {
        if value.is_null() {
            self.max_headers_count = 0;
        } else if let Some(n) = value.as_number() {
            if n >= 0.0 {
                self.max_headers_count = n as usize;
            }
        }
    }
    #[qjs(get, enumerable)]
    pub fn max_requests_per_socket(&self) -> usize {
        self.max_requests_per_socket
    }
    #[qjs(set, rename = "maxRequestsPerSocket")]
    pub fn set_max_requests_per_socket(&mut self, value: usize) {
        self.max_requests_per_socket = value;
    }
    #[qjs(get, enumerable, rename = "insecureHTTPParser")]
    pub fn insecure_http_parser(&self) -> bool {
        self.insecure_http_parser
    }
    #[qjs(set, rename = "insecureHTTPParser")]
    pub fn set_insecure_http_parser(&mut self, value: bool) {
        self.insecure_http_parser = value;
    }
    #[qjs(get, enumerable)]
    pub fn max_connections(&self) -> Value<'js> {
        self.max_connections.clone()
    }
    #[qjs(set, rename = "maxConnections")]
    pub fn set_max_connections(&mut self, value: Value<'js>) {
        self.max_connections = value;
    }
    #[qjs(get, enumerable)]
    pub fn headers_timeout(&self) -> u64 {
        self.headers_timeout
    }
    #[qjs(set, rename = "headersTimeout")]
    pub fn set_headers_timeout(&mut self, value: u64) {
        self.headers_timeout = value;
    }
    #[qjs(get, enumerable)]
    pub fn request_timeout(&self) -> u64 {
        self.request_timeout
    }
    #[qjs(set, rename = "requestTimeout")]
    pub fn set_request_timeout(&mut self, value: u64) {
        self.request_timeout = value;
    }
    #[qjs(get, enumerable)]
    pub fn keep_alive_timeout(&self) -> u64 {
        self.keep_alive_timeout
    }
    #[qjs(set, rename = "keepAliveTimeout")]
    pub fn set_keep_alive_timeout(&mut self, value: u64) {
        self.keep_alive_timeout = value;
    }
    #[qjs(get, enumerable)]
    pub fn timeout(&self) -> Value<'js> {
        self.timeout.clone()
    }
    #[qjs(set, rename = "timeout")]
    pub fn set_timeout_value(&mut self, value: Value<'js>) {
        self.timeout = value;
    }
    /// `server.setTimeout(msecs[, callback])` returns the server itself, like
    /// Node. A callback is registered as a `'timeout'` listener rather than
    /// stored separately, so `listenerCount("timeout")` reflects it.
    pub fn set_timeout(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        msecs: Opt<Value<'js>>,
        callback: Opt<Function<'js>>,
    ) -> Result<Class<'js, Self>> {
        if let Some(value) = msecs.0 {
            this.borrow_mut().timeout = value;
        }
        if let Some(callback) = callback.0 {
            Self::add_event_listener_str(this.0.clone(), &ctx, "timeout", callback, false, false)?;
        }
        Ok(this.0)
    }
    pub fn get_connections(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        cb: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let count = this.borrow().connections.load(Ordering::Relaxed);
        lexe_net::defer_connection_count(&ctx, cb, count)?;
        Ok(this.0)
    }
    pub fn close(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        callback: Opt<Function<'js>>,
    ) -> Result<Class<'js, Self>> {
        // Node reports `close()` on a server that never started by invoking the
        // callback with ERR_SERVER_NOT_RUNNING, not by throwing.
        if !this.borrow().listening.load(Ordering::Relaxed)
            && !this.borrow().closing.load(Ordering::Relaxed)
        {
            // The constructor takes the loop reference, so a server that was
            // created but never listened still has to release it or the
            // process never drains.
            this.borrow().loop_ref.unreference();
            let error = not_running_error(&ctx)?;
            if let Some(callback) = callback.0 {
                callback.call::<_, ()>((error,))?;
            }
            return Ok(this.0);
        }

        let callback = callback.0;
        if !this.borrow().closing.load(Ordering::Relaxed) {
            if let Some(callback) = callback.as_ref() {
                Self::add_event_listener_str(
                    this.0.clone(),
                    &ctx,
                    "close",
                    callback.clone(),
                    false,
                    true,
                )?;
            }
        }

        let mut server = this.borrow_mut();
        // Node flips `listening` synchronously inside `close()`, so code that
        // polls it right after the call sees false even though the accept loop
        // has not unwound yet.
        server.listening.store(false, Ordering::Relaxed);
        server.address = Value::new_null(ctx.clone());
        let already_closing = server.closing.swap(true, Ordering::Relaxed);
        // The listening socket keeps the runtime referenced for as long as the
        // server is open (see `listen`). `close()` has to drop that reference,
        // or the event loop stays alive after the socket is gone and the
        // process never exits - while the `close` callback has already fired,
        // so it looks like close succeeded.
        server.loop_ref.unreference();
        let _ = server.close_tx.send(());
        // Idle keep-alive connections would otherwise sit in their select until
        // the keep-alive timer expires, holding `connections` above zero and
        // keeping the close callback from ever running. Connections with a
        // request in flight are left alone: Node waits for those and only lets
        // the connection go once the client ends it.
        let _ = server.idle_close_tx.send(());
        drop(server);

        if already_closing {
            // A second `close()` while one is pending reports NOT_RUNNING to its
            // own callback but must not emit a second `close` event.
            if let Some(callback) = callback.as_ref() {
                let error = not_running_error(&ctx)?;
                callback.call::<_, ()>((error,))?;
            }
            return Ok(this.0);
        }

        emit_close_if_ready(&ctx, this.0.clone())?;
        Ok(this.0)
    }
    pub fn close_all_connections(&self) {
        let _ = self.connection_close_tx.send(());
    }
    pub fn close_idle_connections(&self) {
        let _ = self.idle_close_tx.send(());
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
    pub fn listen(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let mut port = 0u16;
        let mut host = "0.0.0.0".to_string();
        let mut path = None;
        let mut callback = None;
        let mut saw_port = false;
        for (index, arg) in args.0.into_iter().enumerate() {
            if let Some(p) = arg.as_int() {
                port = p as u16;
                saw_port = true;
            } else if let Some(s) = arg.as_string() {
                let value = s.to_string()?;
                if index == 0 && !saw_port {
                    path = Some(value);
                } else {
                    host = value;
                }
            } else if let Some(f) = arg.as_function() {
                callback = Some(f.clone());
            } else if let Some(o) = arg.as_object() {
                if let Some(p) = o.get_optional::<_, u16>("port")? {
                    port = p;
                }
                if let Some(h) = o.get_optional::<_, String>("host")? {
                    host = h;
                }
                path = o.get_optional::<_, String>("path")?;
            }
        }
        if let Some(callback) = callback {
            Self::add_event_listener_str(this.0.clone(), &ctx, "listening", callback, true, true)?;
        }
        let return_server = this.0.clone();
        let server = this.0;
        let ctx2 = ctx.clone();
        let mut close = server.borrow().close_tx.subscribe();
        let listen_loop_ref = server.borrow().loop_ref.clone();
        ctx.spawn_exit_simple(async move {
            let (mut listener, address) = if let Some(path) = path {
                #[cfg(unix)]
                {
                    let listener = UnixListener::bind(&path)
                        .map_err(|e| Exception::throw_message(&ctx2, &e.to_string()))?;
                    (Listener::Unix(listener), path.into_js(&ctx2)?)
                }
                #[cfg(windows)]
                {
                    let pipe = NamedPipeServerOptions::new()
                        .first_pipe_instance(true)
                        .create(&path)
                        .map_err(|e| Exception::throw_message(&ctx2, &e.to_string()))?;
                    let addr = path.clone().into_js(&ctx2)?;
                    (Listener::NamedPipe { path, server: pipe }, addr)
                }
                #[cfg(all(not(unix), not(windows)))]
                {
                    let _ = path;
                    return Err(Exception::throw_type(
                        &ctx2,
                        "Unix domain sockets are not supported on this platform",
                    ));
                }
            } else {
                let listener = TcpListener::bind(format!("{host}:{port}"))
                    .await
                    .map_err(|e| Exception::throw_message(&ctx2, &e.to_string()))?;
                let addr = listener
                    .local_addr()
                    .map_err(|e| Exception::throw_message(&ctx2, &e.to_string()))?;
                let address = Object::new(ctx2.clone())?;
                address.set("address", addr.ip().to_string())?;
                address.set("port", addr.port())?;
                address.set("family", if addr.is_ipv4() { "IPv4" } else { "IPv6" })?;
                (Listener::Tcp(listener), address.into_value())
            };
            server.borrow_mut().address = address;
            server.borrow().listening.store(true, Ordering::Relaxed);
            Self::emit_str(server.clone(), &ctx2, "listening", vec![], false)?;
            let mut accept_backoff = AcceptBackoff::new();
            loop {
                if !lexe_utils::event_loop::keeps_event_loop_alive(&listen_loop_ref) {
                    break;
                }
                tokio::select! {
                    _ = lexe_utils::event_loop::wait_until_io_unref(listen_loop_ref.clone()) => {
                        break;
                    }
                    _ = close.recv() => break,
                    accepted = listener.accept() => {
                        let stream = match accepted {
                            Ok(stream) => {
                                accept_backoff.reset();
                                stream
                            },
                            Err(err) => match classify_accept_error(&err) {
                                AcceptErrorAction::IgnoreAndContinue => continue,
                                AcceptErrorAction::BackoffAndRetry => {
                                    let delay = accept_backoff.next_delay("http.Server", &err);
                                    tokio::select! {
                                        _ = lexe_utils::event_loop::wait_until_io_unref(listen_loop_ref.clone()) => break,
                                        _ = close.recv() => break,
                                        _ = tokio::time::sleep(delay) => continue,
                                    }
                                },
                                AcceptErrorAction::Fatal => {
                                    warn_accept_fatal("http.Server", &err);
                                    break;
                                },
                            },
                        };
                        let drop_exceeded = {
                            let borrow = server.borrow();
                            if let Some(max) = borrow.max_connections.as_number() {
                                max.is_finite() && (borrow.connections.load(Ordering::Relaxed) as f64) >= max
                            } else {
                                false
                            }
                        };
                        if drop_exceeded {
                            let drop_info = stream.drop_info(&ctx2)?;
                            drop(stream);
                            Self::emit_str(server.clone(), &ctx2, "drop", vec![drop_info.into_value()], false)?;
                            continue;
                        }
                        let ctx3 = ctx2.clone();
                        let srv = server.clone();
                        let spawn_res = match stream {
                            AcceptedStream::Tcp(stream, peer) => spawn_tcp_connection(ctx3, srv, stream, peer),
                            #[cfg(unix)]
                            AcceptedStream::Unix(stream) => spawn_unix_connection(ctx3, srv, stream),
                            #[cfg(windows)]
                            AcceptedStream::NamedPipe(pipe) => spawn_pipe_connection(ctx3, srv, pipe),
                        };
                        if let Err(err) = spawn_res {
                            warn_connection_init("http.Server", &format!("{err:?}"));
                        }
                    }
                }
            }
            server.borrow().listening.store(false, Ordering::Relaxed);
            emit_close_if_ready(&ctx2, server)?;
            Ok(())
        });
        Ok(return_server)
    }
}

fn not_running_error<'js>(ctx: &Ctx<'js>) -> Result<Value<'js>> {
    let error = lexe_utils::error::system_error(ctx, "Server is not running.")?;
    error.set("code", "ERR_SERVER_NOT_RUNNING")?;
    Ok(error.into_value())
}

fn emit_close_if_ready<'js>(ctx: &Ctx<'js>, server: Class<'js, Server<'js>>) -> Result<()> {
    let state = server.borrow();
    let ready = state.closing.load(Ordering::Relaxed)
        && !state.listening.load(Ordering::Relaxed)
        && state.connections.load(Ordering::Relaxed) == 0
        && !state.close_emitted.swap(true, Ordering::Relaxed);
    drop(state);
    if ready {
        Server::emit_str(server, ctx, "close", vec![], false)?;
    }
    Ok(())
}

fn spawn_tcp_connection<'js>(
    ctx: Ctx<'js>,
    server: Class<'js, Server<'js>>,
    stream: tokio::net::TcpStream,
    peer: std::net::SocketAddr,
) -> Result<()> {
    let (socket_value, socket) = lexe_net::create_accepted_socket(&ctx, false)?;
    Socket::js_unref(This(socket.clone()));
    Socket::set_address_pair(&socket, &ctx, Ok(peer), stream.local_addr())?;
    Socket::mark_connected(&socket);
    spawn_connection(ctx, server, socket_value, stream)
}

#[cfg(unix)]
fn spawn_unix_connection<'js>(
    ctx: Ctx<'js>,
    server: Class<'js, Server<'js>>,
    stream: UnixStream,
) -> Result<()> {
    let (socket_value, socket) = lexe_net::create_accepted_socket(&ctx, false)?;
    Socket::js_unref(This(socket.clone()));
    Socket::mark_connected(&socket);
    spawn_connection(ctx, server, socket_value, stream)
}

#[cfg(windows)]
fn spawn_pipe_connection<'js>(
    ctx: Ctx<'js>,
    server: Class<'js, Server<'js>>,
    pipe: NamedPipeServer,
) -> Result<()> {
    let (socket_value, socket) = lexe_net::create_accepted_socket(&ctx, false)?;
    Socket::js_unref(This(socket.clone()));
    Socket::mark_connected(&socket);
    spawn_connection(ctx, server, socket_value, pipe)
}

pub(crate) fn socket_class<'js>(
    ctx: &Ctx<'js>,
    socket: &Value<'js>,
) -> Result<Class<'js, Socket<'js>>> {
    let obj = socket
        .as_object()
        .ok_or_else(|| Exception::throw_type(ctx, "Invalid socket"))?;
    Class::<Socket>::from_object(obj)
        .or_else(|| {
            obj.get::<_, Value>("_handle")
                .ok()
                .and_then(|handle| Class::<Socket>::from_value(&handle).ok())
        })
        .ok_or_else(|| Exception::throw_type(ctx, "Expected net.Socket"))
}

pub(crate) fn attach_upgrade_writer<'js>(
    socket: &Class<'js, Socket<'js>>,
    write_tx: mpsc::UnboundedSender<WriteCmd>,
) {
    let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
    Socket::attach_raw_writer(socket, tx);
    tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if write_tx.send(WriteCmd::Bytes(bytes)).is_err() {
                return;
            }
        }
        let (ack_tx, _ack_rx) = oneshot::channel();
        let _ = write_tx.send(WriteCmd::Shutdown(ack_tx));
    });
}

enum ConnectionOutcome {
    ClosedByServer,
    Reset(Option<i32>),
    HyperResult(std::result::Result<(), hyper::Error>),
    LenientResult(std::result::Result<(), LenientClientError>),
}

fn spawn_connection<'js, T>(
    ctx: Ctx<'js>,
    server: Class<'js, Server<'js>>,
    socket: Value<'js>,
    stream: T,
) -> Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let server_ref = server.borrow();
    let count = server_ref.connections.clone();
    let mut connection_close = server_ref.connection_close_tx.subscribe();
    let mut idle_close = server_ref.idle_close_tx.subscribe();
    let max_headers_count = server_ref.max_headers_count;
    let max_header_size = server_ref.max_header_size;
    let max_request_body_size = server_ref.max_request_body_size;
    let headers_timeout = server_ref.headers_timeout;
    let request_timeout = server_ref.request_timeout;
    let keep_alive_timeout = server_ref.keep_alive_timeout;
    let insecure_http_parser = server_ref.insecure_http_parser;
    // `server.timeout` is kept as the raw JS value; only a positive finite
    // number arms the per-connection inactivity timer.
    let server_timeout = server_ref.timeout.as_number().unwrap_or(0.0);
    let server_timeout = if server_timeout > 0.0 {
        Duration::from_millis(server_timeout as u64)
    } else {
        Duration::ZERO
    };
    let timeout_listener = server_ref.emitter.has_listener_str("timeout");
    let timeout_server = server.clone();
    drop(server_ref);
    count.fetch_add(1, Ordering::Relaxed);
    let request_ctx = ctx.clone();
    let rt_ptr = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    let http_rt_key = event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
    let active_requests = Arc::new(AtomicUsize::new(0));
    let requests_on_socket = Arc::new(AtomicUsize::new(0));
    let (activity_tx, mut activity_rx) = mpsc::unbounded_channel();
    ctx.clone().spawn_exit_simple(async move {
        let (destroy_tx, mut destroy_rx) = watch::channel(false);
        if let Ok(sock_cls) = socket_class(&ctx, &socket) {
            Socket::attach_raw_destroy(&sock_cls, destroy_tx);
        }
        let _ = Server::emit_str(
            server.clone(),
            &ctx,
            "connection",
            vec![socket.clone()],
            false,
        );
        let (server_io, write_tx, _writer_task) =
            HttpServerIo::split_with_writer(stream, destroy_rx.clone());
        let err_write_tx = write_tx.clone();
        let hyper_upgraded = Arc::new(AtomicBool::new(false));

        let idle_timeout = tokio::time::sleep(Duration::from_secs(86_400));
        tokio::pin!(idle_timeout);
        // `server.timeout` inactivity timer: armed at connect and re-armed on
        // every request, mirroring Node's per-socket `setTimeout`.
        let server_timeout_armed = !server_timeout.is_zero();
        // Start far in the future: with no `server.timeout` configured this
        // future must never be ready, or it would wake the select every tick.
        let server_idle = tokio::time::sleep(if server_timeout_armed {
            server_timeout
        } else {
            Duration::from_secs(86_400)
        });
        tokio::pin!(server_idle);
        // The `'timeout'` event carries the socket, as Node does.
        let request_socket_for_timeout = socket.clone();
        let mut keep_alive_armed = false;

        let pending: PendingResponse<'js> = Rc::default();
        let outcome = if *destroy_rx.borrow() {
            drop(server_io);
            ConnectionOutcome::ClosedByServer
        } else if insecure_http_parser {
            let read_half = server_io.into_read_half();
            let lenient_conn = serve_lenient_connection(
                request_ctx,
                server.clone(),
                socket.clone(),
                read_half,
                write_tx,
                LenientConnConfig {
                    max_headers_count,
                    max_header_size,
                    max_request_body_size,
                    headers_timeout,
                    request_timeout,
                    keep_alive_timeout,
                },
                active_requests.clone(),
                activity_tx,
                requests_on_socket,
                http_rt_key,
            );
            tokio::pin!(lenient_conn);
            loop {
                tokio::select! {
                    _ = wait_destroy(&mut destroy_rx) => break ConnectionOutcome::ClosedByServer,
                    _ = connection_close.recv() => break ConnectionOutcome::ClosedByServer,
                    _ = idle_close.recv() => {
                        if active_requests.load(Ordering::Relaxed) == 0 {
                            break ConnectionOutcome::ClosedByServer;
                        }
                    },
                    _ = &mut idle_timeout, if keep_alive_armed && keep_alive_timeout > 0 => {
                        if active_requests.load(Ordering::Relaxed) == 0 {
                            break ConnectionOutcome::ClosedByServer;
                        }
                        idle_timeout.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(keep_alive_timeout));
                    },
                    _ = activity_rx.recv() => {
                        keep_alive_armed = true;
                        if keep_alive_timeout > 0 {
                            idle_timeout.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(keep_alive_timeout));
                        }
                        if server_timeout_armed {
                            server_idle.as_mut().reset(tokio::time::Instant::now() + server_timeout);
                        }
                    },
                    _ = &mut server_idle, if server_timeout_armed => {
                        let _ = Server::emit_str(
                            timeout_server.clone(),
                            &ctx,
                            "timeout",
                            vec![request_socket_for_timeout.clone()],
                            false,
                        );
                        if !timeout_listener {
                            break ConnectionOutcome::ClosedByServer;
                        }
                        server_idle.as_mut().reset(tokio::time::Instant::now() + server_timeout);
                    },
                    result = &mut lenient_conn => break match result {
                        Err(error) if error.code == "ECONNRESET" => ConnectionOutcome::Reset(None),
                        result => ConnectionOutcome::LenientResult(result),
                    },
                }
            }
        } else {
            let service_server = server.clone();
            let service_active_requests = active_requests.clone();
            let service_socket = socket.clone();
            let service_activity_tx = activity_tx;
            let service_write_tx = write_tx;
            let service_requests_on_socket = requests_on_socket;
            let service_pending = pending.clone();
            let service_destroy_rx = destroy_rx.clone();
            let service_hyper_upgraded = hyper_upgraded.clone();
            let errors = server_io.errors.clone();
            let response_trailers = server_io.trailers.clone();
            let service = service_fn(move |request: HyperRequest<Incoming>| {
                let trailers = (request.version() == hyper::Version::HTTP_11
                    && request.method() != hyper::Method::HEAD
                    && request.method() != hyper::Method::CONNECT).then(|| response_trailers.clone());
                let active_requests = service_active_requests.clone();
                let request_ctx = request_ctx.clone();
                let server = service_server.clone();
                let socket = service_socket.clone();
                let activity_tx = service_activity_tx.clone();
                let write_tx = service_write_tx.clone();
                let requests_on_socket = service_requests_on_socket.clone();
                let current_response = service_pending.clone();
                let destroy_rx = service_destroy_rx.clone();
                let hyper_upgraded = service_hyper_upgraded.clone();
                async move {
                            let response_guard = ActiveResponseGuard::new(active_requests, activity_tx);
                            let _inflight = event_loop::track_http_request(http_rt_key);
                            let response = dispatch(
                                request_ctx,
                                server,
                                socket,
                                request,
                                request_timeout,
                                max_request_body_size,
                                keep_alive_timeout,
                                write_tx,
                                requests_on_socket,
                                destroy_rx,
                                current_response,
                                hyper_upgraded,
                            )
                            .await;
                            // Keep `active_requests` elevated until Hyper finishes polling
                            // the response body so `keep_alive_timeout` cannot sever live
                            // streaming/SSE responses between chunks.
                            response.map(|res| {
                                let trailers = trailers.filter(|_| !res.headers().contains_key(hyper::header::CONTENT_LENGTH)
                                    && !res.status().is_informational()
                                    && !matches!(res.status().as_u16(), 204 | 304));
                                res.map(|inner| {
                                    TrackedResponseBody {
                                        inner,
                                        trailers,
                                        before_end: None,
                                        _guard: response_guard,
                                    }
                                    .boxed()
                                })
                            })
                }
            });
            let mut builder = http1::Builder::new();
            builder.timer(TokioTimer::new());
            if max_headers_count > 0 {
                builder.max_headers(max_headers_count);
            }
            builder.max_buf_size(max_header_size.max(8192));
            if headers_timeout > 0 {
                builder.header_read_timeout(Duration::from_millis(headers_timeout));
            }
            let connection = builder
                .serve_connection(TokioIo::new(server_io), service)
                .with_upgrades();
            tokio::pin!(connection);
            loop {
                tokio::select! {
                    changed = destroy_rx.changed() => {
                        if changed.is_err() || *destroy_rx.borrow_and_update() {
                            break ConnectionOutcome::ClosedByServer;
                        }
                        connection.as_mut().graceful_shutdown();
                    },
                    _ = connection_close.recv() => break ConnectionOutcome::ClosedByServer,
                    _ = idle_close.recv() => {
                        // Dropping the connection here also drops any bytes
                        // Hyper has buffered after polling the final body frame.
                        if !timeout_server.borrow().listening() || active_requests.load(Ordering::Relaxed) == 0 {
                            connection.as_mut().graceful_shutdown();
                        }
                    },
                    _ = &mut idle_timeout, if keep_alive_armed && keep_alive_timeout > 0 => {
                        if active_requests.load(Ordering::Relaxed) == 0 {
                            connection.as_mut().graceful_shutdown();
                        }
                        idle_timeout.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(keep_alive_timeout));
                    },
                    _ = activity_rx.recv() => {
                        pending.borrow_mut().take_if(|res| res.borrow().is_terminal());
                        keep_alive_armed = true;
                        if keep_alive_timeout > 0 {
                            idle_timeout.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(keep_alive_timeout));
                        }
                        if server_timeout_armed {
                            server_idle.as_mut().reset(tokio::time::Instant::now() + server_timeout);
                        }
                    },
                    _ = &mut server_idle, if server_timeout_armed => {
                        let _ = Server::emit_str(
                            timeout_server.clone(),
                            &ctx,
                            "timeout",
                            vec![request_socket_for_timeout.clone()],
                            false,
                        );
                        if !timeout_listener {
                            break ConnectionOutcome::ClosedByServer;
                        }
                        server_idle.as_mut().reset(tokio::time::Instant::now() + server_timeout);
                    },
                    result = &mut connection => break match errors.read_reset.get() {
                        Some(errno) => ConnectionOutcome::Reset(*errno),
                        None => ConnectionOutcome::HyperResult(result),
                    },
                }
            }
        };

        if let Some(res) = pending.take() {
            if !res.borrow().is_terminal() {
                ServerResponse::destroy(This(res), ctx.clone(), Opt(None))?;
            }
        }
        match outcome {
            ConnectionOutcome::ClosedByServer => {
                // Ensure the connection socket's raw handles and writer task are released
                // even when JS retains references to req/res/socket.
                if let Ok(socket) = socket_class(&ctx, &socket) {
                    Socket::destroy(This(socket.clone()), Opt(None));
                    Socket::clear_raw_handles(&socket);
                }
            },
            ConnectionOutcome::Reset(errno) => {
                // A transport reset has no writable HTTP error response.
                // Preserve the socket error even when no request was parsed.
                drop(err_write_tx);
                let error = lexe_utils::error::read_connection_reset(&ctx, errno)?;
                if server.borrow().has_listener_str("clientError") {
                    Server::emit_str(
                        server.clone(),
                        &ctx,
                        "clientError",
                        vec![error.clone().into_value(), socket.clone()],
                        false,
                    )?;
                }
                if let Ok(sock_cls) = socket_class(&ctx, &socket) {
                    Socket::close_raw_reset(sock_cls, &ctx, error)?;
                }
            },
            ConnectionOutcome::HyperResult(Err(error)) => {
                if server.borrow().has_listener_str("clientError") {
                    if let Ok(sock_cls) = socket_class(&ctx, &socket) {
                        attach_upgrade_writer(&sock_cls, err_write_tx);
                    }
                    emit_client_error(&ctx, &server, &socket, &error.to_string(), "HPE_INVALID_REQUEST")?;
                } else {
                    drop(err_write_tx);
                    if let Ok(sock_cls) = socket_class(&ctx, &socket) {
                        Socket::clear_raw_handles(&sock_cls);
                    }
                }
            },
            ConnectionOutcome::LenientResult(Err(error)) => {
                if server.borrow().has_listener_str("clientError") {
                    if let Ok(sock_cls) = socket_class(&ctx, &socket) {
                        attach_upgrade_writer(&sock_cls, err_write_tx);
                    }
                    emit_client_error(&ctx, &server, &socket, &error.message, error.code)?;
                } else {
                    drop(err_write_tx);
                    if let Ok(sock_cls) = socket_class(&ctx, &socket) {
                        Socket::clear_raw_handles(&sock_cls);
                    }
                }
            },
            ConnectionOutcome::HyperResult(Ok(())) | ConnectionOutcome::LenientResult(Ok(())) => {
                if !hyper_upgraded.load(Ordering::Acquire) {
                    if let Ok(sock_cls) = socket_class(&ctx, &socket) {
                        Socket::clear_raw_handles(&sock_cls);
                    }
                }
            },
        }
        count.fetch_sub(1, Ordering::Relaxed);
        emit_close_if_ready(&ctx, server)?;
        Ok(())
    });
    Ok(())
}

fn emit_client_error<'js>(
    ctx: &Ctx<'js>,
    server: &Class<'js, Server<'js>>,
    socket: &Value<'js>,
    message: &str,
    code: &str,
) -> Result<()> {
    let error_value = Object::new(ctx.clone())?.into_value();
    if let Some(error_object) = error_value.as_object() {
        error_object.set("message", message)?;
        error_object.set("code", code)?;
    }
    let _ = Server::emit_str(
        server.clone(),
        ctx,
        "clientError",
        vec![error_value, socket.clone()],
        false,
    );
    Ok(())
}

/// Drive microtasks while Hyper awaits async HTTP handlers.
pub(crate) struct JsEventLoopPump {
    rt: *mut qjs::JSRuntime,
    executing_timers: Vec<ExecutingTimer>,
}

impl JsEventLoopPump {
    pub(crate) fn new(ctx: &Ctx<'_>) -> Self {
        let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        Self {
            rt,
            executing_timers: Vec::new(),
        }
    }

    pub(crate) fn tick(&mut self, ctx: &Ctx<'_>) {
        while ctx.execute_pending_job() {}
        let _ = poll_timers(self.rt, &mut self.executing_timers, None, None);
    }
}

/// Drive microtasks while waiting for a response oneshot.
pub(crate) async fn await_oneshot_pumping<T>(
    ctx: &Ctx<'_>,
    pump: &mut JsEventLoopPump,
    rx: oneshot::Receiver<T>,
) -> Option<T> {
    use tokio::time::{interval, MissedTickBehavior};
    let mut tick = interval(Duration::from_millis(1));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    tokio::pin!(rx);
    loop {
        tokio::select! {
            biased;
            response = &mut rx => return response.ok(),
            _ = tick.tick() => pump.tick(ctx),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch<'js>(
    ctx: Ctx<'js>,
    server: Class<'js, Server<'js>>,
    connection_socket: Value<'js>,
    mut request: HyperRequest<Incoming>,
    request_timeout: u64,
    max_request_body_size: usize,
    keep_alive_timeout: u64,
    write_tx: mpsc::UnboundedSender<WriteCmd>,
    requests_on_socket: Arc<AtomicUsize>,
    destroy_rx: watch::Receiver<bool>,
    pending: PendingResponse<'js>,
    hyper_upgraded: Arc<AtomicBool>,
) -> std::result::Result<HyperResponse<BoxBody<Bytes, Infallible>>, Infallible> {
    let empty = || {
        HyperResponse::builder()
            .status(500)
            .body(Full::new(Bytes::new()).boxed())
            .unwrap()
    };

    let req_num = requests_on_socket.fetch_add(1, Ordering::Relaxed) + 1;
    let max_req = server.borrow().max_requests_per_socket;
    if max_req > 0 && req_num > max_req {
        let pairs: Vec<(String, String)> = request
            .headers()
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
            .collect();
        if let Ok((headers_obj, raw_headers)) = build_incoming_headers_js(&ctx, pairs) {
            if let Ok(msg) = IncomingMessage::from_server_request(
                &ctx,
                request.method().to_string(),
                request.uri().to_string(),
                headers_obj,
                raw_headers,
                connection_socket.clone(),
            ) {
                if let Ok(req) = Class::instance(ctx.clone(), msg) {
                    let _ = Server::emit_str(
                        server,
                        &ctx,
                        "dropRequest",
                        vec![req.into_value(), connection_socket],
                        false,
                    );
                }
            }
        }
        return Ok(HyperResponse::builder()
            .status(StatusCode::SERVICE_UNAVAILABLE)
            .header(hyper::header::CONNECTION, "close")
            .header(hyper::header::TRANSFER_ENCODING, "chunked")
            .body(Full::new(Bytes::new()).boxed())
            .unwrap_or_else(|_| empty()));
    }

    let is_connect = request.method() == hyper::Method::CONNECT;
    let is_upgrade = request.headers().contains_key(hyper::header::UPGRADE);
    let upgrade_event = if is_connect { "connect" } else { "upgrade" };
    if (is_connect || is_upgrade) && !server.borrow().has_listener_str(upgrade_event) {
        return Ok(HyperResponse::builder()
            .status(StatusCode::BAD_REQUEST)
            .header(hyper::header::CONNECTION, "close")
            .body(Full::new(Bytes::new()).boxed())
            .unwrap_or_else(|_| HyperResponse::new(Full::new(Bytes::new()).boxed())));
    }
    let on_upgrade = (is_connect || is_upgrade).then(|| hyper::upgrade::on(&mut request));
    let (parts, body) = request.into_parts();
    let mut js_pump = JsEventLoopPump::new(&ctx);
    let _ = resume_timer_loop_if_idle(&ctx);

    let pairs: Vec<(String, String)> = parts
        .headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    let Ok((headers, raw)) = build_incoming_headers_js(&ctx, pairs) else {
        return Ok(empty());
    };
    let req = match Class::instance(
        ctx.clone(),
        match IncomingMessage::from_server_request(
            &ctx,
            parts.method.to_string(),
            parts.uri.to_string(),
            headers,
            raw,
            connection_socket.clone(),
        ) {
            Ok(msg) => msg,
            Err(_) => return Ok(empty()),
        },
    ) {
        Ok(v) => v,
        Err(_) => return Ok(empty()),
    };
    let req_object = match req.clone().into_value().as_object() {
        Some(object) => object.clone(),
        None => return Ok(empty()),
    };
    let Ok(incoming) = HttpContext::incoming(&ctx, req_object) else {
        return Ok(empty());
    };
    let Ok(http_scope) = incoming.enter() else {
        return Ok(empty());
    };
    if let Some(on_upgrade) = on_upgrade {
        let socket_value = connection_socket.clone();
        let socket = match socket_class(&ctx, &socket_value) {
            Ok(socket) => socket,
            Err(_) => return Ok(empty()),
        };
        // Hyper's response below only completes its internal upgrade state.
        // Node gives the application ownership of the actual handshake/rejection.
        let _ = write_tx.send(WriteCmd::SuppressNextHeader);
        hyper_upgraded.store(true, Ordering::Release);
        let (sock_write_tx, mut sock_write_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        Socket::attach_raw_writer(&socket, sock_write_tx);
        let reader = Arc::new(std::sync::Mutex::new(Vec::new()));
        let owner = socket.borrow().js_owner(&ctx);
        let has_stream_owner = owner.is_some();
        if !has_stream_owner {
            Socket::attach_raw_reader(&socket, reader.clone());
        }
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let event_socket = socket.clone();
        let event_ctx = ctx.clone();
        ctx.spawn_exit_simple(async move {
            while let Some(bytes) = event_rx.recv().await {
                let value = Buffer(bytes).into_js(&event_ctx)?;
                if let Some(owner) = &owner {
                    let push: Function = owner.get("push")?;
                    push.call::<_, bool>((This(owner.clone()), value))?;
                } else {
                    Socket::emit_str(event_socket.clone(), &event_ctx, "data", vec![value], false)?;
                }
            }
            if let Some(owner) = &owner {
                Socket::finish_raw_read(&event_socket);
                owner
                    .get::<_, Function>("_onEof")?
                    .call((This(owner.clone()),))
            } else {
                let res = Socket::emit_str(event_socket.clone(), &event_ctx, "end", vec![], false);
                Socket::clear_raw_handles(&event_socket);
                res
            }
        });
        let event = if is_connect { "connect" } else { "upgrade" };
        let head = Buffer(Vec::new())
            .into_js(&ctx)
            .unwrap_or_else(|_| Undefined.into_value(ctx.clone()));
        let _ = Server::emit_str(
            server,
            &ctx,
            event,
            vec![req.into_value(), socket_value, head],
            false,
        );
        let upgrade_write_tx = write_tx;
        let mut upgrade_destroy_rx = destroy_rx;
        // A CONNECT with Content-Length can have bytes in Hyper's body
        // as well as the raw transport. Forward both in wire order.
        tokio::spawn(async move {
            let mut body = body;
            loop {
                let frame = tokio::select! {
                    biased;
                    _ = wait_destroy(&mut upgrade_destroy_rx) => return,
                    frame = body.frame() => frame,
                };
                let Some(frame) = frame else { break };
                let Ok(frame) = frame else { return };
                if let Ok(data) = frame.into_data() {
                    if !has_stream_owner {
                        reader.lock().unwrap().extend_from_slice(&data);
                    }
                    if event_tx.send(data.to_vec()).is_err() {
                        return;
                    }
                }
            }
            let upgraded = tokio::select! {
                biased;
                _ = wait_destroy(&mut upgrade_destroy_rx) => return,
                res = on_upgrade => match res {
                    Ok(u) => u,
                    Err(_) => return,
                },
            };
            // The HTTP driver's synthetic header must have passed through
            // SuppressNextHeader before writing the application's handshake.
            tokio::spawn(async move {
                while let Some(bytes) = sock_write_rx.recv().await {
                    if upgrade_write_tx.send(WriteCmd::Bytes(bytes)).is_err() {
                        return;
                    }
                }
                let (ack_tx, _ack_rx) = oneshot::channel();
                let _ = upgrade_write_tx.send(WriteCmd::Shutdown(ack_tx));
            });
            let stream = TokioIo::new(upgraded);
            let (mut reader_stream, _writer_stream) = tokio::io::split(stream);
            let reader_buffer = reader;
            tokio::spawn(async move {
                let mut buffer = [0u8; 8192];
                loop {
                    tokio::select! {
                        biased;
                        _ = wait_destroy(&mut upgrade_destroy_rx) => break,
                        res = reader_stream.read(&mut buffer) => match res {
                            Ok(0) | Err(_) => break,
                            Ok(count) => {
                                let bytes = buffer[..count].to_vec();
                                // Duplex owns queued bytes; a second copy here would
                                // grow for the lifetime of every WebSocket connection.
                                if !has_stream_owner { reader_buffer.lock().unwrap().extend_from_slice(&bytes); }
                                let _ = event_tx.send(bytes);
                            },
                        },
                    }
                }
            });
        });
        let mut response = HyperResponse::builder();
        if is_connect {
            response = response.status(StatusCode::OK);
        } else {
            response = response
                .status(StatusCode::SWITCHING_PROTOCOLS)
                .header(hyper::header::CONNECTION, "upgrade");
            if let Some(value) = parts.headers.get(hyper::header::UPGRADE) {
                response = response.header(hyper::header::UPGRADE, value);
            }
        }
        return Ok(response
            .body(Full::new(Bytes::new()).boxed())
            .unwrap_or_else(|_| empty()));
    }

    let expect_val = parts
        .headers
        .get(hyper::header::EXPECT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase());
    let expects_continue = expect_val.as_deref() == Some("100-continue");
    let has_other_expect = expect_val.as_deref().is_some_and(|v| v != "100-continue");
    if has_other_expect && !server.borrow().has_listener_str("checkExpectation") {
        return Ok(HyperResponse::builder()
            .status(StatusCode::EXPECTATION_FAILED)
            .header(hyper::header::CONNECTION, "close")
            .header(hyper::header::TRANSFER_ENCODING, "chunked")
            .body(Full::new(Bytes::new()).boxed())
            .unwrap_or_else(|_| empty()));
    }
    let event_name = if expects_continue && server.borrow().has_listener_str("checkContinue") {
        "checkContinue"
    } else if has_other_expect {
        "checkExpectation"
    } else {
        "request"
    };

    let (tx, mut rx) = oneshot::channel();
    let req_value = req.clone().into_value();
    let track_finish =
        lexe_utils::diagnostics::has_subscribers(&ctx, "http.server.response.finish");
    let mut response_inner = ServerResponse::new_internal(
        ResponseSink::Hyper(tx),
        Some(write_tx.clone()),
        parts.method == hyper::Method::HEAD,
        req_value.clone(),
        connection_socket.clone(),
        track_finish.then(|| server.clone().into_value()),
        track_finish,
    );
    response_inner.set_high_water_mark(server.borrow().high_water_mark);
    response_inner.set_perf_start_ms(
        perf::has_observers(perf::rt_key_for_ctx(&ctx), PerfEntryKind::Http)
            .then(time::monotonic_elapsed_ms),
    );
    if max_req > 0 && req_num < max_req {
        let secs = keep_alive_timeout / 1000;
        response_inner.set_default_header("keep-alive", format!("timeout={secs}, max={max_req}"));
    }
    let inject_close_on_wire = max_req > 0 && req_num == max_req;

    let res = match Class::instance(ctx.clone(), response_inner) {
        Ok(v) => v,
        Err(_) => return Ok(empty()),
    };
    pending.replace(Some(res.clone()));
    let check_continue = event_name == "checkContinue";
    let res_value = res.clone().into_value();
    let _ = lexe_utils::diagnostics::publish(&ctx, "http.server.response.created", |ctx| {
        let msg = Object::new(ctx.clone())?;
        msg.set("request", req_value.clone())?;
        msg.set("response", res_value.clone())?;
        Ok(msg)
    });
    let _ = lexe_utils::diagnostics::publish(&ctx, "http.server.request.start", |ctx| {
        let msg = Object::new(ctx.clone())?;
        msg.set("request", req_value.clone())?;
        msg.set("response", res_value.clone())?;
        msg.set("socket", connection_socket.clone())?;
        msg.set("server", server.clone().into_value())?;
        Ok(msg)
    });
    if Server::emit_str(server, &ctx, event_name, vec![req_value, res_value], false).is_err() {
        if ctx.has_exception() {
            let _ = ctx.catch();
        }
        if !res.borrow().is_headers_sent() {
            return Ok(empty());
        }
    }
    drop(http_scope);
    if !res.borrow().headers_sent {
        js_pump.tick(&ctx);
    }

    let finish_hyper = |response: Option<HyperResponse<BoxBody<Bytes, Infallible>>>| {
        if inject_close_on_wire {
            let _ = write_tx.send(WriteCmd::InjectCloseNextHeader);
        }
        response.unwrap_or_else(empty)
    };

    // Polling the request body sends 100 Continue. Respect handlers that
    // explicitly choose a final response instead of calling writeContinue().
    let consume = !check_continue || res.borrow().has_continue_requested();
    let interested = {
        let request = req.borrow();
        request.has_listener_str("data")
            || request.has_listener_str("end")
            || request.has_listener_str("readable")
            || request.flowing == Some(true)
    };
    if consume && (!res.borrow().is_terminal() || interested) {
        let mut reader = Box::pin(read_request_body(
            incoming,
            req,
            body,
            request_timeout,
            max_request_body_size,
        ));
        let mut tick = tokio::time::interval(Duration::from_millis(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                response = &mut rx => {
                    // A streaming response may start before the upload finishes.
                    // Return its head to Hyper while continuing to deliver the
                    // request's data, trailers and end to the same async scope.
                    if !res.borrow().is_terminal() || interested {
                        ctx.spawn_exit_simple(async move {
                            let _ = reader.await;
                            Ok(())
                        });
                    }
                    return Ok(finish_hyper(response.ok()));
                }
                result = &mut reader => {
                    if let Err(status) = result {
                        return Ok(HyperResponse::builder().status(status)
                            .header(hyper::header::CONNECTION, "close")
                            .body(Full::new(Bytes::new()).boxed()).unwrap_or_else(|_| empty()));
                    }
                    break;
                }
                _ = tick.tick() => js_pump.tick(&ctx),
            }
        }
    }
    Ok(finish_hyper(
        await_oneshot_pumping(&ctx, &mut js_pump, rx).await,
    ))
}

async fn read_request_body<'js>(
    incoming: HttpContext<'js>,
    req: Class<'js, IncomingMessage<'js>>,
    mut body: Incoming,
    request_timeout: u64,
    max_size: usize,
) -> std::result::Result<(), StatusCode> {
    let ctx = &incoming.ctx;
    let flow = req.borrow().flow_changed.clone();
    let read = async {
        loop {
            while req.borrow().is_paused() && !req.borrow().is_destroyed() {
                flow.notified().await;
            }
            if req.borrow().is_destroyed() {
                return Ok(());
            }
            let frame = tokio::select! {
                _ = flow.notified() => continue,
                next = body.frame() => next,
            };
            let _scope = incoming
                .enter()
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            let Some(frame) = frame else {
                IncomingMessage::finish_body(&req, ctx);
                return Ok(());
            };
            let frame = frame.map_err(|_| StatusCode::BAD_REQUEST)?;
            if let Some(data) = frame.data_ref() {
                if req.borrow().body_len().saturating_add(data.len()) > max_size {
                    return Err(StatusCode::PAYLOAD_TOO_LARGE);
                }
                IncomingMessage::push_body_chunk(&req, ctx, data);
            } else if let Some(trailers) = frame.trailers_ref() {
                let mut message = req.borrow_mut();
                for (name, value) in trailers {
                    message.push_trailer(name.as_str(), value.to_str().unwrap_or_default().into());
                }
            }
        }
    };
    let result = if request_timeout > 0 {
        tokio::time::timeout(Duration::from_millis(request_timeout), read)
            .await
            .unwrap_or(Err(StatusCode::REQUEST_TIMEOUT))
    } else {
        read.await
    };
    if result.is_err() {
        let _scope = incoming.enter().ok();
        let _ = IncomingMessage::destroy(This(req), ctx.clone(), Opt(None));
    }
    result
}

#[cfg(any(
    feature = "tls-ring",
    feature = "tls-aws-lc",
    feature = "tls-graviola",
    feature = "tls-openssl"
))]
pub(crate) fn handoff_tls_to_http_server<'js>(
    ctx: Ctx<'js>,
    http_server: Value<'js>,
    tls_socket: Class<'js, lexe_tls::tls_socket::TlsSocket<'js>>,
    stream: std::pin::Pin<Box<dyn lexe_tls::http_handoff::AsyncReadWrite + 'static>>,
) -> Result<()> {
    let http = Class::<Server>::from_object(
        http_server
            .as_object()
            .ok_or_else(|| Exception::throw_type(&ctx, "Invalid http.Server"))?,
    )
    .ok_or_else(|| Exception::throw_type(&ctx, "Invalid http.Server"))?;
    // HTTP now owns the stream. The TLS read loop that normally releases
    // its reference will never run for this socket.
    lexe_tls::tls_socket::TlsSocket::js_unref(This(tls_socket.clone()));
    spawn_connection(ctx.clone(), http, tls_socket.into_js(&ctx)?, stream)
}

fn create_http_agent_constructor<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    let factory: Function = ctx.eval(include_str!("http_agent.js"))?;
    factory.call((EventEmitter::add_event_emitter_prototype(ctx)?,))
}

fn set_max_idle_http_parsers(_max: Opt<Value<'_>>) {}

pub struct HttpModule;
impl ModuleDef for HttpModule {
    fn declare(declare: &Declarations) -> Result<()> {
        for name in [
            "createServer",
            "Server",
            "IncomingMessage",
            "OutgoingMessage",
            "ServerResponse",
            "ClientRequest",
            "Agent",
            "globalAgent",
            "METHODS",
            "STATUS_CODES",
            "maxHeaderSize",
            "setMaxIdleHTTPParsers",
            "validateHeaderName",
            "validateHeaderValue",
            // Node 22+ client-side WebSocket and Event classes.
            "WebSocket",
            "CloseEvent",
            "MessageEvent",
            "_connectionListener",
            // Client entrypoints
            "get",
            "request",
            "default",
        ] {
            declare.declare(name)?;
        }
        Ok(())
    }
    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        lexe_buffer::init(ctx)?;
        lexe_events::init(ctx)?;
        export_default(ctx, exports, |default| {
            Class::<Server>::define(default)?;
            Class::<IncomingMessage>::define(default)?;
            Class::<OutgoingMessage>::define(default)?;
            Class::<ServerResponse>::define(default)?;
            // Socket is an implementation detail of upgrade/connect events;
            // Node exposes it from `node:net`, not `node:http`.
            Class::<Socket>::define(&ctx.globals())?;
            // The lazy global reads this exact constructor, including its constants.
            if let Some(proto) = Class::<crate::websocket::WebSocket>::prototype(ctx)? {
                proto.set("CONNECTING", crate::websocket::CONNECTING)?;
                proto.set("OPEN", crate::websocket::OPEN)?;
                proto.set("CLOSING", crate::websocket::CLOSING)?;
                proto.set("CLOSED", crate::websocket::CLOSED)?;
            }
            if let Some(ctor) = Class::<crate::websocket::WebSocket>::create_constructor(ctx)? {
                crate::websocket::WebSocket::add_event_emitter_prototype(ctx)?;
                ctor.set("CONNECTING", crate::websocket::CONNECTING)?;
                ctor.set("OPEN", crate::websocket::OPEN)?;
                ctor.set("CLOSING", crate::websocket::CLOSING)?;
                ctor.set("CLOSED", crate::websocket::CLOSED)?;
                // Node's WebSocket is an EventTarget: handlers are set as
                // `onopen`/`onmessage`/... properties, not through `on()`.
                // Route those onto the emitter the class already has.
                let install: rquickjs::Function = ctx.eval(
                    r#"(function (WebSocketClass) {
  for (const name of ["open", "message", "close", "error"]) {
    const slot = "_on" + name;
    Object.defineProperty(WebSocketClass.prototype, "on" + name, {
      configurable: true,
      enumerable: true,
      get() { return this[slot] || null; },
      set(handler) {
        const previous = this[slot];
        if (typeof previous === "function") this.removeListener(name, previous);
        this[slot] = typeof handler === "function" ? handler : null;
        if (typeof handler === "function") this.on(name, handler);
      },
    });
  }
  return WebSocketClass;
})"#,
                )?;
                let ctor: Value = install.call((ctor,))?;
                default.set("WebSocket", ctor)?;
            }
            Server::add_event_emitter_prototype(ctx)?;
            IncomingMessage::init_prototype(ctx)?;
            crate::init_outgoing::<OutgoingMessage>(ctx)?;
            crate::init_outgoing::<ServerResponse>(ctx)?;
            Socket::add_event_emitter_prototype(ctx)?;
            default.set("createServer", Func::from(create_server))?;
            let agent_ctor = create_http_agent_constructor(ctx)?;
            let global_opts = Object::new(ctx.clone())?;
            global_opts.set("keepAlive", true)?;
            global_opts.set("timeout", 5000)?;
            let global_agent: Value = agent_ctor.call((global_opts,))?;
            default.set("Agent", agent_ctor)?;
            default.set("globalAgent", global_agent)?;
            default.set("METHODS", HTTP_METHODS.to_vec())?;
            default.set("maxHeaderSize", MAX_HEADER_SIZE as u32)?;
            default.set(
                "setMaxIdleHTTPParsers",
                Func::from(set_max_idle_http_parsers),
            )?;
            let status_codes = Object::new(ctx.clone())?;
            for code in 100..=599 {
                if let Ok(status) = StatusCode::from_u16(code) {
                    if let Some(reason) = status.canonical_reason() {
                        status_codes.set(code, reason)?;
                    }
                }
            }
            default.set("STATUS_CODES", status_codes)?;
            default.set("validateHeaderName", Func::from(validate_header_name))?;
            default.set("validateHeaderValue", Func::from(validate_header_value))?;
            let globals = ctx.globals();
            default.set("CloseEvent", globals.get::<_, Value>("CloseEvent")?)?;
            default.set("MessageEvent", globals.get::<_, Value>("MessageEvent")?)?;
            let connection_listener: rquickjs::Function = ctx.eval(
                r#"(function connectionListener(socket) {
  const server = this;
  if (!socket || typeof socket !== "object") return;
  socket.server = server;
  socket._server = server;
  if (server && server.timeout && typeof socket.setTimeout === "function") {
    socket.setTimeout(server.timeout);
  }
})"#,
            )?;
            default.set("_connectionListener", connection_listener)?;
            #[cfg(any(
                feature = "tls-ring",
                feature = "tls-aws-lc",
                feature = "tls-graviola",
                feature = "tls-openssl"
            ))]
            {
                use crate::client_request::{http_get, http_request, ClientRequest};
                Class::<ClientRequest>::define(default)?;
                crate::init_outgoing::<ClientRequest>(ctx)?;
                crate::agent::install_queue(ctx, default, false)?;
                default.set("request", Func::from(http_request))?;
                default.set("get", Func::from(http_get))?;

                let install_has_instance: Function = ctx.eval(
                    "(function (OM, SR, CR) { Object.defineProperty(OM, Symbol.hasInstance, { value(inst) { return inst !== null && typeof inst === 'object' && (OM.prototype.isPrototypeOf(inst) || SR.prototype.isPrototypeOf(inst) || (CR && CR.prototype.isPrototypeOf(inst))); } }); })",
                )?;
                let om: Value = default.get("OutgoingMessage")?;
                let sr: Value = default.get("ServerResponse")?;
                let cr: Value = default.get("ClientRequest")?;
                let _: Value = install_has_instance.call((om, sr, cr))?;
            }
            #[cfg(not(any(
                feature = "tls-ring",
                feature = "tls-aws-lc",
                feature = "tls-graviola",
                feature = "tls-openssl"
            )))]
            {
                let client_stub: rquickjs::Function = ctx.eval(
                    r#"(function(){
  return function httpClientStub() {
    throw new Error("http.get/request client API requires a TLS feature");
  };
})()"#,
                )?;
                default.set("ClientRequest", Value::new_undefined(ctx.clone()))?;
                default.set("get", client_stub.clone())?;
                default.set("request", client_stub)?;

                let install_has_instance: Function = ctx.eval(
                    "(function (OM, SR) { Object.defineProperty(OM, Symbol.hasInstance, { value(inst) { return inst !== null && typeof inst === 'object' && (OM.prototype.isPrototypeOf(inst) || SR.prototype.isPrototypeOf(inst)); } }); })",
                )?;
                let om: Value = default.get("OutgoingMessage")?;
                let sr: Value = default.get("ServerResponse")?;
                let _: Value = install_has_instance.call((om, sr))?;
            }
            Ok(())
        })?;
        Ok(())
    }
}
impl From<HttpModule> for ModuleInfo<HttpModule> {
    fn from(module: HttpModule) -> Self {
        ModuleInfo {
            name: "http",
            module,
        }
    }
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod server_tests;
