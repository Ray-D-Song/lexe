// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use super::{
    fetch::RequestBody,
    headers::{Headers, HeadersGuard, HEADERS_KEY_CONTENT_TYPE},
    MIME_TYPE_TEXT,
};
use crate::body_helpers::{self, consume, BodyFormat, BodyRead};
use lexe_abort::AbortSignal;
use lexe_http::Agent;
use lexe_json::parse::json_parse;
use lexe_stream_web::ReadableStream;
use lexe_utils::{
    object::ObjectExt,
    result::ResultExt,
    string::{usv_string, UsvString},
};
use rquickjs::{
    atom::PredefinedAtom, class::Trace, function::Opt, Class, Coerced, Ctx, Exception, FromJs,
    IntoJs, Null, Object, Promise, Result, Value,
};
use std::sync::RwLock;

#[derive(Clone, Default, PartialEq)]
pub enum RequestMode {
    #[default]
    Cors,
    NoCors,
    SameOrigin,
    Navigate,
}

impl TryFrom<String> for RequestMode {
    type Error = String;

    fn try_from(s: String) -> std::result::Result<Self, Self::Error> {
        Ok(match s.as_str() {
            "cors" => RequestMode::Cors,
            "no-cors" => RequestMode::NoCors,
            "same-origin" => RequestMode::SameOrigin,
            _ => return Err(["Invalid request mode: ", s.as_str()].concat()),
        })
    }
}

impl RequestMode {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Cors => "cors",
            Self::NoCors => "no-cors",
            Self::SameOrigin => "same-origin",
            Self::Navigate => "navigate",
        }
    }
}

pub(crate) fn parse_method(ctx: &Ctx<'_>, method: &str) -> Result<hyper::Method> {
    let normalized = method.to_ascii_uppercase();
    let token = match normalized.as_str() {
        "CONNECT" | "TRACE" | "TRACK" => {
            return Err(Exception::throw_type(ctx, "This method is not allowed."))
        },
        "DELETE" | "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT" => &normalized,
        _ => method,
    };
    hyper::Method::from_bytes(token.as_bytes())
        .map_err(|_| Exception::throw_type(ctx, "Invalid HTTP method"))
}

pub(crate) fn valid_referrer_policy(policy: &str) -> bool {
    matches!(
        policy,
        "" | "no-referrer"
            | "no-referrer-when-downgrade"
            | "same-origin"
            | "origin"
            | "strict-origin"
            | "origin-when-cross-origin"
            | "strict-origin-when-cross-origin"
            | "unsafe-url"
    )
}

pub(crate) fn parse_url(ctx: &Ctx<'_>, input: &str) -> Result<url::Url> {
    let url =
        url::Url::parse(input).map_err(|_| Exception::throw_type(ctx, "Invalid request URL"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Exception::throw_type(
            ctx,
            "Request URL must not include credentials",
        ));
    }
    Ok(url)
}

#[allow(dead_code)]
#[derive(rquickjs::JsLifetime)]
enum BodyVariant<'js> {
    Provided(Option<Value<'js>>),
    Empty,
}

#[derive(Clone, rquickjs::JsLifetime)]
struct RequestPolicy {
    cache: String,
    credentials: String,
    referrer: String,
    referrer_policy: String,
}

#[rquickjs::class]
#[derive(rquickjs::JsLifetime)]
pub struct Request<'js> {
    url: String,
    method: String,
    headers: Option<Class<'js, Headers>>,
    body: RwLock<BodyVariant<'js>>,
    body_stream: RwLock<Option<Value<'js>>>,
    signal: Option<Class<'js, AbortSignal<'js>>>,
    mode: RequestMode,
    redirect: String,
    policy: RequestPolicy,
    integrity: String,
    keepalive: bool,
    agent: Option<Class<'js, Agent>>,
}

