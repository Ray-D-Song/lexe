// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use std::{
    cell::{Cell, RefCell},
    convert::Infallible,
    sync::Arc,
};

use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full};
use hyper::{
    header::{HeaderName, HeaderValue},
    Method, Request, Uri,
};
use lexe_async_hooks::{NativeAsyncResource, NativeAsyncScope};
use lexe_context::CtxExtension;
use lexe_events::{Emitter, EventEmitter, EventList};
use lexe_net::Socket;
use lexe_timers::{resume_timer_loop_if_idle, IdleTimeout};
use lexe_utils::{
    ctx::next_tick,
    event_loop::{self, EventLoopRef},
    object::ObjectExt,
    perf::{self, PerfEntryKind},
    result::ResultExt,
    time, VERSION,
};
use rquickjs::{
    class::{Trace, Tracer},
    function::{Opt, Rest, This},
    CatchResultExt, Class, Ctx, Exception, Function, IntoJs, JsLifetime, Object, Result, Value,
};
use tokio::sync::Notify;

#[path = "connection.rs"]
pub(crate) mod connection;
use connection::Transport;

#[path = "upload.rs"]
mod upload;
use upload::{Upload, UploadBody};

use crate::{
    headers::{
        header_value_to_list_with_kind, parse_write_or_end_args, reject_write, throw_headers_sent,
        validate_header_name_str, HeaderStore,
    },
    server::{build_incoming_headers_js, IncomingMessage},
    Agent, HyperBodyError, HyperClient,
};

// A peer can close before dispatch, during the write or while Hyper is
// waiting for the response head. All three end a request without a response.
fn peer_closed(mut err: &(dyn std::error::Error + 'static)) -> bool {
    use std::io::ErrorKind;
    loop {
        if let Some(http) = err.downcast_ref::<hyper::Error>() {
            if http.is_incomplete_message() || http.is_closed() || http.is_canceled() {
                return true;
            }
        }
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            return matches!(
                io.kind(),
                ErrorKind::ConnectionReset | ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof
            );
        }
        let Some(cause) = err.source() else {
            return false;
        };
        err = cause;
    }
}

struct ParsedRequest<'js> {
    scheme: String,
    authority: String,
    host: String,
    path: String,
    protocol: String,
    method: Method,
    headers: HeaderStore,
    callback: Option<Function<'js>>,
    client: Transport,
    socket_path: Option<String>,
    timeout_ms: Option<f64>,
    max_headers_count: Value<'js>,
    signal: Option<Value<'js>>,
    agent: Option<Value<'js>>,
    connect_options: Object<'js>,
    allow_reuse: bool,
    high_water_mark: usize,
    tls: bool,
}

pub(crate) fn hyper_client(ctx: &Ctx<'_>) -> Result<HyperClient> {
    match crate::HTTP_CLIENT.as_ref() {
        Ok(client) => Ok(client.clone()),
        Err(err) => Err(Exception::throw_message(ctx, &err.to_string())),
    }
}

pub fn http_request<'js>(
    ctx: Ctx<'js>,
    args: Rest<Value<'js>>,
) -> Result<Class<'js, ClientRequest<'js>>> {
    let parsed = parse_request_args(&ctx, &args, None, "http:")?;
    ClientRequest::start(&ctx, parsed, false)
}

pub fn http_get<'js>(
    ctx: Ctx<'js>,
    args: Rest<Value<'js>>,
) -> Result<Class<'js, ClientRequest<'js>>> {
    let parsed = parse_request_args(&ctx, &args, Some("GET"), "http:")?;
    ClientRequest::start(&ctx, parsed, true)
}

/// `https.get` / `https.request`.
///
/// Node's `https` client defaults to TLS, so an options object without an
/// explicit `protocol` must still produce an `https:` URI. The plain `http`
/// entry points keep their `http:` default.
pub fn https_request<'js>(
    ctx: Ctx<'js>,
    args: Rest<Value<'js>>,
) -> Result<Class<'js, ClientRequest<'js>>> {
    let parsed = parse_request_args(&ctx, &args, None, "https:")?;
    ClientRequest::start(&ctx, parsed, false)
}

pub fn https_get<'js>(
    ctx: Ctx<'js>,
    args: Rest<Value<'js>>,
) -> Result<Class<'js, ClientRequest<'js>>> {
    let parsed = parse_request_args(&ctx, &args, Some("GET"), "https:")?;
    ClientRequest::start(&ctx, parsed, true)
}

fn parse_port_value(val: &Value<'_>) -> Option<u16> {
    if let Some(n) = val.as_number() {
        if n.is_finite() && (0.0..=65535.0).contains(&n) {
            return Some(n as u16);
        }
    }
    if let Some(s) = val.as_string() {
        if let Ok(text) = s.to_string() {
            if let Ok(p) = text.trim().parse::<u16>() {
                return Some(p);
            }
        }
    }
    None
}

fn split_host_and_port(host: &str) -> (String, Option<u16>) {
    if let Some(rest) = host.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let addr = &rest[..end];
            let after = &rest[end + 1..];
            let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
            return (addr.to_string(), port);
        }
    }
    if let Some((h, p)) = host.rsplit_once(':') {
        if !h.contains(':') {
            if let Ok(port) = p.parse::<u16>() {
                return (h.to_string(), Some(port));
            }
        }
    }
    (host.to_string(), None)
}

fn format_authority_host(hostname: &str) -> String {
    if hostname.contains(':') && !hostname.starts_with('[') {
        format!("[{hostname}]")
    } else {
        hostname.to_string()
    }
}

