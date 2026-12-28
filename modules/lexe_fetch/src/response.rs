// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use super::{
    headers::{Headers, HeadersGuard, HEADERS_KEY_CONTENT_TYPE},
    MIME_TYPE_JSON, MIME_TYPE_TEXT,
};
use crate::body_helpers::{self, consume, BodyFormat, BodyRead};
use either::Either;
use http_body::Body as _;
use http_body_util::BodyExt;
use hyper::{body::Incoming, header::HeaderName};
use lexe_abort::AbortSignal;
use lexe_compression::streaming::StreamingDecoder;
use lexe_stream_web::{
    readable_stream_default_controller_close_stream,
    readable_stream_default_controller_enqueue_value, CancelAlgorithm, PullAlgorithm,
    ReadableStream, ReadableStreamControllerClass,
};
use lexe_url::url_class::URL;
use lexe_utils::{
    mc_oneshot,
    perf::{self, ResourceTimingRecord},
    time,
};
use once_cell::sync::Lazy;
use rquickjs::{
    atom::PredefinedAtom,
    class::{Trace, Tracer},
    function::Opt,
    Class, Coerced, Ctx, Exception, FromJs, IntoJs, JsLifetime, Object, Promise, Result,
    TypedArray, Value,
};
use std::{
    collections::HashMap,
    pin::Pin,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, RwLock,
    },
    task::{Context, Poll, Waker},
    time::Instant,
};

pub struct FetchTiming {
    pub url: String,
    pub fetch_start_ms: f64,
    pub redirect_start_ms: f64,
    pub redirect_end_ms: f64,
    pub request_start_ms: f64,
    pub response_start_ms: f64,
    pub next_hop_protocol: String,
    pub status_code: u16,
    pub header_bytes: u64,
    pub encoded_bytes: AtomicU64,
    pub decoded_bytes: AtomicU64,
    pub emitted: AtomicBool,
}

impl FetchTiming {
    pub fn add_encoded(&self, n: u64) {
        if n > 0 {
            self.encoded_bytes.fetch_add(n, Ordering::AcqRel);
        }
    }

    pub fn add_decoded(&self, n: u64) {
        if n > 0 {
            self.decoded_bytes.fetch_add(n, Ordering::AcqRel);
        }
    }

    pub fn emit_once(&self, ctx: &Ctx<'_>) {
        if self.emitted.swap(true, Ordering::AcqRel) {
            return;
        }
        let end_ms = time::monotonic_elapsed_ms();
        let encoded = self.encoded_bytes.load(Ordering::Acquire);
        let decoded = self.decoded_bytes.load(Ordering::Acquire);
        let transfer_size = encoded.saturating_add(self.header_bytes);
        perf::emit_resource_timing(
            ctx,
            ResourceTimingRecord {
                name: self.url.clone(),
                initiator_type: "fetch".to_string(),
                next_hop_protocol: self.next_hop_protocol.clone(),
                start_time: self.fetch_start_ms,
                duration: (end_ms - self.fetch_start_ms).max(0.0),
                worker_start: 0.0,
                redirect_start: self.redirect_start_ms,
                redirect_end: self.redirect_end_ms,
                fetch_start: self.fetch_start_ms,
                domain_lookup_start: self.fetch_start_ms,
                domain_lookup_end: self.fetch_start_ms,
                connect_start: self.fetch_start_ms,
                connect_end: self.fetch_start_ms,
                secure_connection_start: self.fetch_start_ms,
                request_start: self.request_start_ms,
                response_start: self.response_start_ms,
                response_end: end_ms,
                transfer_size,
                encoded_body_size: encoded,
                decoded_body_size: decoded,
                response_status: self.status_code,
                delivery_type: String::new(),
            },
        );
    }
}

static STATUS_TEXTS: Lazy<HashMap<u16, &'static str>> = Lazy::new(|| {
    let mut map = HashMap::new();
    map.insert(100, "Continue");
    map.insert(101, "Switching Protocols");
    map.insert(102, "Processing");
    map.insert(103, "Early Hints");
    map.insert(200, "OK");
    map.insert(201, "Created");
    map.insert(202, "Accepted");
    map.insert(203, "Non-Authoritative Information");
    map.insert(204, "No Content");
    map.insert(205, "Reset Content");
    map.insert(206, "Partial Content");
    map.insert(207, "Multi-Status");
    map.insert(208, "Already Reported");
    map.insert(226, "IM Used");
    map.insert(300, "Multiple Choices");
    map.insert(301, "Moved Permanently");
    map.insert(302, "Found");
    map.insert(303, "See Other");
    map.insert(304, "Not Modified");
    map.insert(305, "Use Proxy");
    map.insert(307, "Temporary Redirect");
    map.insert(308, "Permanent Redirect");
    map.insert(400, "Bad Request");
    map.insert(401, "Unauthorized");
    map.insert(402, "Payment Required");
    map.insert(403, "Forbidden");
    map.insert(404, "Not Found");
    map.insert(405, "Method Not Allowed");
    map.insert(406, "Not Acceptable");
    map.insert(407, "Proxy Authentication Required");
    map.insert(408, "Request Timeout");
    map.insert(409, "Conflict");
    map.insert(410, "Gone");
    map.insert(411, "Length Required");
    map.insert(412, "Precondition Failed");
    map.insert(413, "Payload Too Large");
    map.insert(414, "URI Too Long");
    map.insert(415, "Unsupported Media Type");
    map.insert(416, "Range Not Satisfiable");
    map.insert(417, "Expectation Failed");
    map.insert(418, "I'm a teapot");
    map.insert(421, "Misdirected Request");
    map.insert(422, "Unprocessable Content");
    map.insert(423, "Locked");
    map.insert(424, "Failed Dependency");
    map.insert(425, "Too Early");
    map.insert(426, "Upgrade Required");
    map.insert(428, "Precondition Required");
    map.insert(429, "Too Many Requests");
    map.insert(431, "Request Header Fields Too Large");
    map.insert(451, "Unavailable For Legal Reasons");
    map.insert(500, "Internal Server Error");
    map.insert(501, "Not Implemented");
    map.insert(502, "Bad Gateway");
    map.insert(503, "Service Unavailable");
    map.insert(504, "Gateway Timeout");
    map.insert(505, "HTTP Version Not Supported");
    map.insert(506, "Variant Also Negotiates");
    map.insert(507, "Insufficient Storage");
    map.insert(508, "Loop Detected");
    map.insert(510, "Not Extended");
    map.insert(511, "Network Authentication Required");

    map
});