impl<'js> Trace<'js> for Request<'js> {
    fn trace<'a>(&self, tracer: rquickjs::class::Tracer<'a, 'js>) {
        self.signal.trace(tracer);
        self.agent.trace(tracer);
        if let Some(headers) = &self.headers {
            headers.trace(tracer);
        }
        let body = self.body.read().unwrap();
        if let BodyVariant::Provided(Some(body)) = &*body {
            body.trace(tracer);
        }
        if let Some(stream) = self.body_stream.read().unwrap().as_ref() {
            stream.trace(tracer);
        }
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> Request<'js> {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'js>, input: Value<'js>, options: Opt<Value<'js>>) -> Result<Self> {
        let mut request = Self {
            url: "".into(),
            method: "GET".into(),
            headers: None,
            body: RwLock::new(BodyVariant::Empty),
            body_stream: RwLock::new(None),
            signal: None,
            mode: RequestMode::Cors,
            redirect: "follow".into(),
            policy: RequestPolicy {
                cache: "default".into(),
                credentials: "same-origin".into(),
                referrer: "about:client".into(),
                referrer_policy: String::new(),
            },
            integrity: String::new(),
            keepalive: false,
            agent: None,
        };

        let mut source = None;
        if let Some(input_request) = input.as_object().and_then(Class::<Request>::from_object) {
            let input_req = input_request.borrow();
            request.url = input_req.url.clone();
            request.method = input_req.method.clone();
            request.mode = input_req.mode.clone();
            request.redirect = input_req.redirect.clone();
            request.policy = input_req.policy.clone();
            request.integrity = input_req.integrity.clone();
            request.keepalive = input_req.keepalive;
            request.signal = input_req.signal.clone();
            request.agent = input_req.agent.clone();
            if let Some(headers) = &input_req.headers {
                request.headers = Some(Class::<Headers>::instance(
                    ctx.clone(),
                    headers.borrow().clone(),
                )?);
            }
            drop(input_req);
            source = Some(input_request);
        } else {
            request.url = parse_url(&ctx, &usv_string(&ctx, &input)?)?.into();
        }
        if let Some(options) = options.0 {
            if let Some(obj) = options.as_object() {
                assign_request(&mut request, ctx.clone(), obj)?;
            }
        }
        if request.mode == RequestMode::NoCors
            && !matches!(request.method.as_str(), "GET" | "HEAD" | "POST")
        {
            return Err(Exception::throw_type(&ctx, "Invalid no-cors method"));
        }
        if request.policy.cache == "only-if-cached" && request.mode != RequestMode::SameOrigin {
            return Err(Exception::throw_type(
                &ctx,
                "only-if-cached requires same-origin mode",
            ));
        }
        // Resolve overrides once before disturbing the input. A used source
        // is still a valid template if the caller supplies a new body.
        if let Some(source) = source {
            if matches!(*request.body.read().unwrap(), BodyVariant::Empty) {
                let input_req = source.borrow();
                if input_req.has_unusable_body() {
                    return Err(Exception::throw_type(
                        &ctx,
                        "Cannot construct Request from a Request with an already used or locked body",
                    ));
                }
                if !matches!(*input_req.body.read().unwrap(), BodyVariant::Empty) {
                    if matches!(request.method.as_str(), "GET" | "HEAD") {
                        return Err(Exception::throw_type(
                            &ctx,
                            "Request with GET/HEAD method cannot have body",
                        ));
                    }
                    // Proxy the source's stream. Moving the cached object would
                    // expose an unlocked alias and change the old body getter.
                    let stream =
                        Class::<ReadableStream>::from_value(&input_req.body(ctx.clone())?)?;
                    let proxy = ReadableStream::proxy(ctx.clone(), stream)?;
                    *request.body.write().unwrap() =
                        BodyVariant::Provided(Some(proxy.into_value()));
                }
            }
        }
        if request.headers.is_none() {
            let headers = Class::instance(ctx, Headers::default())?;
            request.headers = Some(headers);
        }

        Ok(request)
    }

    #[qjs(get, enumerable, configurable)]
    fn url(&self) -> String {
        self.url.clone()
    }

    #[qjs(get, enumerable, configurable)]
    fn method(&self) -> String {
        self.method.clone()
    }

    #[qjs(get, enumerable, configurable)]
    fn headers(&self) -> Option<Class<'js, Headers>> {
        self.headers.clone()
    }

    #[qjs(prop, configurable, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag() -> &'static str {
        stringify!(Request)
    }

    #[qjs(get, enumerable, configurable)]
    fn body(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        // Return cached stream if available
        if let Some(stream) = self.body_stream.read().unwrap().as_ref() {
            return Ok(stream.clone());
        }

        let body_guard = self.body.read().unwrap();
        match &*body_guard {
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
    fn keepalive(&self) -> bool {
        self.keepalive
    }

    #[qjs(get, enumerable, configurable)]
    fn signal(&self) -> Option<Class<'js, AbortSignal<'js>>> {
        self.signal.clone()
    }

    #[qjs(get, enumerable, configurable)]
    fn body_used(&self) -> bool {
        if crate::body_helpers::is_body_stream_disturbed(&self.body_stream) {
            return true;
        }

        let body = self.body.read().unwrap();
        match &*body {
            BodyVariant::Provided(value) => crate::body_helpers::provided_body_used(value),
            BodyVariant::Empty => false,
        }
    }

    #[qjs(get, enumerable, configurable)]
    fn mode(&self) -> &str {
        self.mode.as_str()
    }

    #[qjs(get, enumerable, configurable)]
    fn cache(&self) -> &str {
        &self.policy.cache
    }

    #[qjs(get, enumerable, configurable)]
    fn redirect(&self) -> String {
        self.redirect.clone()
    }

    #[qjs(get, enumerable, configurable)]
    fn credentials(&self) -> &str {
        &self.policy.credentials
    }

    #[qjs(get, enumerable, configurable)]
    fn referrer(&self) -> &str {
        &self.policy.referrer
    }

    #[qjs(get, enumerable, configurable)]
    fn referrer_policy(&self) -> &str {
        &self.policy.referrer_policy
    }

    #[qjs(get, enumerable, configurable)]
    fn destination(&self) -> &'static str {
        ""
    }

    #[qjs(get, enumerable, configurable)]
    fn integrity(&self) -> String {
        self.integrity.clone()
    }

    #[qjs(get, enumerable, configurable)]
    fn duplex(&self) -> &'static str {
        "half"
    }

    // Requests created by script never represent history or reload navigations.
    #[qjs(get, enumerable, configurable)]
    fn is_history_navigation(&self) -> bool {
        false
    }

    #[qjs(get, enumerable, configurable)]
    fn is_reload_navigation(&self) -> bool {
        false
    }

    #[qjs(get)]
    fn agent(&self) -> Option<Class<'js, Agent>> {
        self.agent.clone()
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

    fn clone(&self, ctx: Ctx<'js>) -> Result<Self> {
        if self.has_unusable_body() {
            return Err(Exception::throw_type(
                &ctx,
                "Cannot clone request with a used or locked body",
            ));
        }
        let headers = if let Some(headers) = &self.headers {
            Some(Class::<Headers>::instance(
                ctx.clone(),
                headers.borrow().clone(),
            )?)
        } else {
            None
        };

        // If `request.body` has already been created as a ReadableStream, validate and tee it.
        let existing_stream = self.body_stream.read().unwrap().clone();
        if let Some(existing_stream) = existing_stream {
            if let Some(stream) = existing_stream
                .as_object()
                .and_then(Class::<ReadableStream>::from_object)
            {
                crate::body_helpers::validate_stream_usable(&ctx, &stream, "clone request")?;
                let (branch1, branch2) = lexe_stream_web::tee_readable_stream(ctx.clone(), stream)?;
                let b1_val = branch1.into_value();
                *self.body.write().unwrap() = BodyVariant::Provided(Some(b1_val.clone()));
                *self.body_stream.write().unwrap() = Some(b1_val);

                return Ok(Self {
                    url: self.url.clone(),
                    method: self.method.clone(),
                    headers,
                    body: RwLock::new(BodyVariant::Provided(Some(branch2.into_value()))),
                    body_stream: RwLock::new(None),
                    signal: self.signal.clone(),
                    mode: self.mode.clone(),
                    redirect: self.redirect.clone(),
                    policy: self.policy.clone(),
                    integrity: self.integrity.clone(),
                    keepalive: self.keepalive,
                    agent: self.agent.clone(),
                });
            }
        }

        let body_guard = self.body.read().unwrap();
        let cloned_body = match &*body_guard {
            BodyVariant::Provided(provided) => {
                let Some(provided) = provided else {
                    return Err(Exception::throw_type(
                        &ctx,
                        "Cannot clone request after body has been used",
                    ));
                };
                // For ReadableStream bodies, use tee() to create two branches
                if let Some(stream) = provided
                    .as_object()
                    .and_then(Class::<ReadableStream>::from_object)
                {
                    let (branch1, branch2) =
                        lexe_stream_web::tee_readable_stream(ctx.clone(), stream.clone())?;

                    // Update original body to use branch1
                    drop(body_guard);
                    let b1_val = branch1.into_value();
                    *self.body.write().unwrap() = BodyVariant::Provided(Some(b1_val.clone()));
                    *self.body_stream.write().unwrap() = Some(b1_val);

                    return Ok(Self {
                        url: self.url.clone(),
                        method: self.method.clone(),
                        headers,
                        body: RwLock::new(BodyVariant::Provided(Some(branch2.into_value()))),
                        body_stream: RwLock::new(None),
                        signal: self.signal.clone(),
                        mode: self.mode.clone(),
                        redirect: self.redirect.clone(),
                        policy: self.policy.clone(),
                        integrity: self.integrity.clone(),
                        keepalive: self.keepalive,
                        agent: self.agent.clone(),
                    });
                }
                BodyVariant::Provided(Some(provided.clone()))
            },
            BodyVariant::Empty => BodyVariant::Empty,
        };
        drop(body_guard);

        Ok(Self {
            url: self.url.clone(),
            method: self.method.clone(),
            headers,
            body: RwLock::new(cloned_body),
            body_stream: RwLock::new(None),
            signal: self.signal.clone(),
            mode: self.mode.clone(),
            redirect: self.redirect.clone(),
            policy: self.policy.clone(),
            integrity: self.integrity.clone(),
            keepalive: self.keepalive,
            agent: self.agent.clone(),
        })
    }
}