fn parse_request_args<'js>(
    ctx: &Ctx<'js>,
    args: &Rest<Value<'js>>,
    force_method: Option<&str>,
    default_protocol: &str,
) -> Result<ParsedRequest<'js>> {
    let mut url = None;
    let mut options: Option<Object<'js>> = None;
    let mut callback: Option<Function<'js>> = None;

    for value in &args.0 {
        if let Some(cb) = value.as_function() {
            callback = Some(cb.clone());
        } else if value.is_string() && url.is_none() {
            url = Some(lexe_url::url_class::URL::new(
                ctx.clone(),
                Opt(Some(value.clone())),
                Opt(None),
            )?);
        } else if let Some(obj) = value.as_object() {
            // url.parse() results and spreads are options, including method,
            // headers and decoded auth, even if they have href and hostname.
            if let Some(instance) = obj.as_class::<lexe_url::url_class::URL>() {
                url = Some(instance.borrow().clone());
            } else {
                options = Some(obj.clone());
            }
        }
    }

    let mut parsed_url: Option<Uri> = None;
    let mut url_auth = None;
    if let Some(url) = url {
        let username = url.username();
        let password = url.password();
        if !username.is_empty() || !password.is_empty() {
            url_auth = Some(
                lexe_url::percent_decode(&format!("{username}:{password}"))
                    .ok_or_else(|| Exception::throw_type(ctx, "URI malformed"))?,
            );
        }
        // The request target never includes userinfo or a URL fragment.
        let target = format!(
            "{}//{}{}{}",
            url.protocol(),
            url.host(),
            url.pathname(),
            url.search()
        );
        parsed_url = Some(
            target
                .parse()
                .map_err(|_| Exception::throw_type(ctx, "Invalid URL"))?,
        );
    }

    let mut method = force_method
        .map(str::to_string)
        .or_else(|| {
            options
                .as_ref()
                .and_then(|o| o.get_optional::<_, String>("method").ok().flatten())
        })
        .unwrap_or_else(|| "GET".into());
    method.make_ascii_uppercase();
    let method = Method::from_bytes(method.as_bytes())
        .map_err(|_| Exception::throw_type(ctx, "Invalid HTTP method"))?;

    let protocol = options
        .as_ref()
        .and_then(|o| o.get_optional::<_, String>("protocol").ok().flatten())
        .or_else(|| {
            parsed_url
                .as_ref()
                .and_then(|u| u.scheme_str().map(|s| format!("{s}:")))
        })
        .unwrap_or_else(|| default_protocol.to_string());
    if protocol != default_protocol {
        let err = Exception::from_message(
            ctx.clone(),
            &format!("Protocol \"{protocol}\" not supported. Expected \"{default_protocol}\""),
        )?;
        err.set("code", "ERR_INVALID_PROTOCOL")?;
        return Err(ctx.throw(err.into_value()));
    }
    let scheme = protocol.trim_end_matches(':').to_string();
    let default_port: u16 = if scheme == "https" { 443 } else { 80 };

    let mut port: Option<u16> = options
        .as_ref()
        .and_then(|o| o.get_optional::<_, Value>("port").ok().flatten())
        .and_then(|v| parse_port_value(&v));
    if port.is_none() {
        if let Some(u) = parsed_url.as_ref() {
            port = u.port_u16();
        }
    }

    let raw_host_opt = options
        .as_ref()
        .and_then(|o| o.get_optional::<_, String>("hostname").ok().flatten())
        .or_else(|| {
            options
                .as_ref()
                .and_then(|o| o.get_optional::<_, String>("host").ok().flatten())
        })
        .or_else(|| {
            parsed_url
                .as_ref()
                .and_then(|u| u.host().map(str::to_string))
        });

    let (hostname, host_port) = match raw_host_opt {
        Some(h) if !h.is_empty() => split_host_and_port(&h),
        _ => ("localhost".to_string(), None),
    };
    let port = port.or(host_port).unwrap_or(default_port);

    let path = options
        .as_ref()
        .and_then(|o| o.get_optional::<_, String>("path").ok().flatten())
        .or_else(|| {
            parsed_url
                .as_ref()
                .and_then(|u| u.path_and_query().map(|pq| pq.as_str().to_string()))
        })
        .unwrap_or_else(|| "/".to_string());
    let path = if method != Method::CONNECT && !path.starts_with('/') {
        format!("/{path}")
    } else {
        path
    };

    let formatted_host = format_authority_host(&hostname);
    let authority = format!("{formatted_host}:{port}");
    let default_host_header = if port == default_port {
        formatted_host.clone()
    } else {
        format!("{formatted_host}:{port}")
    };

    let mut headers = HeaderStore::default();
    if let Some(opts) = &options {
        if let Some(hdrs) = opts.get_optional::<_, Object>("headers")? {
            if let Some(raw) = hdrs.as_array() {
                headers.append_raw(ctx, raw)?;
            } else {
                for key in hdrs.keys::<String>() {
                    let key = key?;
                    validate_header_name_str(ctx, &key)?;
                    let value: Value = hdrs.get(&key)?;
                    let (values, is_array) = header_value_to_list_with_kind(ctx, &key, value)?;
                    headers.set(&key, values, is_array);
                }
            }
        }
    }
    if !headers.has("host") {
        headers.set("host", vec![default_host_header], false);
    }
    let auth = options
        .as_ref()
        .and_then(|o| o.get_optional::<_, String>("auth").ok().flatten())
        .or(url_auth);
    if let Some(auth) = auth {
        if !auth.is_empty() && !headers.has("authorization") {
            let token = lexe_encoding::bytes_to_b64_string(auth.as_bytes());
            headers.set("authorization", vec![format!("Basic {token}")], false);
        }
    }

    let socket_path = options
        .as_ref()
        .and_then(|o| o.get_optional::<_, String>("socketPath").ok().flatten());
    let timeout_ms = options
        .as_ref()
        .and_then(|o| o.get_optional::<_, f64>("timeout").ok().flatten())
        .filter(|n| n.is_finite() && *n > 0.0);
    let max_headers_count = options
        .as_ref()
        .and_then(|o| o.get_optional::<_, Value>("maxHeadersCount").ok().flatten())
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| Value::new_null(ctx.clone()));
    let signal = options
        .as_ref()
        .and_then(|o| o.get_optional::<_, Value>("signal").ok().flatten())
        .filter(|v| !v.is_undefined() && !v.is_null());

    let tls = parse_request_tls_options(ctx, options.as_ref())?;
    let agent_tls = extract_agent(options.as_ref());
    // A request-specific TLS policy must run on the same connection that
    // carries the request. Use tls.connect for identity callbacks and SNI.
    let identity_options = [
        "servername",
        "checkServerIdentity",
        "secureContext",
        "cert",
        "key",
    ];
    let custom_identity = |opts: &Object| -> Result<bool> {
        for key in identity_options {
            if opts.contains_key(key)? {
                return Ok(true);
            }
        }
        Ok(false)
    };
    let custom_identity = scheme == "https"
        && (options
            .as_ref()
            .map(&custom_identity)
            .transpose()?
            .unwrap_or(false)
            || agent_tls
                .as_ref()
                .map(|a| custom_identity(&a.get::<_, Object>("options")?))
                .transpose()?
                .unwrap_or(false));
    let multiplexed = scheme == "https"
        && !custom_identity
        && matches!(crate::get_http_version(), crate::HttpVersion::Http2);
    // Never reuse a socket across request-specific TLS verification settings.
    let allow_reuse = tls.is_none() && !multiplexed && !custom_identity;
    let client = if let Some(path) = &socket_path {
        Transport::Unix(path.clone())
    } else if multiplexed {
        Transport::Multiplexed(if let Some(tls) = tls {
            crate::build_client_for_request(ctx, tls)?
        } else if let Some(agent) = agent_tls {
            agent.borrow().client(ctx)?
        } else {
            hyper_client(ctx)?
        })
    } else if scheme == "https" {
        let connector = if let Some(tls) = tls {
            crate::connector_for_request(ctx, tls, false)?
        } else if let Some(connector) = agent_tls.and_then(|a| a.borrow().connector()) {
            connector
        } else {
            crate::HTTPS_CONNECTOR
                .as_ref()
                .map_err(|e| Exception::throw_message(ctx, &e.to_string()))?
                .clone()
        };
        Transport::Https(connector)
    } else if scheme == "http" {
        Transport::Http
    } else {
        return Err(Exception::throw_type(ctx, "Unsupported URL protocol"));
    };

    let agent = options.as_ref().map(|o| o.get("agent")).transpose()?;
    let high_water_mark = options
        .as_ref()
        .map(|o| o.get_optional::<_, usize>("highWaterMark"))
        .transpose()?
        .flatten()
        .unwrap_or(crate::server::DEFAULT_HIGH_WATER_MARK);
    let connect_options = Object::new(ctx.clone())?;
    connect_options.set("host", hostname.to_ascii_lowercase())?;
    connect_options.set("port", port)?;
    if custom_identity {
        connect_options.set(
            rquickjs::Symbol::new_global(ctx.clone(), "lexe.http.tlsHandshake")?,
            true,
        )?;
    }
    if let Some(options) = options {
        for key in [
            "localAddress",
            "localPort",
            "family",
            "socketPath",
            "lookup",
            "hints",
            "createConnection",
            "servername",
            "checkServerIdentity",
            "secureContext",
            "allowPartialTrustChain",
            "rejectUnauthorized",
            "ca",
            "cert",
            "key",
            "ALPNProtocols",
        ] {
            if let Some(value) = options.get_optional::<_, Value>(key)? {
                connect_options.set(key, value)?;
            }
        }
    }
    Ok(ParsedRequest {
        agent,
        connect_options,
        allow_reuse,
        high_water_mark,
        tls: default_protocol == "https:",
        scheme,
        authority,
        host: hostname,
        path,
        protocol,
        method,
        headers,
        callback,
        client,
        socket_path,
        timeout_ms,
        max_headers_count,
        signal,
    })
}