/// A validated HTTP status code (200-599 per WHATWG Fetch spec).
#[derive(Clone, Copy)]
struct StatusCode(u16);

impl StatusCode {
    fn is_null_body(self) -> bool {
        matches!(self.0, 204 | 205 | 304)
    }
}

impl<'js> FromJs<'js> for StatusCode {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let code = Coerced::<i32>::from_js(ctx, value)?.0 as u16;
        if !(200..=599).contains(&code) {
            return Err(Exception::throw_range(
                ctx,
                &format!("Invalid status code: {}", code),
            ));
        }
        Ok(Self(code))
    }
}

impl From<StatusCode> for u16 {
    fn from(s: StatusCode) -> u16 {
        s.0
    }
}

enum BodyVariant<'js> {
    /// Raw incoming HTTP body - consumed directly for text()/json()/etc
    Incoming(Arc<RwLock<Option<Incoming>>>, Option<String>), // body + content_encoding
    /// User-provided body value
    Provided(Option<Value<'js>>),
    /// Empty body
    Empty,
}

#[rquickjs::class]
pub struct Response<'js> {
    body: RwLock<BodyVariant<'js>>,
    /// Cached ReadableStream for the body getter (created lazily)
    body_stream: RwLock<Option<Value<'js>>>,
    method: String,
    url: String,
    start: Instant,
    network: bool,
    status: u16,
    status_text: Option<String>,
    redirected: bool,
    headers: Class<'js, Headers>,
    abort_receiver: Option<mc_oneshot::Receiver<Value<'js>>>,
    timing: Option<Arc<FetchTiming>>,
}

impl<'js> Trace<'js> for Response<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        self.headers.trace(tracer);
        if let Ok(body) = self.body.read() {
            if let BodyVariant::Provided(Some(body)) = &*body {
                body.trace(tracer);
            }
        }
        if let Some(stream) = self.body_stream.read().unwrap().as_ref() {
            stream.trace(tracer);
        }
    }
}