impl<'js> Request<'js> {
    pub(crate) fn url_string(&self) -> String {
        self.url.clone()
    }

    pub(crate) fn method_string(&self) -> String {
        self.method.clone()
    }

    pub(crate) fn headers_vec(&self, ctx: &Ctx<'js>) -> Result<Vec<(String, String)>> {
        Ok(self
            .get_headers(ctx)?
            .map(|h| {
                h.iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect()
            })
            .unwrap_or_default())
    }

    pub(crate) fn has_unusable_body(&self) -> bool {
        if let Some(stream_val) = self.body_stream.read().unwrap().as_ref() {
            if let Some(stream) = stream_val
                .as_object()
                .and_then(Class::<ReadableStream>::from_object)
            {
                let s = stream.borrow();
                if s.disturbed || s.is_readable_stream_locked() {
                    return true;
                }
            }
        }
        let body = self.body.read().unwrap();
        match &*body {
            BodyVariant::Empty => false,
            BodyVariant::Provided(None) => true,
            BodyVariant::Provided(Some(v)) => {
                if let Some(stream) = v.as_object().and_then(Class::<ReadableStream>::from_object) {
                    let s = stream.borrow();
                    s.disturbed || s.is_readable_stream_locked()
                } else {
                    false
                }
            },
        }
    }