fn extract_agent<'js>(options: Option<&Object<'js>>) -> Option<Class<'js, Agent>> {
    let opts = options?;
    let agent_val: Value = opts.get_optional("agent").ok().flatten()?;
    let obj = agent_val.as_object()?;
    Class::<Agent>::from_object(obj)
}

pub struct RequestTlsOptions {
    pub reject_unauthorized: Option<bool>,
    pub ca: Option<Vec<Vec<u8>>>,
    pub allow_partial_trust_chain: bool,
}

fn parse_request_tls_options<'js>(
    ctx: &Ctx<'js>,
    options: Option<&Object<'js>>,
) -> Result<Option<RequestTlsOptions>> {
    let Some(options) = options else {
        return Ok(None);
    };
    let reject_unauthorized: Option<bool> = options.get_optional("rejectUnauthorized")?;
    let ca = match options.get_optional::<_, Value>("ca")? {
        Some(value) if !value.is_undefined() && !value.is_null() => {
            Some(pem_list_from_value(ctx, value)?)
        },
        _ => None,
    };
    let allow_partial_trust_chain = options
        .get_optional("allowPartialTrustChain")?
        .unwrap_or(false);
    if reject_unauthorized.is_none() && ca.is_none() && !allow_partial_trust_chain {
        return Ok(None);
    }
    Ok(Some(RequestTlsOptions {
        reject_unauthorized,
        ca,
        allow_partial_trust_chain,
    }))
}

/// Accept the forms Node accepts for `ca`: a string, a Buffer, or an array of
/// either.
fn pem_list_from_value<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Vec<Vec<u8>>> {
    if value.is_array() {
        let array = value.as_array().expect("array");
        let mut out = Vec::with_capacity(array.len());
        for item in array.iter::<Value>() {
            out.push(pem_bytes_from_value(ctx, item?)?);
        }
        return Ok(out);
    }
    Ok(vec![pem_bytes_from_value(ctx, value)?])
}

fn pem_bytes_from_value<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Vec<u8>> {
    if let Some(string) = value.as_string() {
        return Ok(string.to_string()?.into_bytes());
    }
    lexe_utils::bytes::ObjectBytes::from(ctx, &value)?.into_bytes(ctx)
}

#[rquickjs::class]
pub struct ClientRequest<'js> {
    emitter: EventEmitter<'js>,
    socket: RefCell<Value<'js>>,
    max_headers_count: RefCell<Value<'js>>,
    client: Transport,
    socket_path: Option<String>,
    scheme: String,
    authority: String,
    host: String,
    protocol: String,
    path: RefCell<String>,
    method: RefCell<Method>,
    headers: RefCell<HeaderStore>,
    upload: Arc<Upload>,
    high_water_mark: usize,
    ready: Arc<Notify>,
    release: RefCell<Option<Function<'js>>>,
    resource: Cell<Option<NativeAsyncResource>>,
    response: RefCell<Option<Class<'js, IncomingMessage<'js>>>>,
    dispatched: Cell<bool>,
    headers_sent: Cell<bool>,
    ended: Cell<bool>,
    writable_finished: Cell<bool>,
    /// Node exposes these as plain booleans on the request. `aborted` is only
    /// set by `abort()`; `destroy()` leaves it `false`.
    aborted: Cell<bool>,
    cancelled: Cell<bool>,
    destroyed: Cell<bool>,
    /// Set once the response finished normally, so a late `destroy()` is a
    /// no-op like Node's.
    completed: Cell<bool>,
    reused_socket: Cell<bool>,
    reusable: Cell<bool>,
    pending_no_delay: Cell<Option<bool>>,
    pending_keep_alive: Cell<Option<(bool, u64)>>,
    idle: IdleTimeout,
    timeout_ms: Cell<Option<f64>>,
    assigned: Cell<bool>,
    /// Fires when `destroy()`/`abort()` runs, so an in-flight hyper request is
    /// actually dropped instead of holding the loop reference until it settles.
    cancel: Arc<tokio::sync::Notify>,
    loop_ref: Arc<EventLoopRef>,
}

unsafe impl<'js> JsLifetime<'js> for ClientRequest<'js> {
    type Changed<'to> = ClientRequest<'to>;
}

impl<'js> Trace<'js> for ClientRequest<'js> {
    fn trace<'a>(&self, t: Tracer<'a, 'js>) {
        self.emitter.trace(t);
        self.socket.borrow().trace(t);
        self.max_headers_count.borrow().trace(t);
        self.release.borrow().trace(t);
        self.response.borrow().trace(t);
    }
}

impl<'js> Emitter<'js> for ClientRequest<'js> {
    fn get_event_list(&self) -> Arc<std::sync::RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }
}

impl<'js> ClientRequest<'js> {
    fn start(
        ctx: &Ctx<'js>,
        parsed: ParsedRequest<'js>,
        auto_end: bool,
    ) -> Result<Class<'js, Self>> {
        let rt_ptr = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        let rt_key = lexe_utils::event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
        let loop_ref = EventLoopRef::new_referenced(rt_key);

        let instance = Class::instance(
            ctx.clone(),
            Self {
                emitter: EventEmitter::new(),
                socket: RefCell::new(Value::new_null(ctx.clone())),
                max_headers_count: RefCell::new(parsed.max_headers_count),
                client: parsed.client,
                socket_path: parsed.socket_path,
                scheme: parsed.scheme,
                authority: parsed.authority,
                host: parsed.host,
                protocol: parsed.protocol,
                path: RefCell::new(parsed.path),
                method: RefCell::new(parsed.method),
                headers: RefCell::new(parsed.headers),
                upload: Arc::default(),
                high_water_mark: parsed.high_water_mark,
                ready: Arc::default(),
                release: RefCell::new(None),
                resource: Cell::new(None),
                response: RefCell::new(None),
                dispatched: Cell::new(false),
                headers_sent: Cell::new(false),
                ended: Cell::new(false),
                writable_finished: Cell::new(false),
                aborted: Cell::new(false),
                cancelled: Cell::new(false),
                destroyed: Cell::new(false),
                completed: Cell::new(false),
                reused_socket: Cell::new(false),
                reusable: Cell::new(false),
                pending_no_delay: Cell::new(None),
                pending_keep_alive: Cell::new(None),
                idle: IdleTimeout::default(),
                timeout_ms: Cell::new(parsed.timeout_ms),
                assigned: Cell::new(false),
                cancel: Arc::new(tokio::sync::Notify::new()),
                loop_ref,
            },
        )?;

        let resource =
            NativeAsyncResource::new(ctx, instance.clone().into_inner(), "HTTPCLIENTREQUEST")?;
        instance.borrow().resource.set(Some(resource));
        let (wait, release) = crate::agent::queue_request(
            ctx,
            parsed.tls,
            parsed.agent,
            parsed.connect_options,
            instance.clone().into_inner(),
            parsed.signal,
            parsed.allow_reuse,
        )?;
        *instance.borrow().release.borrow_mut() = release;

        if let Some(cb) = parsed.callback {
            Self::add_event_listener_str(instance.clone(), ctx, "response", cb, false, false)?;
        }

        let _ = lexe_utils::diagnostics::publish(ctx, "http.client.request.created", |ctx| {
            let msg = Object::new(ctx.clone())?;
            msg.set("request", instance.clone().into_value())?;
            Ok(msg)
        });