unsafe impl<'js> JsLifetime<'js> for Response<'js> {
    type Changed<'to> = Response<'to>;
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> Response<'js> {
    #[qjs(constructor)]
    pub fn new(
        ctx: Ctx<'js>,
        body: Opt<Value<'js>>,
        options: Opt<Option<Object<'js>>>,
    ) -> Result<Self> {
        Self::from_body(ctx, body, options.0.flatten(), MIME_TYPE_TEXT)
    }

    #[qjs(get, enumerable, configurable)]
    pub fn status(&self) -> u64 {
        self.status.into()
    }

    #[qjs(get, enumerable, configurable)]
    pub fn url(&self) -> String {
        self.url.clone()
    }

    #[qjs(get, enumerable, configurable)]
    pub fn ok(&self) -> bool {
        self.status > 199 && self.status < 300
    }

    #[qjs(get, enumerable, configurable)]
    pub fn redirected(&self) -> bool {
        self.redirected
    }

    #[qjs(get, enumerable, configurable)]
    pub fn body(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        // Return cached stream if available
        if let Some(stream) = self.body_stream.read().unwrap().as_ref() {
            return Ok(stream.clone());
        }

        let body_guard = self.body.read().unwrap();
        match &*body_guard {
            BodyVariant::Incoming(incoming, content_encoding) => {
                let incoming = incoming.clone();
                let content_encoding = content_encoding.clone();
                let timing = self.timing.clone();
                drop(body_guard);
                let stream = create_body_stream(
                    &ctx,
                    incoming,
                    content_encoding,
                    timing,
                    self.abort_receiver.clone(),
                )?;
                *self.body_stream.write().unwrap() = Some(stream.clone());
                Ok(stream)
            },
            // Per WHATWG Fetch spec, body should be null for null body responses
            BodyVariant::Empty => Ok(Value::new_null(ctx)),
            BodyVariant::Provided(None) => {
                drop(body_guard);
                let stream = body_helpers::consumed_stream(&ctx)?;
                *self.body_stream.write().unwrap() = Some(stream.clone());
                Ok(stream)
            },
            BodyVariant::Provided(Some(value)) => {
                // If already a ReadableStream, return it directly
                if let Some(stream) = value
                    .as_object()
                    .and_then(Class::<ReadableStream>::from_object)
                {
                    return Ok(stream.into_value());
                }

                // Create a ReadableStream that yields the body data once
                let body_value = value.clone();
                drop(body_guard);

                let stream = crate::body_helpers::create_body_value_stream(&ctx, body_value)?;
                *self.body_stream.write().unwrap() = Some(stream.clone());
                Ok(stream)
            },
        }
    }

    #[qjs(get, enumerable, configurable)]
    fn headers(&self) -> Class<'js, Headers> {
        self.headers.clone()
    }

    #[qjs(get, enumerable, configurable, rename = "type")]
    fn response_type(&self) -> &'js str {
        match &self.status {
            0 => "error",
            _ if self.network => "basic",
            _ => "default",
        }
    }

    #[qjs(prop, configurable, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag() -> &'static str {
        stringify!(Response)
    }

    #[qjs(get, enumerable, configurable)]
    fn status_text(&self) -> String {
        if let Some(text) = &self.status_text {
            return text.to_string();
        }
        STATUS_TEXTS.get(&self.status).unwrap_or(&"").to_string()
    }

    #[qjs(get, enumerable, configurable)]
    fn body_used(&self) -> bool {
        if self.body_stream.read().unwrap().is_some() {
            // The network controller can be prefetching without a reader.
            return body_helpers::is_body_stream_disturbed(&self.body_stream);
        }

        if let Ok(body) = self.body.read() {
            return match &*body {
                BodyVariant::Incoming(incoming, _) => incoming.read().unwrap().is_none(),
                BodyVariant::Provided(value) => crate::body_helpers::provided_body_used(value),
                BodyVariant::Empty => false,
            };
        }
        false
    }

    #[qjs(rename = "text")]
    fn text_js(&self, ctx: Ctx<'js>) -> Result<Promise<'js>> {
        consume(&ctx, self.begin_read(&ctx), BodyFormat::Text)
    }

    #[qjs(rename = "json")]
    fn json_js(&self, ctx: Ctx<'js>) -> Result<Promise<'js>> {
        consume(&ctx, self.begin_read(&ctx), BodyFormat::Json)
    }

    fn array_buffer(&self, ctx: Ctx<'js>) -> Result<Promise<'js>> {
        consume(&ctx, self.begin_read(&ctx), BodyFormat::ArrayBuffer)
    }

    fn bytes(&self, ctx: Ctx<'js>) -> Result<Promise<'js>> {
        consume(&ctx, self.begin_read(&ctx), BodyFormat::Bytes)
    }

    fn blob(&self, ctx: Ctx<'js>) -> Result<Promise<'js>> {
        let mime = self.get_header_value(&ctx, HEADERS_KEY_CONTENT_TYPE)?;
        consume(&ctx, self.begin_read(&ctx), BodyFormat::Blob(mime))
    }

    fn form_data(&self, ctx: Ctx<'js>) -> Result<Promise<'js>> {
        let mime = self.get_header_value(&ctx, HEADERS_KEY_CONTENT_TYPE)?;
        consume(&ctx, self.begin_read(&ctx), BodyFormat::FormData(mime))
    }

    pub(crate) fn clone(&self, ctx: Ctx<'js>) -> Result<Self> {
        // If `response.body` was already created as a ReadableStream, validate
        // that it is neither locked nor disturbed and tee that stream directly.
        let existing_stream = self.body_stream.read().unwrap().clone();
        if let Some(existing_stream) = existing_stream {
            if let Some(stream) = existing_stream
                .as_object()
                .and_then(Class::<ReadableStream>::from_object)
            {
                crate::body_helpers::validate_stream_usable(&ctx, &stream, "clone response")?;
                let (branch1, branch2) = lexe_stream_web::tee_readable_stream(ctx.clone(), stream)?;
                let b1_val = branch1.into_value();
                *self.body.write().unwrap() = BodyVariant::Provided(Some(b1_val.clone()));
                *self.body_stream.write().unwrap() = Some(b1_val);

                return Ok(Self {
                    body: RwLock::new(BodyVariant::Provided(Some(branch2.into_value()))),
                    body_stream: RwLock::new(None),
                    method: self.method.clone(),
                    network: self.network,
                    url: self.url.clone(),
                    start: self.start,
                    status: self.status,
                    status_text: self.status_text.clone(),
                    redirected: self.redirected,
                    headers: Class::<Headers>::instance(ctx, self.headers.borrow().clone())?,
                    abort_receiver: self.abort_receiver.clone(),
                    timing: self.timing.clone(),
                });
            }
        }

        let body = self.body.read().unwrap();
        let cloned_body = match &*body {
            BodyVariant::Incoming(incoming, content_encoding) => {
                // Cannot clone if body has been consumed
                if incoming.read().unwrap().is_none() {
                    return Err(Exception::throw_type(
                        &ctx,
                        "Cannot clone response after body has been used",
                    ));
                }

                // Convert to stream first, then tee
                let stream_val = create_body_stream(
                    &ctx,
                    incoming.clone(),
                    content_encoding.clone(),
                    self.timing.clone(),
                    self.abort_receiver.clone(),
                )?;
                let stream = Class::<ReadableStream>::from_value(&stream_val)?;
                let (branch1, branch2) =
                    lexe_stream_web::tee_readable_stream(ctx.clone(), stream.clone())?;

                // Update self to use branch1
                drop(body);
                let b1_val = branch1.into_value();
                *self.body.write().unwrap() = BodyVariant::Provided(Some(b1_val.clone()));
                *self.body_stream.write().unwrap() = Some(b1_val);

                return Ok(Self {
                    body: RwLock::new(BodyVariant::Provided(Some(branch2.into_value()))),
                    body_stream: RwLock::new(None),
                    method: self.method.clone(),
                    network: self.network,
                    url: self.url.clone(),
                    start: self.start,
                    status: self.status,
                    status_text: self.status_text.clone(),
                    redirected: self.redirected,
                    headers: Class::<Headers>::instance(ctx, self.headers.borrow().clone())?,
                    abort_receiver: self.abort_receiver.clone(),
                    timing: self.timing.clone(),
                });
            },
            BodyVariant::Provided(provided) => {
                let Some(provided) = provided else {
                    return Err(Exception::throw_type(
                        &ctx,
                        "Cannot clone response after body has been used",
                    ));
                };
                // For ReadableStream bodies, use tee() to create two branches
                if let Some(stream) = provided
                    .as_object()
                    .and_then(Class::<ReadableStream>::from_object)
                {
                    crate::body_helpers::validate_stream_usable(&ctx, &stream, "clone response")?;
                    let (branch1, branch2) =
                        lexe_stream_web::tee_readable_stream(ctx.clone(), stream.clone())?;

                    // Update original body to use branch1
                    drop(body);
                    let b1_val = branch1.into_value();
                    *self.body.write().unwrap() = BodyVariant::Provided(Some(b1_val.clone()));
                    *self.body_stream.write().unwrap() = Some(b1_val);

                    return Ok(Self {
                        body: RwLock::new(BodyVariant::Provided(Some(branch2.into_value()))),
                        body_stream: RwLock::new(None),
                        method: self.method.clone(),
                        network: self.network,
                        url: self.url.clone(),
                        start: self.start,
                        status: self.status,
                        status_text: self.status_text.clone(),
                        redirected: self.redirected,
                        headers: Class::<Headers>::instance(ctx, self.headers.borrow().clone())?,
                        abort_receiver: self.abort_receiver.clone(),
                        timing: self.timing.clone(),
                    });
                }
                BodyVariant::Provided(Some(provided.clone()))
            },
            BodyVariant::Empty => BodyVariant::Empty,
        };
        drop(body);

        Ok(Self {
            body: RwLock::new(cloned_body),
            body_stream: RwLock::new(None),
            method: self.method.clone(),
            network: self.network,
            url: self.url.clone(),
            start: self.start,
            status: self.status,
            status_text: self.status_text.clone(),
            redirected: self.redirected,
            headers: Class::<Headers>::instance(ctx, self.headers.borrow().clone())?,
            abort_receiver: self.abort_receiver.clone(),
            timing: self.timing.clone(),
        })
    }

    #[qjs(static)]
    fn error(ctx: Ctx<'js>) -> Result<Self> {
        Ok(Self {
            body: RwLock::new(BodyVariant::Empty),
            body_stream: RwLock::new(None),
            method: "".into(),
            network: false,
            url: "".into(),
            start: Instant::now(),
            status: 0,
            status_text: None,
            redirected: false,
            headers: Class::instance(
                ctx.clone(),
                Headers::from_pairs(vec![], HeadersGuard::Immutable),
            )?,
            abort_receiver: None,
            timing: None,
        })
    }

    #[qjs(static, rename = "json")]
    fn json_static(
        ctx: Ctx<'js>,
        body: Value<'js>,
        options: Opt<Option<Object<'js>>>,
    ) -> Result<Self> {
        let json = ctx
            .json_stringify(body)?
            .ok_or_else(|| Exception::throw_type(&ctx, "Value is not JSON serializable"))?;
        Self::from_body(
            ctx,
            Opt(Some(json.into_value())),
            options.0.flatten(),
            MIME_TYPE_JSON,
        )
    }

    #[qjs(static)]
    fn redirect(
        ctx: Ctx<'js>,
        url: Either<URL<'js>, Coerced<String>>,
        status: Opt<u16>,
    ) -> Result<Self> {
        let status = status.0.unwrap_or(302_u16);

        // Validate redirect status (301, 302, 303, 307, 308 per WHATWG Fetch spec)
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Err(Exception::throw_range(
                &ctx,
                &format!("Invalid redirect status: {}", status),
            ));
        }

        let url = match url {
            Either::Left(url) => url.to_string(),
            Either::Right(url) => url::Url::parse(&url.0)
                .map_err(|_| Exception::throw_type(&ctx, "Invalid redirect URL"))?
                .to_string(),
        };

        let headers =
            Headers::from_pairs(vec![("location".to_owned(), url)], HeadersGuard::Immutable);
        let headers = Class::instance(ctx.clone(), headers)?;

        Ok(Self {
            body: RwLock::new(BodyVariant::Empty),
            body_stream: RwLock::new(None),
            method: "".into(),
            network: false,
            url: "".into(),
            start: Instant::now(),
            status,
            status_text: Some(String::new()),
            redirected: false,
            headers,
            abort_receiver: None,
            timing: None,
        })
    }
}

#[allow(clippy::too_many_arguments)]
impl<'js> Response<'js> {
    pub(crate) fn from_local_url(
        ctx: Ctx<'js>,
        value: Value<'js>,
        options: Object<'js>,
    ) -> Result<Self> {
        let mut response = Self::from_body(ctx, Opt(Some(value)), Some(options), MIME_TYPE_TEXT)?;
        response.network = true;
        response.status_text = None;
        response.headers.borrow_mut().make_immutable();
        Ok(response)
    }

    fn from_body(
        ctx: Ctx<'js>,
        body: Opt<Value<'js>>,
        options: Option<Object<'js>>,
        text_type: &str,
    ) -> Result<Self> {
        let mut url = "".into();
        let mut status: u16 = 200;
        let mut headers = None;
        let mut status_text = Some(String::new());
        let mut abort_receiver = None;
        let mut status_is_null_body = false;

        if let Some(opt) = options {
            if let Some(url_opt) = opt.get("url")? {
                url = url_opt;
            }
            if let Some(status_opt) = opt.get::<_, Option<StatusCode>>("status")? {
                status_is_null_body = status_opt.is_null_body();
                status = status_opt.0;
            }
            if let Some(headers_opt) = opt.get("headers")? {
                headers = Some(Headers::from_value(
                    &ctx,
                    headers_opt,
                    HeadersGuard::Response,
                )?);
            }
            let value: Value = opt.get("statusText")?;
            if !value.is_undefined() {
                let text = Coerced::<String>::from_js(&ctx, value)?.0;
                if !text
                    .chars()
                    .all(|c| matches!(c, '\t' | ' '..='~' | '\u{80}'..='\u{ff}'))
                {
                    return Err(Exception::throw_type(&ctx, "Invalid statusText"));
                }
                status_text = Some(text);
            }

            if let Some(signal) = opt.get::<_, Option<Class<AbortSignal>>>("signal")? {
                abort_receiver = Some(signal.borrow().sender.subscribe())
            }
        }

        let has_body = body
            .0
            .as_ref()
            .is_some_and(|b| !b.is_null() && !b.is_undefined());

        // Null body status check (204, 304 per WHATWG Fetch spec)
        if has_body && status_is_null_body {
            return Err(Exception::throw_type(
                &ctx,
                "Response with null body status cannot have body",
            ));
        }

        let (body, content_type) = match body.0 {
            Some(body) if !body.is_null() && !body.is_undefined() => {
                let (value, mime) = body_helpers::extract_body(&ctx, body, text_type)?;
                (BodyVariant::Provided(Some(value.into_js(&ctx)?)), mime)
            },
            _ => (BodyVariant::Empty, None),
        };

        let mut headers = headers.unwrap_or_default();
        if !headers.has(ctx.clone(), HEADERS_KEY_CONTENT_TYPE.into())? {
            if let Some(value) = content_type {
                headers.set(
                    ctx.clone(),
                    HEADERS_KEY_CONTENT_TYPE.into(),
                    value.into_js(&ctx)?,
                )?;
            }
        }
        let headers = Class::instance(ctx.clone(), headers)?;

        Ok(Self {
            body: RwLock::new(body),
            body_stream: RwLock::new(None),
            method: "GET".into(),
            network: false,
            url,
            start: Instant::now(),
            status,
            status_text,
            redirected: false,
            headers,
            abort_receiver,
            timing: None,
        })
    }

    pub(crate) fn status_text_opt(&self) -> Option<String> {
        self.status_text.clone()
    }

    pub(crate) fn headers_vec(&self, _ctx: &Ctx<'js>) -> Result<Vec<(String, String)>> {
        let headers = self.headers.borrow();
        Ok(headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect())
    }

    pub(crate) fn headers_clone(&self) -> Headers {
        self.headers.borrow().clone()
    }

    pub(crate) async fn consume_body_bytes(
        res_cls: &Class<'js, Response<'js>>,
        ctx: &Ctx<'js>,
    ) -> Result<Option<Vec<u8>>> {
        let read = res_cls.borrow().begin_read(ctx)?;
        read.await
    }

    pub(crate) async fn take_bytes_for_verify(&self, ctx: &Ctx<'js>) -> Result<Option<Vec<u8>>> {
        self.begin_read(ctx)?.await
    }

    pub(crate) fn from_buffered_bytes(
        ctx: Ctx<'js>,
        bytes: &[u8],
        status: u16,
        status_text: Option<String>,
        url: String,
        headers: Headers,
        redirected: bool,
        method: String,
        timing: Option<Arc<FetchTiming>>,
        empty_body: bool,
    ) -> Result<Self> {
        let headers = Class::instance(ctx.clone(), headers)?;
        let body = if empty_body {
            BodyVariant::Empty
        } else {
            let ta = TypedArray::<u8>::new_copy(ctx.clone(), bytes)?.into_value();
            BodyVariant::Provided(Some(ta))
        };
        Ok(Self {
            body: RwLock::new(body),
            body_stream: RwLock::new(None),
            method,
            network: true,
            url,
            start: Instant::now(),
            status,
            status_text,
            redirected,
            headers,
            abort_receiver: None,
            timing,
        })
    }

    pub fn from_incoming(
        ctx: Ctx<'js>,
        response: hyper::Response<Incoming>,
        method: String,
        url: String,
        start: Instant,
        redirected: bool,
        abort_receiver: Option<mc_oneshot::Receiver<Value<'js>>>,
        guard: HeadersGuard,
        timing: Option<Arc<FetchTiming>>,
    ) -> Result<Self> {
        let response_headers = response.headers();

        let mut content_encoding = None;
        if let Some(content_encoding_header) =
            response_headers.get(HeaderName::from_static("content-encoding"))
        {
            if let Ok(content_encoding_header) = content_encoding_header.to_str() {
                content_encoding = Some(content_encoding_header.to_owned())
            }
        }

        let headers = Headers::from_http_headers(response.headers(), guard)?;
        let headers = Class::instance(ctx.clone(), headers)?;

        let status = response.status();
        if StatusCode(status.as_u16()).is_null_body() || method == "HEAD" {
            if let Some(t) = &timing {
                t.emit_once(&ctx);
            }
        }

        Ok(Self {
            body: RwLock::new(
                if StatusCode(status.as_u16()).is_null_body() || method == "HEAD" {
                    BodyVariant::Empty
                } else {
                    BodyVariant::Incoming(
                        Arc::new(RwLock::new(Some(response.into_body()))),
                        content_encoding.clone(),
                    )
                },
            ),
            body_stream: RwLock::new(None),
            method,
            network: true,
            url,
            start,
            status: status.as_u16(),
            status_text: None,
            redirected,
            headers,
            abort_receiver,
            timing,
        })
    }

    fn begin_read(&self, ctx: &Ctx<'js>) -> Result<BodyRead<'js>> {
        if let Some(stream) = self.body_stream.read().unwrap().clone() {
            return body_helpers::read_stream(ctx, &stream);
        }
        let mut body = self.body.write().unwrap();
        match &mut *body {
            BodyVariant::Empty => Ok(Box::pin(std::future::ready(Ok(None)))),
            BodyVariant::Provided(value) => body_helpers::read_provided(ctx, value),
            BodyVariant::Incoming(incoming, encoding) => {
                let data = incoming
                    .write()
                    .unwrap()
                    .take()
                    .ok_or_else(|| Exception::throw_type(ctx, "Already read"))?;
                let encoding = encoding.take();
                let timing = self.timing.clone();
                let abort = self.abort_receiver.clone();
                let ctx = ctx.clone();
                *body = BodyVariant::Provided(None);
                Ok(Box::pin(async move {
                    take_incoming(
                        &ctx,
                        data,
                        encoding.as_deref(),
                        timing.as_deref(),
                        abort.as_ref(),
                    )
                    .await
                }))
            },
        }
    }

    #[cfg(test)]
    pub(crate) async fn text(&self, ctx: Ctx<'js>) -> Result<String> {
        Ok(body_helpers::decode_text(
            self.begin_read(&ctx)?.await?.unwrap_or_default(),
        ))
    }

    fn get_headers(&self, ctx: &Ctx<'js>) -> Result<Headers> {
        Headers::from_value(ctx, self.headers().as_value().clone(), HeadersGuard::None)
    }

    fn get_header_value(&self, ctx: &Ctx<'js>, key: &str) -> Result<Option<String>> {
        Ok(self
            .get_headers(ctx)?
            .iter()
            .find_map(|(k, v)| (k == key).then(|| v.to_string())))
    }
}

/// Consume an incoming HTTP body, decompressing if needed.
async fn take_incoming<'js>(
    ctx: &Ctx<'js>,
    body: Incoming,
    content_encoding: Option<&str>,
    timing: Option<&FetchTiming>,
    abort: Option<&mc_oneshot::Receiver<Value<'js>>>,
) -> Result<Option<Vec<u8>>> {
    // A signal can fire after headers, before the first read or while a
    // read is pending. Prefer it to an already buffered frame.
    let collected = if let Some(abort) = abort {
        tokio::select! {
            biased;
            reason = abort.recv() => return Err(ctx.throw(reason)),
            result = body.collect() => result,
        }
    } else {
        body.collect().await
    }
    .map_err(|e| Exception::throw_type(ctx, &e.to_string()))?;
    let raw = collected.to_bytes();
    if let Some(t) = timing {
        t.add_encoded(raw.len() as u64);
    }
    if let Some(mut dec) = content_encoding.and_then(|enc| StreamingDecoder::new(enc).ok()) {
        let mut decompressed = dec
            .decompress_chunk(&raw)
            .map_err(|e| Exception::throw_type(ctx, &e.to_string()))?;
        let remaining = dec
            .finish()
            .map_err(|e| Exception::throw_type(ctx, &e.to_string()))?;
        if !remaining.is_empty() {
            decompressed.extend_from_slice(&remaining);
        }
        if let Some(t) = timing {
            t.add_decoded(decompressed.len() as u64);
            t.emit_once(ctx);
        }
        return Ok(Some(decompressed));
    }

    let bytes: Vec<u8> = raw.into();
    if let Some(t) = timing {
        t.add_decoded(bytes.len() as u64);
        t.emit_once(ctx);
    }
    Ok(Some(bytes))
}

/// Coalesce immediately available frames without hiding a transport error
/// behind the last successful data frame. Empty decoder output is not EOF.
struct BodyDecoder {
    decoder: Option<StreamingDecoder>,
    pending_error: Option<String>,
}

impl BodyDecoder {
    async fn next(
        &mut self,
        body: &mut Incoming,
        timing: Option<&FetchTiming>,
    ) -> std::result::Result<Option<Vec<u8>>, String> {
        if let Some(error) = self.pending_error.take() {
            return Err(error);
        }
        let mut output = Vec::new();
        loop {
            let frame = if output.is_empty() {
                body.frame().await
            } else {
                // Bound work per pull and allow backpressure between batches.
                if output.len() >= 64 * 1024 {
                    break;
                }
                match Pin::new(&mut *body).poll_frame(&mut Context::from_waker(Waker::noop())) {
                    Poll::Ready(frame) => frame,
                    Poll::Pending => break,
                }
            };
            let result = match frame {
                Some(Ok(frame)) => {
                    let Ok(data) = frame.into_data() else {
                        continue;
                    };
                    if let Some(t) = timing {
                        t.add_encoded(data.len() as u64);
                    }
                    if let Some(decoder) = &mut self.decoder {
                        decoder
                            .decompress_chunk(&data)
                            .map(|bytes| output.extend_from_slice(&bytes))
                            .map_err(|e| e.to_string())
                    } else {
                        output.extend_from_slice(&data);
                        Ok(())
                    }
                },
                Some(Err(error)) => Err(error.to_string()),
                None => {
                    let Some(decoder) = self.decoder.take() else {
                        break;
                    };
                    match decoder.finish() {
                        Ok(bytes) => {
                            output.extend(bytes);
                            break;
                        },
                        Err(error) => Err(error.to_string()),
                    }
                },
            };
            if let Err(error) = result {
                if output.is_empty() {
                    return Err(error);
                }
                self.pending_error = Some(error);
                break;
            }
        }
        if output.is_empty() {
            return Ok(None);
        }
        if let Some(t) = timing {
            t.add_decoded(output.len() as u64);
        }
        Ok(Some(output))
    }
}

fn create_body_stream<'js>(
    ctx: &Ctx<'js>,
    incoming: Arc<RwLock<Option<Incoming>>>,
    content_encoding: Option<String>,
    timing: Option<Arc<FetchTiming>>,
    abort: Option<mc_oneshot::Receiver<Value<'js>>>,
) -> Result<Value<'js>> {
    let decoder = Rc::new(std::cell::RefCell::new(Some(BodyDecoder {
        decoder: content_encoding
            .as_deref()
            .and_then(|enc| StreamingDecoder::new(enc).ok()),
        pending_error: None,
    })));
    let cancelled = Rc::new(tokio::sync::Notify::new());
    let notify = cancelled.clone();
    let cancel = CancelAlgorithm::from_fn(move |reason| {
        notify.notify_one();
        Promise::wrap_future(reason.ctx(), async {})
    });
    // Each pull goes through the stream controller, including reads that
    // complete immediately. Its promise drives both read() and reader.closed.
    let pull = PullAlgorithm::from_fn(
        move |ctx: Ctx<'js>, controller: ReadableStreamControllerClass<'js>| {
            let ReadableStreamControllerClass::ReadableStreamDefaultController(ctrl) = controller
            else {
                return Err(Exception::throw_type(&ctx, "Expected default controller"));
            };
            let (incoming, decoder, cancelled) =
                (incoming.clone(), decoder.clone(), cancelled.clone());
            let (abort, timing) = (abort.clone(), timing.clone());
            let realm = ctx.clone();
            Promise::wrap_future(&ctx, async move {
                let Some(mut body) = incoming.write().unwrap().take() else {
                    return readable_stream_default_controller_close_stream(realm, ctrl);
                };
                let mut state = decoder
                    .borrow_mut()
                    .take()
                    .expect("only one pull can be pending");
                let result = tokio::select! {
                    biased;
                    _ = cancelled.notified() => return Ok(()),
                    reason = async { abort.as_ref().unwrap().recv().await }, if abort.is_some() => {
                        return Err(realm.throw(reason));
                    }
                    next = state.next(&mut body, timing.as_deref()) => next,
                };
                match result {
                    Ok(Some(bytes)) => {
                        *incoming.write().unwrap() = Some(body);
                        *decoder.borrow_mut() = Some(state);
                        let array = TypedArray::<u8>::new(realm.clone(), bytes)?;
                        readable_stream_default_controller_enqueue_value(
                            realm,
                            ctrl,
                            array.into_value(),
                        )
                    },
                    Ok(None) => {
                        if let Some(t) = &timing {
                            t.emit_once(&realm);
                        }
                        readable_stream_default_controller_close_stream(realm, ctrl)
                    },
                    Err(msg) => Err(Exception::throw_type(&realm, &msg)),
                }
            })
        },
    );
    Ok(ReadableStream::from_pull_algorithm(ctx.clone(), pull, cancel)?.into_value())
}

#[cfg(test)]
mod tests {
    use lexe_test::{test_async_with_opts, TestOptions};
    use rquickjs::{CatchResultExt, Class, Function, Object, Promise};
    use wiremock::*;

    use super::*;

    #[tokio::test]
    async fn test_response_stream() {
        let mock_server = MockServer::start().await;
        let welcome_message = "Hello, lexe!";

        Mock::given(matchers::path("some-path/"))
            .respond_with(ResponseTemplate::new(200).set_body_string(welcome_message.to_string()))
            .mount(&mock_server)
            .await;

        test_async_with_opts(
            |ctx| {
                crate::init(&ctx).unwrap();
                Box::pin(async move {
                    let globals = ctx.globals();
                    let run = async {
                        let fetch: Function = globals.get("fetch")?;
                        let options = Object::new(ctx.clone())?;
                        options.set("method", "GET")?;
                        let url = format!("http://{}/some-path/", mock_server.address().clone());

                        let response_promise: Promise = fetch.call((url, options.clone()))?;
                        let response: Class<Response> = response_promise.into_future().await?;
                        let response = response.borrow_mut();

                        let response_text = response.text(ctx.clone()).await?;
                        assert_eq!(response.status(), 200);
                        assert_eq!(response_text, welcome_message);
                        Ok(())
                    };
                    run.await.catch(&ctx).unwrap();
                })
            },
            TestOptions::new().no_pending_jobs(),
        )
        .await;
    }

    #[tokio::test]
    async fn test_response_clone_error() {
        let mock_server = MockServer::start().await;

        Mock::given(matchers::path("some-path/"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Hello".to_string()))
            .mount(&mock_server)
            .await;

        test_async_with_opts(
            |ctx| {
                lexe_stream_web::init(&ctx).unwrap();
                crate::init(&ctx).unwrap();
                Box::pin(async move {
                    let globals = ctx.globals();
                    let run = async {
                        let fetch: Function = globals.get("fetch")?;
                        let options = Object::new(ctx.clone())?;
                        options.set("method", "GET")?;
                        let url = format!("http://{}/some-path/", mock_server.address().clone());

                        let response_promise: Promise = fetch.call((url, options.clone()))?;
                        let response: Class<Response> = response_promise.into_future().await?;
                        let response = response.borrow_mut();

                        // Cloning a response with unconsumed Incoming body should work via tee
                        let cloned = response.clone(ctx.clone())?;
                        let text1 = response.text(ctx.clone()).await?;
                        let text2 = cloned.text(ctx.clone()).await?;
                        assert_eq!(text1, "Hello");
                        assert_eq!(text2, "Hello");

                        // Cloning after body is consumed should fail
                        let clone_result = response.clone(ctx.clone());
                        assert!(clone_result.is_err());
                        Ok(())
                    };
                    run.await.catch(&ctx).unwrap();
                })
            },
            TestOptions::new().no_pending_jobs(),
        )
        .await;
    }

    #[tokio::test]
    async fn test_response_compressed_body_stream() {
        use std::io::Read;

        let mock_server = MockServer::start().await;
        let message = "Hello, compressed stream!";

        let mut gzip_data: Vec<u8> = Vec::new();
        lexe_compression::gz::encoder(
            message.as_bytes(),
            lexe_compression::gz::Compression::default(),
        )
        .read_to_end(&mut gzip_data)
        .unwrap();

        Mock::given(matchers::path("compressed/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .append_header("content-encoding", "gzip")
                    .set_body_raw(gzip_data, "text/plain"),
            )
            .mount(&mock_server)
            .await;

        test_async_with_opts(
            |ctx| {
                lexe_stream_web::init(&ctx).unwrap();
                crate::init(&ctx).unwrap();
                Box::pin(async move {
                    let globals = ctx.globals();
                    let run = async {
                        let fetch: Function = globals.get("fetch")?;
                        let options = Object::new(ctx.clone())?;
                        options.set("method", "GET")?;
                        let url = format!("http://{}/compressed/", mock_server.address().clone());

                        let response_promise: Promise = fetch.call((url, options))?;
                        let response: Class<Response> = response_promise.into_future().await?;
                        let response = response.borrow();

                        // Read via body ReadableStream (not text())
                        let body_stream = response.body(ctx.clone())?;
                        let body_obj = body_stream.as_object().unwrap();
                        let get_reader: Function = body_obj.get("getReader")?;
                        let reader: Object =
                            get_reader.call((rquickjs::function::This(body_obj.clone()),))?;
                        let read_fn: Function = reader.get("read")?;

                        let mut result = Vec::new();
                        loop {
                            let promise: Promise =
                                read_fn.call((rquickjs::function::This(reader.clone()),))?;
                            let chunk: Object = promise.into_future().await?;
                            let done: bool = chunk.get("done").unwrap_or(true);
                            if done {
                                break;
                            }
                            let value: rquickjs::Value = chunk.get("value")?;
                            if let Ok(ta) = rquickjs::TypedArray::<u8>::from_value(value) {
                                if let Some(bytes) = ta.as_bytes() {
                                    result.extend_from_slice(bytes);
                                }
                            }
                        }

                        assert_eq!(String::from_utf8(result).unwrap(), message);
                        Ok(())
                    };
                    run.await.catch(&ctx).unwrap();
                })
            },
            TestOptions::new(),
        )
        .await;
    }

    #[tokio::test]
    async fn test_response_large_body() {
        let mock_server = MockServer::start().await;
        let large_body = vec![b'x'; 1024 * 1024]; // 1MB

        Mock::given(matchers::path("some-path/"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(large_body.clone()))
            .mount(&mock_server)
            .await;

        test_async_with_opts(
            |ctx| {
                crate::init(&ctx).unwrap();
                Box::pin(async move {
                    let globals = ctx.globals();
                    let run = async {
                        let fetch: Function = globals.get("fetch")?;
                        let options = Object::new(ctx.clone())?;
                        options.set("method", "GET")?;
                        let url = format!("http://{}/some-path/", mock_server.address().clone());

                        let response_promise: Promise = fetch.call((url, options.clone()))?;
                        let response: Class<Response> = response_promise.into_future().await?;
                        let response = response.borrow_mut();

                        let response_text = response.text(ctx.clone()).await?;
                        assert_eq!(response.status(), 200);
                        assert_eq!(response_text.as_bytes(), large_body);
                        Ok(())
                    };
                    run.await.catch(&ctx).unwrap();
                })
            },
            TestOptions::new().no_pending_jobs(),
        )
        .await;
    }
}