    pub(crate) fn take_body_for_fetch(
        &self,
        ctx: &Ctx<'js>,
        method: &hyper::Method,
    ) -> Result<Option<RequestBody<'js, BodyRead<'js>>>> {
        let source = {
            let body = self.body.read().unwrap();
            match &*body {
                BodyVariant::Empty => return Ok(None),
                BodyVariant::Provided(value) => value
                    .as_ref()
                    .and_then(Value::as_object)
                    .and_then(Class::<ReadableStream>::from_object),
            }
        };
        if matches!(*method, hyper::Method::GET | hyper::Method::HEAD) {
            return Err(Exception::throw_type(
                ctx,
                "Request with GET/HEAD method cannot have body",
            ));
        }
        if self.has_unusable_body() {
            return Err(Exception::throw_type(
                ctx,
                "Cannot execute 'fetch' on a Request with an already used or locked body",
            ));
        }
        // Keep the exposed stream on the original Request. Reading .body
        // before fetch must not turn a replayable body into a one-shot upload.
        Ok(Some(match source {
            Some(stream) => RequestBody::Stream(ReadableStream::proxy(ctx.clone(), stream)?),
            None => RequestBody::Static(self.begin_read(ctx)?),
        }))
    }

    fn begin_read(&self, ctx: &Ctx<'js>) -> Result<BodyRead<'js>> {
        if let Some(stream) = self.body_stream.read().unwrap().clone() {
            return body_helpers::read_stream(ctx, &stream);
        }
        let mut body = self.body.write().unwrap();
        match &mut *body {
            BodyVariant::Empty => Ok(Box::pin(std::future::ready(Ok(None)))),
            BodyVariant::Provided(value) => body_helpers::read_provided(ctx, value),
        }
    }

    pub async fn text(&self, ctx: Ctx<'js>) -> Result<String> {
        Ok(body_helpers::decode_text(
            self.begin_read(&ctx)?.await?.unwrap_or_default(),
        ))
    }

    pub async fn json(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let bytes = self.begin_read(&ctx)?.await?.unwrap_or_default();
        json_parse(&ctx, body_helpers::strip_bom(bytes))
    }

    fn get_headers(&self, ctx: &Ctx<'js>) -> Result<Option<Headers>> {
        self.headers()
            .map(|headers| Headers::from_js(ctx, headers.into_value()))
            .transpose()
            .or_throw(ctx)
    }

    fn get_header_value(&self, ctx: &Ctx<'js>, key: &str) -> Result<Option<String>> {
        Ok(self.get_headers(ctx)?.and_then(|headers| {
            headers
                .iter()
                .find_map(|(k, v)| (k == key).then(|| v.to_string()))
        }))
    }
}

fn assign_request<'js>(request: &mut Request<'js>, ctx: Ctx<'js>, obj: &Object<'js>) -> Result<()> {
    if obj.get_optional::<_, Value>("window")?.is_some() {
        return Err(Exception::throw_type(&ctx, "Request window must be null"));
    }
    if let Some(UsvString(method)) = obj.get_optional("method")? {
        request.method = parse_method(&ctx, &method)?.to_string();
    }
    if let Some(UsvString(mode)) = obj.get_optional("mode")? {
        request.mode =
            RequestMode::try_from(mode).map_err(|msg| Exception::throw_type(&ctx, &msg))?;
    }
    if let Some(UsvString(cache)) = obj.get_optional("cache")? {
        if !matches!(
            cache.as_str(),
            "default" | "no-store" | "reload" | "no-cache" | "force-cache" | "only-if-cached"
        ) {
            return Err(Exception::throw_type(&ctx, "Invalid cache option"));
        }
        request.policy.cache = cache;
    }
    if let Some(redirect) = obj.get_optional::<_, String>("redirect")? {
        if !matches!(redirect.as_str(), "follow" | "manual" | "error") {
            return Err(Exception::throw_type(&ctx, "Invalid redirect option"));
        }
        request.redirect = redirect;
    }
    if let Some(UsvString(credentials)) = obj.get_optional("credentials")? {
        if !matches!(credentials.as_str(), "omit" | "same-origin" | "include") {
            return Err(Exception::throw_type(&ctx, "Invalid credentials option"));
        }
        request.policy.credentials = credentials;
    }
    if let Some(UsvString(referrer)) = obj.get_optional("referrer")? {
        request.policy.referrer = if referrer.is_empty() {
            referrer
        } else {
            url::Url::parse(&referrer)
                .map_err(|_| Exception::throw_type(&ctx, "Invalid referrer URL"))?
                .into()
        };
    }
    if let Some(UsvString(policy)) = obj.get_optional("referrerPolicy")? {
        if !valid_referrer_policy(&policy) {
            return Err(Exception::throw_type(&ctx, "Invalid referrerPolicy option"));
        }
        request.policy.referrer_policy = policy;
    }
    if let Some(integrity) = obj.get_optional::<_, Value>("integrity")? {
        if !integrity.is_undefined() && !integrity.is_null() {
            request.integrity = integrity.get::<Coerced<String>>()?.0;
        }
    }
    let has_duplex_half = match obj.get_optional::<_, Value>("duplex")? {
        Some(duplex_val) if !duplex_val.is_undefined() => {
            let duplex_str = duplex_val.get::<Coerced<String>>()?.0;
            if duplex_str != "half" {
                return Err(Exception::throw_type(
                    &ctx,
                    &format!("Invalid duplex option: {duplex_str}"),
                ));
            }
            true
        },
        _ => false,
    };
    if let Some(keepalive) = obj.get_optional::<_, Value>("keepalive")? {
        request.keepalive = if let Some(b) = keepalive.as_bool() {
            b
        } else if let Some(n) = keepalive.as_number() {
            n != 0.0
        } else {
            false
        }
    }

    if let Some(signal) = obj.get_optional::<_, Value>("signal")? {
        if !signal.is_undefined() && !signal.is_null() {
            let signal = AbortSignal::from_js(&ctx, signal).map_err(|_| {
                Exception::throw_type(
                    &ctx,
                    "Failed to construct 'Request': 'signal' property is not an AbortSignal",
                )
            })?;
            request.signal = Some(Class::instance(ctx.clone(), signal)?);
        }
    }

    let mut content_type: Option<String> = None;

    if let Some(body) = obj.get_optional::<_, Value>("body")? {
        if !body.is_undefined() && !body.is_null() {
            if let "GET" | "HEAD" = request.method.as_str() {
                return Err(Exception::throw_type(
                    &ctx,
                    "Failed to construct 'Request': Request with GET/HEAD method cannot have body.",
                ));
            }

            if body
                .as_object()
                .is_some_and(|obj| obj.instance_of::<ReadableStream>())
            {
                if !has_duplex_half {
                    return Err(Exception::throw_type(&ctx,
                        "Failed to construct 'Request': The duplex option must be specified as 'half' when sending a ReadableStream body."));
                }
                if request.keepalive || request.mode == RequestMode::NoCors {
                    return Err(Exception::throw_type(
                        &ctx,
                        "Invalid streaming request mode",
                    ));
                }
            }
            let (value, mime) = body_helpers::extract_body(&ctx, body, MIME_TYPE_TEXT)?;
            content_type = mime;
            request.body = RwLock::new(BodyVariant::Provided(Some(value.into_js(&ctx)?)));
        }
    }

    let headers = {
        let guard = if request.mode == RequestMode::NoCors {
            HeadersGuard::RequestNoCors
        } else {
            HeadersGuard::Request
        };
        let mut headers = if let Some(value) = obj.get_optional("headers")? {
            Headers::from_value(&ctx, value, guard)?
        } else if let Some(headers) = &request.headers {
            headers.borrow().clone()
        } else {
            Headers::from_value(&ctx, Null.into_js(&ctx)?, guard)?
        };
        if !headers.has(ctx.clone(), HEADERS_KEY_CONTENT_TYPE.into())? {
            if let Some(value) = content_type {
                headers.set(
                    ctx.clone(),
                    HEADERS_KEY_CONTENT_TYPE.into(),
                    value.into_js(&ctx)?,
                )?;
            }
        }
        Class::instance(ctx, headers)?
    };
    request.headers = Some(headers);

    if let Some(agent_opt) = obj.get_optional("agent")? {
        request.agent = Some(agent_opt);
    }

    Ok(())
}