        // Emit `'socket'` asynchronously (so sync `.on("socket", ...)` hooks catch it).
        let sock_req = instance.clone();
        let sock_ctx = ctx.clone();
        ctx.spawn_exit_simple(async move {
            if let Some(wait) = wait {
                wait.into_future::<()>().await?;
            } else {
                tokio::task::yield_now().await;
            }
            Self::prepare_socket(&sock_req, &sock_ctx).await
        });

        // An Expect client may wait for the peer before supplying any body.
        // Flush the headers now so both sides cannot wait for the other.
        if instance.borrow().headers.borrow().has("expect") {
            Self::start_dispatch(&instance, ctx, None);
        }
        if auto_end {
            ClientRequest::end(This(instance.clone()), ctx.clone(), Rest(Vec::new()))?;
        }

        Ok(instance)
    }

    async fn prepare_socket(this: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        if this.borrow().destroyed.get() {
            return Ok(());
        }
        {
            let _scope = Self::enter(this, ctx)?;
            Self::emit_assigned_socket(this, ctx)?;
        }
        let (client, socket, mut uri, cancel) = {
            let req = this.borrow();
            if req.destroyed.get() {
                return Ok(());
            }
            if req.reused_socket.get() || matches!(req.client, Transport::Multiplexed(_)) {
                req.ready.notify_one();
                return Ok(());
            }
            let socket = Class::<Socket>::from_value(&req.socket.borrow())?;
            (
                req.client.clone(),
                socket,
                req.current_uri(ctx)?,
                req.cancel.clone(),
            )
        };
        // User DNS hooks and custom socket factories own the wait for their
        // callbacks. While it is outstanding there may be no native handle.
        let hook = rquickjs::Symbol::new_global(ctx.clone(), "lexe.http.prepare")?;
        let mut adopted = None;
        if let Some(prepare) = socket.get_optional::<_, Function>(hook.clone())? {
            socket.remove(hook)?;
            let pending: rquickjs::Promise = prepare.call(())?;
            // A TLS failure releases the transport before the handshake
            // promise rejects. Hold the request alive to deliver that error.
            let tls = matches!(client, Transport::Https(_));
            if !tls {
                this.borrow().loop_ref.unreference();
            }
            let result = tokio::select! {
                biased;
                _ = cancel.notified() => return Ok(()),
                result = pending.into_future::<Option<Value>>() => result,
                _ = async {
                    // Let synchronous callbacks and nextTick jobs settle before checking liveness.
                    tokio::task::yield_now().await;
                    let handle = this.borrow().loop_ref.clone();
                    event_loop::wait_until_io_unref(handle).await;
                }, if !tls => {
                    this.borrow().destroyed.set(true);
                    this.borrow().ready.notify_one();
                    return Self::release(this, ctx);
                },
            };
            this.borrow().loop_ref.reference();
            match result {
                Ok(Some(value)) if value.is_object() => {
                    adopted = Some(connection::Handoff::Tls(Class::from_value(&value)?));
                },
                Ok(Some(value)) => {
                    let address = value
                        .as_string()
                        .ok_or_else(|| Exception::throw_type(ctx, "Invalid lookup address"))?
                        .to_string()?;
                    let ip = address
                        .parse::<std::net::IpAddr>()
                        .map_err(|_| Exception::throw_type(ctx, "Invalid lookup address"))?;
                    let authority = std::net::SocketAddr::new(ip, uri.port_u16().unwrap_or(80));
                    uri = Uri::builder()
                        .scheme("http")
                        .authority(authority.to_string())
                        .path_and_query("/")
                        .build()
                        .or_throw(ctx)?;
                },
                Ok(None) => adopted = Some(connection::Handoff::Plain),
                Err(rquickjs::Error::Exception) => {
                    return teardown(this.clone(), ctx, Some(ctx.catch()))
                },
                Err(err) => return Err(err),
            }
        }
        let already_connected = matches!(adopted, Some(connection::Handoff::Plain));
        // A caller may wait for `connect` before making the first write.
        let result = tokio::select! {
            biased;
            _ = cancel.notified() => return Ok(()),
            result = client.prepare(ctx, &socket, uri, adopted) => result,
        };
        if let Err(err) = result {
            let error = Exception::from_message(ctx.clone(), &err.to_string())?;
            let mut cause = err.source();
            while let Some(source) = cause {
                if let Some(io) = source.downcast_ref::<std::io::Error>() {
                    match io.kind() {
                        std::io::ErrorKind::ConnectionRefused => {
                            error.set("code", "ECONNREFUSED")?
                        },
                        std::io::ErrorKind::TimedOut => error.set("code", "ETIMEDOUT")?,
                        std::io::ErrorKind::ConnectionReset => error.set("code", "ECONNRESET")?,
                        _ => (),
                    }
                    break;
                }
                cause = source.source();
            }
            return teardown(this.clone(), ctx, Some(error.into_value()));
        }
        let _scope = Self::enter(this, ctx)?;
        this.borrow().idle.touch();
        this.borrow().ready.notify_one();
        if already_connected {
            return Ok(());
        }
        Socket::emit_str(socket, ctx, "connect", vec![], false)
    }

    fn enter(this: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<Option<NativeAsyncScope<'js>>> {
        let resource = this.borrow().resource.get();
        resource
            .map(|r| r.enter(ctx, this.clone().into_inner()))
            .transpose()
    }

    fn release(this: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        let (slot, resource) = {
            let req = this.borrow();
            req.loop_ref.unreference();
            req.idle.cancel();
            req.upload.finish(true);
            req.response.borrow_mut().take();
            let slot = req.release.borrow_mut().take();
            (slot, req.resource.take())
        };
        if let Some(r) = resource {
            r.destroy(ctx);
        }
        if let Some(slot) = slot {
            let reusable = this.borrow().reusable.get();
            slot.call::<_, ()>((reusable,))?;
        }
        Ok(())
    }

    fn emit_assigned_socket(this: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        let (destroyed, socket_val, no_delay, keep_alive) = {
            let borrow = this.borrow();
            let res = (
                borrow.destroyed.get(),
                borrow.socket.borrow().clone(),
                borrow.pending_no_delay.take(),
                borrow.pending_keep_alive.take(),
            );
            res
        };
        if destroyed {
            return Ok(());
        }
        if let Some(obj) = socket_val.as_object() {
            if let Some(sock_cls) = Class::<Socket>::from_object(obj) {
                if let Some(nd) = no_delay {
                    let _ =
                        Socket::set_no_delay(This(sock_cls.clone()), ctx.clone(), Opt(Some(nd)));
                }
                if let Some((enable, delay)) = keep_alive {
                    let _ = Socket::set_keep_alive(
                        This(sock_cls),
                        ctx.clone(),
                        Opt(Some(Value::new_bool(ctx.clone(), enable))),
                        Opt(Some(delay.into_js(ctx)?)),
                    );
                }
            }
        }
        this.borrow().assigned.set(true);
        let ms = this
            .borrow()
            .timeout_ms
            .get()
            .or_else(|| socket_val.as_object()?.get::<_, f64>("timeout").ok());
        if let Some(ms) = ms {
            Self::arm_timeout(this, ctx, ms)?;
        }
        Self::emit_str(this.clone(), ctx, "socket", vec![socket_val], false)?;
        Ok(())
    }

    pub(crate) fn assign_socket(
        ctx: Ctx<'js>,
        req: Class<'js, Self>,
        provided: Option<Class<'js, Socket<'js>>>,
        reused: bool,
    ) -> Result<Class<'js, Socket<'js>>> {
        let socket = if let Some(socket) = provided {
            req.borrow().reused_socket.set(reused);
            socket
        } else {
            let socket = Socket::new(ctx, false)?;
            Socket::js_unref(This(socket.clone()));
            socket
        };
        *req.borrow().socket.borrow_mut() = socket.clone().into_value();
        Ok(socket)
    }

    fn arm_timeout(this: &Class<'js, Self>, ctx: &Ctx<'js>, msecs: f64) -> Result<()> {
        let borrow = this.borrow();
        borrow.idle.cancel();
        borrow.timeout_ms.set(Some(msecs));
        if !borrow.assigned.get() || borrow.destroyed.get() || borrow.completed.get() {
            return Ok(());
        }
        if let Some(socket) = borrow.socket.borrow().as_object() {
            socket.set("timeout", msecs)?;
        }
        if !msecs.is_finite() || msecs <= 0.0 {
            return Ok(());
        }
        let req = this.clone();
        let js = ctx.clone();
        borrow.idle.arm(ctx, msecs as u64, move || {
            let _scope = Self::enter(&req, &js)?;
            let socket = Class::<Socket>::from_value(&req.borrow().socket.borrow())?;
            Socket::emit_str(socket, &js, "timeout", vec![], false)
        });
        Ok(())
    }

    fn notify_finished(
        this: Class<'js, Self>,
        ctx: Ctx<'js>,
        cb: Option<Function<'js>>,
    ) -> Result<()> {
        if this.borrow().destroyed.get() {
            return Ok(());
        }
        let _scope = Self::enter(&this, &ctx)?;
        Self::emit_str(this, &ctx, "finish", vec![], false)?;
        if let Some(cb) = cb {
            cb.call::<_, ()>(())?;
        }
        Ok(())
    }

    fn start_dispatch(this: &Class<'js, Self>, ctx: &Ctx<'js>, body: Option<Vec<u8>>) {
        if this.borrow().dispatched.replace(true) || this.borrow().destroyed.get() {
            return;
        }
        this.borrow().headers_sent.set(true);
        let req = this.clone();
        let ctx = ctx.clone();
        ctx.clone().spawn_exit_simple(async move {
            let result = Self::dispatch(ctx.clone(), req.clone(), body)
                .await
                .catch(&ctx);
            // A cancelled request owns its slot until error/close run.
            if !req.borrow().cancelled.get() {
                Self::release(&req, &ctx)?;
            }
            result.map_err(|err| err.throw(&ctx))
        });
    }

    fn current_uri(&self, ctx: &Ctx<'_>) -> Result<Uri> {
        // Connect to the proxy first. Its authority is distinct from the
        // tunnel target placed on the wire when dispatching CONNECT.
        let requested = self.path.borrow();
        let path = if *self.method.borrow() == Method::CONNECT {
            "/"
        } else {
            requested.as_str()
        };
        if self.socket_path.is_some() {
            return path
                .parse::<Uri>()
                .map_err(|_| Exception::throw_type(ctx, "Invalid URL"));
        }
        format!("{}://{}{}", self.scheme, self.authority, path)
            .parse::<Uri>()
            .map_err(|_| Exception::throw_type(ctx, "Invalid URL"))
    }

    async fn dispatch(
        ctx: Ctx<'js>,
        this: Class<'js, Self>,
        buffered_body: Option<Vec<u8>>,
    ) -> Result<()> {
        let (cancel, ready, upload) = {
            let req = this.borrow();
            (req.cancel.clone(), req.ready.clone(), req.upload.clone())
        };
        ready.notified().await;
        if this.borrow().destroyed.get() {
            return Ok(());
        }
        let (client, uri, method, headers, rt_key, socket_val) = {
            let borrow = this.borrow();
            let res = (
                borrow.client.clone(),
                borrow.current_uri(&ctx)?,
                borrow.method.borrow().clone(),
                borrow
                    .headers
                    .borrow()
                    .iter_pairs()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect::<Vec<_>>(),
                borrow.loop_ref.rt(),
                borrow.socket.borrow().clone(),
            );
            res
        };

        let _inflight = event_loop::track_http_request(rt_key);
        // `destroy()`/`abort()` must actually drop the in-flight request:
        // otherwise the response future keeps the runtime referenced and the
        // process never drains.
        let dispatch = Self::dispatch_inner(
            ctx.clone(),
            this.clone(),
            client,
            uri,
            method,
            headers,
            buffered_body,
            socket_val,
        );
        tokio::pin!(dispatch);
        loop {
            tokio::select! {
                biased;
                _ = cancel.notified() => break Ok(()),
                _ = upload.drain.notified() => {
                    this.borrow().idle.touch();
                    if upload.take_drain() {
                        let _scope = Self::enter(&this, &ctx)?;
                        if let Err(err) = Self::emit_str(this.clone(), &ctx, "drain", vec![], false) {
                            break Err(err);
                        }
                    }
                },
                result = &mut dispatch => break result,
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn dispatch_inner(
        ctx: Ctx<'js>,
        this: Class<'js, Self>,
        client: Transport,
        uri: Uri,
        method: Method,
        headers: Vec<(String, String)>,
        buffered_body: Option<Vec<u8>>,
        socket_val: Value<'js>,
    ) -> Result<()> {
        let _ = resume_timer_loop_if_idle(&ctx);

        let perf_start_ms = perf::has_observers(perf::rt_key_for_ctx(&ctx), PerfEntryKind::Http)
            .then(time::monotonic_elapsed_ms);
        let perf_method = method.to_string();
        let perf_url = uri.to_string();
        let connect = method == Method::CONNECT;
        let target = if connect && !matches!(client, Transport::Multiplexed(_)) {
            // CONNECT usually carries host:port. Node sends the default
            // path "/" verbatim if the caller omits `path`.
            this.borrow().path.borrow().parse::<Uri>().or_throw(&ctx)?
        } else {
            uri
        };
        let mut builder = Request::builder().method(method).uri(target);
        let mut has_user_agent = false;
        let mut has_accept = false;
        for (name, value) in &headers {
            if name.eq_ignore_ascii_case("user-agent") {
                has_user_agent = true;
            }
            if name.eq_ignore_ascii_case("accept") {
                has_accept = true;
            }
            let hname = HeaderName::from_bytes(name.as_bytes()).or_throw(&ctx)?;
            let hval = HeaderValue::from_str(value).or_throw(&ctx)?;
            builder = builder.header(hname, hval);
        }
        if !has_user_agent {
            builder = builder.header("user-agent", ["lexe ", VERSION].concat());
        }
        if !has_accept {
            builder = builder.header("accept", "*/*");
        }

        let body: BoxBody<Bytes, HyperBodyError> = match buffered_body {
            Some(data) => Full::new(Bytes::from(data))
                .map_err(|never: Infallible| match never {})
                .boxed(),
            None => UploadBody(this.borrow().upload.clone()).boxed(),
        };
        let mut request = builder.body(body).or_throw(&ctx)?;
        let (info_tx, mut info_rx) = tokio::sync::mpsc::unbounded_channel();
        hyper::ext::on_informational(&mut request, move |res| {
            let _ = info_tx.send((res.status(), res.version(), res.headers().clone()));
        });

        // Node reports transport failures through `request.emit("error")`.
        // Throwing here instead would escape as an uncaught exception before
        // any `error` listener could see it.
        let _ = lexe_utils::diagnostics::publish(&ctx, "http.client.request.start", |ctx| {
            let msg = Object::new(ctx.clone())?;
            msg.set("request", this.clone().into_value())?;
            Ok(msg)
        });

        let keep_alive = |headers: &hyper::HeaderMap| {
            !headers
                .get_all(hyper::header::CONNECTION)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|s| s.split(','))
                .any(|s| s.trim().eq_ignore_ascii_case("close"))
        };
        let can_reuse = keep_alive(request.headers());
        let socket = Class::<Socket>::from_value(&socket_val)?;
        // Hyper invokes the callback on the transport task. Dispatch in
        // order on this JS context, before the final response if both arrive
        // in the same read.
        let send = client.send(&ctx, socket, request);
        tokio::pin!(send);
        let response_result = loop {
            tokio::select! {
                biased;
                Some((status, version, headers)) = info_rx.recv() => {
                    let _scope = Self::enter(&this, &ctx)?;
                    if status == hyper::StatusCode::CONTINUE {
                        Self::emit_str(this.clone(), &ctx, "continue", vec![], false)?;
                    }
                    if this.borrow().has_listener_str("information") {
                        let pairs: Vec<_> = headers.iter().map(|(name, value)| {
                            (name.to_string(), value.to_str().unwrap_or("").to_owned())
                        }).collect();
                        let (headers, raw) = build_incoming_headers_js(&ctx, pairs)?;
                        let info = Object::new(ctx.clone())?;
                        let minor = u8::from(version == hyper::Version::HTTP_11);
                        info.set("httpVersion", format!("1.{minor}"))?;
                        info.set("httpVersionMajor", 1)?;
                        info.set("httpVersionMinor", minor)?;
                        info.set("statusCode", status.as_u16())?;
                        info.set("statusMessage", status.canonical_reason().unwrap_or(""))?;
                        info.set("headers", headers)?;
                        info.set("rawHeaders", raw)?;
                        Self::emit_str(this.clone(), &ctx, "information", vec![info.into_value()], false)?;
                    }
                }
                result = &mut send => break result,
            }
        };
        let (response, upgrade_head) = match response_result {
            Ok(response) => response,
            Err(err) => {
                let _scope = Self::enter(&this, &ctx)?;
                this.borrow().destroyed.set(true);
                let error = if peer_closed(err.as_ref()) {
                    let error = Exception::from_message(ctx.clone(), "socket hang up")?;
                    error.set("code", "ECONNRESET")?;
                    error
                } else {
                    Exception::from_message(ctx.clone(), &err.to_string())?
                };
                let error_value = error.into_value();
                let _ =
                    lexe_utils::diagnostics::publish(&ctx, "http.client.request.error", |ctx| {
                        let msg = Object::new(ctx.clone())?;
                        msg.set("request", this.clone().into_value())?;
                        msg.set("error", error_value.clone())?;
                        Ok(msg)
                    });
                ClientRequest::emit_str(this.clone(), &ctx, "error", vec![error_value], false)?;
                Self::emit_str(this.clone(), &ctx, "close", vec![], false)?;
                return Ok(());
            },
        };
        this.borrow().idle.touch();
        let can_reuse = can_reuse
            && keep_alive(response.headers())
            && response.version() == hyper::Version::HTTP_11;
        let status = response.status();
        let (parts, mut incoming_body) = response.into_parts();

        let pairs: Vec<(String, String)> = parts
            .headers
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
            .collect();
        let (headers_obj, raw_headers) = build_incoming_headers_js(&ctx, pairs)?;
        let perf_res_headers = perf_start_ms.map(|_| headers_obj.clone());

        let message = Class::instance(
            ctx.clone(),
            IncomingMessage::from_client_response(
                &ctx,
                status.as_u16(),
                status.canonical_reason().map(str::to_string),
                headers_obj,
                raw_headers,
                socket_val.clone(),
            )?,
        )?;

        if let Some(head) = upgrade_head {
            let _scope = Self::enter(&this, &ctx)?;
            let event = if connect { "connect" } else { "upgrade" };
            let release = this.borrow().release.borrow_mut().take();
            if let Some(release) = release {
                release.call::<_, ()>((false, true))?;
            }
            if this.borrow().has_listener_str(event) {
                let head = lexe_buffer::Buffer(head.to_vec()).into_js(&ctx)?;
                Self::emit_str(
                    this.clone(),
                    &ctx,
                    event,
                    vec![message.into_value(), socket_val, head],
                    false,
                )?;
            } else {
                Socket::destroy(This(Class::<Socket>::from_value(&socket_val)?), Opt(None));
            }
            this.borrow().completed.set(true);
            this.borrow().destroyed.set(true);
            return Self::emit_str(this, &ctx, "close", vec![], false).map(|_| ());
        }
        *this.borrow().response.borrow_mut() = Some(message.clone());
        let flow_changed = message.borrow().flow_changed.clone();
        {
            let _scope = Self::enter(&this, &ctx)?;
            let handled = this.borrow().has_listener_str("response");
            Self::emit_str(
                this.clone(),
                &ctx,
                "response",
                vec![message.clone().into_value()],
                false,
            )?;
            let mut res = message.borrow_mut();
            if !handled
                || (!res.is_paused()
                    && res.has_listener_str("end")
                    && !res.has_listener_str("data")
                    && !res.has_listener_str("readable"))
            {
                res.discard_unread();
            }
        }
        // Read at most one network frame ahead. A paused or full reader waits
        // for resume/read/destroy, including while an SSE connection is idle.
        loop {
            if this.borrow().destroyed.get() {
                return Ok(());
            }
            if message.borrow().is_destroyed() {
                break;
            }
            if !message.borrow().client_can_read() {
                flow_changed.notified().await;
                continue;
            }
            let frame = tokio::select! {
                biased;
                _ = flow_changed.notified() => continue,
                frame = incoming_body.frame() => frame,
            };
            let _scope = Self::enter(&this, &ctx)?;
            match frame {
                Some(Ok(frame)) => {
                    this.borrow().idle.touch();
                    if let Some(data) = frame.data_ref() {
                        IncomingMessage::push_body_chunk(&message, &ctx, data);
                    } else if let Some(trailers) = frame.trailers_ref() {
                        for (name, value) in trailers {
                            message.borrow_mut().push_trailer(
                                name.as_str(),
                                value.to_str().unwrap_or_default().into(),
                            );
                        }
                    }
                },
                Some(Err(err)) => {
                    let error = Exception::from_message(ctx.clone(), &err.to_string())?;
                    error.set("code", "ECONNRESET")?;
                    IncomingMessage::destroy(
                        This(message.clone()),
                        ctx.clone(),
                        Opt(Some(error.into_value())),
                    )?;
                    break;
                },
                None => {
                    IncomingMessage::finish_body(&message, &ctx);
                    let req = this.borrow();
                    req.reusable
                        .set(can_reuse && req.ended.get() && req.upload.len() == 0);
                    break;
                },
            }
        }
        if this.borrow().destroyed.get() {
            return Ok(());
        }
        let _scope = Self::enter(&this, &ctx)?;
        let _ = lexe_utils::diagnostics::publish(&ctx, "http.client.response.finish", |ctx| {
            let msg = Object::new(ctx.clone())?;
            msg.set("request", this.clone().into_value())?;
            msg.set("response", message.clone().into_value())?;
            Ok(msg)
        });
        if let Some(start_ms) = perf_start_ms {
            let dur = (time::monotonic_elapsed_ms() - start_ms).max(0.0);
            perf::emit_node_entry(
                &ctx,
                PerfEntryKind::Http,
                "HttpClient",
                start_ms,
                dur,
                |ctx| {
                    let detail = Object::new(ctx.clone())?;
                    let req_obj = Object::new(ctx.clone())?;
                    req_obj.set("method", perf_method.as_str())?;
                    req_obj.set("url", perf_url.as_str())?;
                    let req_headers = this.borrow().headers.borrow().get_headers_object(ctx)?;
                    req_obj.set("headers", req_headers)?;

                    let res_obj = Object::new(ctx.clone())?;
                    res_obj.set("statusCode", status.as_u16())?;
                    res_obj.set("statusMessage", status.canonical_reason().unwrap_or(""))?;
                    if let Some(h) = &perf_res_headers {
                        res_obj.set("headers", h.clone())?;
                    } else {
                        res_obj.set("headers", Object::new(ctx.clone())?)?;
                    }
                    detail.set("req", req_obj)?;
                    detail.set("res", res_obj)?;
                    Ok(detail.into_value())
                },
            );
        }
        // Node marks the request destroyed once the response is fully read.
        {
            let borrow = this.borrow();
            borrow.idle.cancel();
            borrow.completed.set(true);
            borrow.destroyed.set(true);
        }
        ClientRequest::emit_str(this.clone(), &ctx, "close", vec![], false)?;
        Ok(())
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> ClientRequest<'js> {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<Class<'js, Self>> {
        http_request(ctx, args)
    }

    #[qjs(get, enumerable)]
    pub fn method(&self) -> String {
        self.method.borrow().to_string()
    }
    #[qjs(set, rename = "method")]
    pub fn set_method(&self, ctx: Ctx<'js>, value: String) -> Result<()> {
        if self.headers_sent.get() {
            return Err(throw_headers_sent(&ctx, "modify"));
        }
        let upper = value.to_ascii_uppercase();
        let parsed = Method::from_bytes(upper.as_bytes())
            .map_err(|_| Exception::throw_type(&ctx, "Invalid HTTP method"))?;
        *self.method.borrow_mut() = parsed;
        Ok(())
    }

    #[qjs(get, enumerable)]
    pub fn path(&self) -> String {
        self.path.borrow().clone()
    }
    #[qjs(set, rename = "path")]
    pub fn set_path(&self, value: String) {
        if !self.headers_sent.get() {
            *self.path.borrow_mut() = value;
        }
    }

    #[qjs(get, enumerable)]
    pub fn host(&self) -> String {
        self.host.clone()
    }

    #[qjs(get, enumerable)]
    pub fn protocol(&self) -> String {
        self.protocol.clone()
    }

    #[qjs(get, enumerable)]
    pub fn socket(&self) -> Value<'js> {
        self.socket.borrow().clone()
    }

    #[qjs(get, enumerable)]
    pub fn connection(&self) -> Value<'js> {
        self.socket.borrow().clone()
    }

    #[qjs(get, enumerable)]
    pub fn reused_socket(&self) -> bool {
        self.reused_socket.get()
    }

    #[qjs(get, enumerable)]
    pub fn max_headers_count(&self) -> Value<'js> {
        self.max_headers_count.borrow().clone()
    }
    #[qjs(set, rename = "maxHeadersCount")]
    pub fn set_max_headers_count(&self, value: Value<'js>) {
        *self.max_headers_count.borrow_mut() = value;
    }

    #[qjs(get, enumerable)]
    pub fn headers_sent(&self) -> bool {
        self.headers_sent.get()
    }
    #[qjs(get, rename = "_header")]
    pub fn header_flag(&self) -> Option<bool> {
        self.headers_sent.get().then_some(true)
    }
    #[qjs(get, enumerable)]
    pub fn writable_ended(&self) -> bool {
        self.ended.get()
    }
    #[qjs(get, enumerable)]
    pub fn writable_finished(&self) -> bool {
        self.writable_finished.get()
    }
    #[qjs(get, enumerable)]
    pub fn finished(&self) -> bool {
        self.ended.get()
    }

    pub fn set_header(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        name: String,
        value: Value<'js>,
    ) -> Result<Class<'js, Self>> {
        if this.borrow().headers_sent.get() {
            return Err(throw_headers_sent(&ctx, "set"));
        }
        validate_header_name_str(&ctx, &name)?;
        let (values, is_array) = header_value_to_list_with_kind(&ctx, &name, value)?;
        this.borrow()
            .headers
            .borrow_mut()
            .set(&name, values, is_array);
        Ok(this.0)
    }

    pub fn append_header(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        name: String,
        value: Value<'js>,
    ) -> Result<Class<'js, Self>> {
        if this.borrow().headers_sent.get() {
            return Err(throw_headers_sent(&ctx, "append"));
        }
        validate_header_name_str(&ctx, &name)?;
        let (values, is_array) = header_value_to_list_with_kind(&ctx, &name, value)?;
        this.borrow()
            .headers
            .borrow_mut()
            .append(&name, values, is_array);
        Ok(this.0)
    }

    pub fn get_header(&self, ctx: Ctx<'js>, name: String) -> Result<Value<'js>> {
        self.headers.borrow().get_js(&ctx, &name)
    }

    pub fn get_header_names(&self) -> Vec<String> {
        self.headers.borrow().get_header_names()
    }

    pub fn get_raw_header_names(&self) -> Vec<String> {
        self.headers.borrow().get_raw_header_names()
    }

    pub fn get_headers(&self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        self.headers.borrow().get_headers_object(&ctx)
    }

    pub fn has_header(&self, name: String) -> bool {
        self.headers.borrow().has(&name)
    }

    pub fn remove_header(&self, ctx: Ctx<'js>, name: String) -> Result<()> {
        if self.headers_sent.get() {
            return Err(throw_headers_sent(&ctx, "remove"));
        }
        self.headers.borrow_mut().remove(&name);
        Ok(())
    }

    pub fn set_headers(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        headers: Value<'js>,
    ) -> Result<Class<'js, Self>> {
        if this.borrow().headers_sent.get() {
            return Err(throw_headers_sent(&ctx, "set"));
        }
        this.borrow()
            .headers
            .borrow_mut()
            .set_from_js(&ctx, headers)?;
        Ok(this.0)
    }

    pub fn flush_headers(this: This<Class<'js, Self>>, ctx: Ctx<'js>) {
        if this.borrow().headers_sent.get() || this.borrow().destroyed.get() {
            return;
        }
        Self::start_dispatch(&this.0, &ctx, None);
    }

    pub fn set_timeout(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        msecs: f64,
        callback: Opt<Function<'js>>,
    ) -> Result<Class<'js, Self>> {
        if this.borrow().destroyed.get() {
            return Ok(this.0);
        }
        if let Some(cb) = callback.0 {
            Self::add_event_listener_str(this.0.clone(), &ctx, "timeout", cb, true, false)?;
        }
        Self::arm_timeout(&this.0, &ctx, msecs)?;
        Ok(this.0)
    }

    pub fn clear_timeout(&self) {
        self.timeout_ms.set(Some(0.0));
        self.idle.cancel();
    }

    pub fn set_no_delay(&self, ctx: Ctx<'js>, no_delay: Opt<Value<'js>>) -> Result<()> {
        let enable = match no_delay.0 {
            Some(v) if !v.is_undefined() => v.as_bool().unwrap_or(true),
            _ => true,
        };
        self.pending_no_delay.set(Some(enable));
        let sock = self.socket.borrow().clone();
        if let Some(obj) = sock.as_object() {
            if let Some(sock_cls) = Class::<Socket>::from_object(obj) {
                let _ = Socket::set_no_delay(This(sock_cls), ctx, Opt(Some(enable)));
            }
        }
        Ok(())
    }

    pub fn set_socket_keep_alive(
        &self,
        ctx: Ctx<'js>,
        enable: Opt<Value<'js>>,
        initial_delay: Opt<Value<'js>>,
    ) -> Result<()> {
        let en = match enable.0 {
            Some(v) if !v.is_undefined() => v.as_bool().unwrap_or(false),
            _ => false,
        };
        let delay = match initial_delay.0 {
            Some(v) if !v.is_undefined() => v
                .as_number()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n as u64)
                .unwrap_or(0),
            _ => 0,
        };
        self.pending_keep_alive.set(Some((en, delay)));
        let sock = self.socket.borrow().clone();
        if let Some(obj) = sock.as_object() {
            if let Some(sock_cls) = Class::<Socket>::from_object(obj) {
                let _ = Socket::set_keep_alive(
                    This(sock_cls),
                    ctx.clone(),
                    Opt(Some(Value::new_bool(ctx.clone(), en))),
                    Opt(Some(delay.into_js(&ctx)?)),
                );
            }
        }
        Ok(())
    }

    pub fn write(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<bool> {
        let (bytes, cb) = parse_write_or_end_args(&ctx, &args.0, false)?;
        let ended = this.borrow().ended.get();
        if ended || this.borrow().destroyed.get() {
            return reject_write(&ctx, &this, cb, ended);
        }
        Self::start_dispatch(&this.0, &ctx, None);
        let writable = {
            let req = this.borrow();
            req.idle.touch();
            req.upload
                .write(bytes.unwrap_or_default(), req.high_water_mark)
        };
        if let Some(cb) = cb {
            next_tick(&ctx, cb.into_value(), ())?;
        }
        Ok(writable)
    }

    pub fn cork(&self) {
        self.upload.cork();
    }

    pub fn uncork(&self) {
        self.upload.uncork();
    }

    #[qjs(get, enumerable)]
    pub fn writable_corked(&self) -> usize {
        self.upload.corked()
    }

    #[qjs(get, enumerable)]
    pub fn writable_high_water_mark(&self) -> usize {
        self.high_water_mark
    }
    #[qjs(get, enumerable)]
    pub fn writable_length(&self) -> usize {
        self.upload.len()
    }
    #[qjs(get, enumerable)]
    pub fn writable_need_drain(&self) -> bool {
        self.upload.need_drain()
    }

    pub fn end(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let (bytes, cb) = parse_write_or_end_args(&ctx, &args.0, true)?;
        {
            let borrow = this.borrow();
            if borrow.ended.get() || borrow.destroyed.get() {
                drop(borrow);
                if let Some(cb) = cb {
                    let _ = cb.defer::<()>(());
                }
                return Ok(this.0);
            }
            borrow.ended.set(true);
            borrow.writable_finished.set(true);
            borrow.headers_sent.set(true);
            if borrow.dispatched.get() {
                if let Some(b) = bytes {
                    borrow.upload.write(b, borrow.high_water_mark);
                }
                borrow.upload.finish(false);
            } else {
                Self::start_dispatch(&this.0, &ctx, Some(bytes.unwrap_or_default()));
            }
        }
        let finish = Function::new(ctx.clone(), Self::notify_finished)?;
        next_tick(&ctx, finish.into_value(), (this.0.clone(), cb))?;
        Ok(this.0)
    }

    /// Node's `destroy()`: stop the request, emit `error` (ECONNRESET unless a
    /// cause was given) then `close`, and mark the request destroyed. It does
    /// not set `aborted` - only `abort()` does.
    pub fn destroy(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        error: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        teardown(this.0.clone(), &ctx, error.0)?;
        Ok(this.0)
    }

    /// Node deprecated `abort()` but kept it: it is `destroy()` plus an `abort`
    /// event emitted before `error`, and it sets `aborted`.
    pub fn abort(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<Class<'js, Self>> {
        this.borrow().aborted.set(true);
        Self::emit_str(this.clone(), &ctx, "abort", vec![], false)?;
        teardown(this.0.clone(), &ctx, None)?;
        Ok(this.0)
    }

    #[qjs(get, enumerable)]
    pub fn aborted(&self) -> bool {
        self.aborted.get()
    }

    #[qjs(get, enumerable)]
    pub fn destroyed(&self) -> bool {
        self.destroyed.get()
    }
}

/// Shared tail of `destroy()` / `abort()`: idempotent, no-op once the response
/// has completed (Node leaves a finished request alone).
fn teardown<'js>(
    this: Class<'js, ClientRequest<'js>>,
    ctx: &Ctx<'js>,
    error: Option<Value<'js>>,
) -> Result<()> {
    let (already_destroyed, completed) = {
        let borrow = this.borrow();
        (borrow.destroyed.get(), borrow.completed.get())
    };
    if already_destroyed {
        return Ok(());
    }
    {
        let borrow = this.borrow();
        borrow.destroyed.set(true);
        borrow.idle.cancel();
        borrow.cancelled.set(true);
        borrow.cancel.notify_one();
        borrow.ready.notify_one();
    }

    if completed {
        // The response already finished; Node has emitted `close` by now.
        return Ok(());
    }

    let ctx = ctx.clone();
    ctx.clone()
        .spawn_exit_simple(async move { finish_teardown(this, &ctx, error) });
    Ok(())
}

fn finish_teardown<'js>(
    this: Class<'js, ClientRequest<'js>>,
    ctx: &Ctx<'js>,
    error: Option<Value<'js>>,
) -> Result<()> {
    if error.as_ref().is_none_or(Value::is_undefined) && this.borrow().response.borrow().is_some() {
        let response = this.borrow().response.borrow_mut().take().unwrap();
        let _scope = ClientRequest::enter(&this, ctx)?;
        IncomingMessage::destroy(This(response), ctx.clone(), Opt(None))?;
        ClientRequest::emit_str(this.clone(), ctx, "close", vec![], false)?;
        return ClientRequest::release(&this, ctx);
    }

    let error_value = match error {
        Some(value) if !value.is_undefined() => value,
        _ => {
            let err = Exception::from_message(ctx.clone(), "socket hang up")?;
            let value = err.into_value();
            if let Some(object) = value.as_object() {
                let code = rquickjs::String::from_str(ctx.clone(), "ECONNRESET")?;
                object.set("code", code)?;
            }
            value
        },
    };
    let _ = lexe_utils::diagnostics::publish(ctx, "http.client.request.error", |ctx| {
        let msg = Object::new(ctx.clone())?;
        msg.set("request", this.clone().into_value())?;
        msg.set("error", error_value.clone())?;
        Ok(msg)
    });
    let response = this.borrow().response.borrow_mut().take();
    let emitted = (|| {
        let _scope = ClientRequest::enter(&this, ctx)?;
        if let Some(response) = response {
            IncomingMessage::destroy(This(response), ctx.clone(), Opt(None))?;
        }
        ClientRequest::emit_str(this.clone(), ctx, "error", vec![error_value], false)?;
        ClientRequest::emit_str(this.clone(), ctx, "close", vec![], false)
    })()
    .catch(ctx);
    ClientRequest::release(&this, ctx)?;
    emitted.map_err(|err| err.throw(ctx))
}

pub(crate) fn chunk_to_bytes<'js>(ctx: &Ctx<'js>, chunk: Value<'js>) -> Result<Vec<u8>> {
    if let Some(s) = chunk.as_string() {
        return Ok(s.to_string()?.into_bytes());
    }
    if let Ok(buf) = rquickjs::TypedArray::<u8>::from_value(chunk.clone()) {
        return Ok(buf.as_bytes().map(|b| b.to_vec()).unwrap_or_default());
    }
    if let Some(obj) = chunk.as_object() {
        if let Some(ab) = obj.as_array_buffer() {
            return Ok(ab.as_bytes().map(|b| b.to_vec()).unwrap_or_default());
        }
    }
    Err(Exception::throw_type(ctx, "Chunk must be string or Buffer"))
}
