// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use bytes::Bytes;
use http_body_util::{combinators::BoxBody, BodyExt, Full};
use hyper::{Method, Request, Uri};
use lexe_abort::AbortSignal;
use lexe_buffer::{Blob, File};
use lexe_context::CtxExtension;
use lexe_encoding::bytes_from_b64;
use lexe_http::{fetch_request, Agent, HyperBodyError, HyperClient, FETCH_HTTP_CLIENT};
use lexe_stream_web::ReadableStream;
use lexe_utils::{
    mc_oneshot,
    perf::{self, ResourceTimingRecord},
    result::ResultExt,
    time, VERSION,
};
use percent_encoding::percent_decode_str;
use rquickjs::{
    atom::PredefinedAtom,
    function::{Opt, This},
    prelude::{Async, Func},
    CatchResultExt, Class, Coerced, Ctx, Exception, FromJs, Function, IntoJs, Object, Result,
    Symbol, ThrowResultExt, Value,
};
use std::{
    collections::HashSet,
    convert::Infallible,
    io::ErrorKind,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    task::{Context, Poll},
    time::Instant,
};
use tokio::{select, sync::Semaphore};

use super::{
    body_helpers::{self, BodyInit, BodyRead},
    headers::{Headers, HeadersGuard},
    integrity::verify_integrity,
    request::Request as FetchRequest,
    response::{FetchTiming, Response},
    security::ensure_url_access,
    MIME_TYPE_TEXT,
};

// https://fetch.spec.whatwg.org/#port-blocking
const BLOCKED_PORTS: [u16; 83] = [
    0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101,
    102, 103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427,
    465, 512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990,
    993, 995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667,
    6668, 6669, 6679, 6697, 10080,
];

const MAX_REDIRECT_COUNT: u32 = 20;

fn build_fetch_timing(
    url: String,
    res: &hyper::Response<hyper::body::Incoming>,
    fetch_start_ms: f64,
    redirect_start_ms: f64,
    redirect_end_ms: f64,
    request_start_ms: f64,
    response_start_ms: f64,
) -> Arc<FetchTiming> {
    let header_bytes: u64 = res
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().len() + v.as_bytes().len() + 4) as u64)
        .sum::<u64>()
        .saturating_add(17);
    let next_hop_protocol = match res.version() {
        hyper::Version::HTTP_10 => "http/1.0",
        hyper::Version::HTTP_11 => "http/1.1",
        hyper::Version::HTTP_2 => "h2",
        hyper::Version::HTTP_3 => "h3",
        _ => "",
    }
    .to_string();

    Arc::new(FetchTiming {
        url,
        fetch_start_ms,
        redirect_start_ms,
        redirect_end_ms,
        request_start_ms,
        response_start_ms,
        next_hop_protocol,
        status_code: res.status().as_u16(),
        header_bytes,
        encoded_bytes: AtomicU64::new(0),
        decoded_bytes: AtomicU64::new(0),
        emitted: AtomicBool::new(false),
    })
}

pub fn init(global_client: impl Into<Option<HyperClient>>, globals: &Object) -> Result<()> {
    let global_client = global_client.into();
    let connections = Arc::new(Semaphore::new(500));

    globals.set(
        "fetch",
        Func::from(Async(move |ctx, resource, args| {
            let global_client = global_client.clone();
            let connections = connections.clone();
            let start = Instant::now();
            let fetch_start_ms = time::monotonic_elapsed_ms();
            // A JS getter may throw. Own its exception now, before another
            // synchronous call can replace the runtime's pending exception.
            let options = get_fetch_options(&ctx, resource, args).catch(&ctx);

            async move {
                let options = options.throw(&ctx)?;
                let _lock = connections.acquire().await;

                // Resolve the pool only for network requests. Registering fetch
                // and loading data:, blob: or file: URLs need no TLS root store.
                let integrity = options.integrity;
                let (scheme, fragment) = options.url.split_once(':').unwrap_or(("http", ""));
                let response = match scheme.to_ascii_lowercase().as_str() {
                    "http" | "https" => {
                        let client = match (options.agent, global_client) {
                            (Some(agent), _) => agent.borrow().client(&ctx)?,
                            (None, Some(client)) => client,
                            (None, None) => FETCH_HTTP_CLIENT.as_ref().or_throw(&ctx)?.clone(),
                        };
                        let body = match options.body {
                            Some(RequestBody::Static(read)) => read
                                .await?
                                .map(|bytes| RequestBody::Static(Full::new(Bytes::from(bytes)))),
                            Some(RequestBody::Stream(stream)) => Some(RequestBody::Stream(stream)),
                            None => None,
                        };
                        fetch_http(
                            &ctx,
                            &client,
                            options.url,
                            options.method,
                            options.headers,
                            body,
                            options.abort_receiver,
                            options.redirect,
                            options.referrer,
                            start,
                            fetch_start_ms,
                        )
                        .await?
                    },
                    "data" => parse_data_url(&ctx, fragment, &options.method, fetch_start_ms)?,
                    "blob" => fetch_blob_url(
                        &ctx,
                        &options.url,
                        fragment,
                        &options.method,
                        fetch_start_ms,
                    )?,
                    "file" => {
                        fetch_file_url(
                            &ctx,
                            &options.url,
                            fragment,
                            &options.method,
                            options.abort_receiver.as_ref(),
                            fetch_start_ms,
                        )
                        .await?
                    },
                    "about" => return Err(Exception::throw_type(&ctx, "Unsupported scheme")),
                    _ => return Err(Exception::throw_type(&ctx, "Invalid scheme")),
                };

                if !integrity.is_empty() {
                    return verify_response_integrity(&ctx, &integrity, response).await;
                }

                Ok(response)
            }
        })),
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn fetch_http<'js>(
    ctx: &Ctx<'js>,
    client: &HyperClient,
    url: String,
    method: Method,
    headers: Option<Headers>,
    body: Option<RequestBody<'js>>,
    abort_receiver: Option<mc_oneshot::Receiver<Value<'js>>>,
    redirect: String,
    referrer: Referrer,
    start: Instant,
    fetch_start_ms: f64,
) -> Result<Response<'js>> {
    let mut url = super::request::parse_url(ctx, &url)?;
    url.set_fragment(None);
    let mut uri = url
        .as_str()
        .parse::<Uri>()
        .map_err(|_| Exception::throw_type(ctx, "Invalid request URL"))?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) || uri.authority().is_none() {
        return Err(Exception::throw_type(ctx, "Invalid URL"));
    }
    let method_string = method.to_string();

    ensure_url_access(ctx, &uri)?;

    let (res, redirected, timing) = send(
        ctx,
        client,
        method,
        &mut uri,
        headers.as_ref(),
        body.as_ref(),
        abort_receiver.as_ref(),
        &redirect,
        referrer,
    )
    .await?;

    let response_start_ms = timing.response_start_ms;
    let fetch_timing = build_fetch_timing(
        uri.to_string(),
        &res,
        fetch_start_ms,
        timing.redirect_start_ms,
        timing.redirect_end_ms,
        timing.request_start_ms,
        response_start_ms,
    );

    Response::from_incoming(
        ctx.clone(),
        res,
        method_string,
        uri.to_string(),
        start,
        redirected,
        abort_receiver,
        HeadersGuard::Immutable,
        Some(fetch_timing),
    )
}

async fn verify_response_integrity<'js>(
    ctx: &Ctx<'js>,
    integrity: &str,
    response: Response<'js>,
) -> Result<Response<'js>> {
    let status = response.status() as u16;
    let status_text = response.status_text_opt();
    let url = response.url();
    let redirected = response.redirected();
    let headers = response.headers_clone();
    let bytes = response.take_bytes_for_verify(ctx).await?;
    let is_empty = bytes.is_none();
    let slice = bytes.as_deref().unwrap_or(&[]);
    verify_integrity(ctx, integrity, slice)?;
    Response::from_buffered_bytes(
        ctx.clone(),
        slice,
        status,
        status_text,
        url,
        headers,
        redirected,
        "GET".to_string(),
        None,
        is_empty,
    )
}

struct SendTiming {
    redirect_start_ms: f64,
    redirect_end_ms: f64,
    request_start_ms: f64,
    response_start_ms: f64,
}

#[allow(clippy::too_many_arguments)]
async fn send_stream<'js>(
    ctx: &Ctx<'js>,
    client: &HyperClient,
    stream: Class<'js, ReadableStream<'js>>,
    method: Method,
    uri: Uri,
    headers: Option<&Headers>,
    abort_receiver: Option<&mc_oneshot::Receiver<Value<'js>>>,
) -> Result<hyper::Response<hyper::body::Incoming>> {
    crate::body_helpers::validate_stream_usable(ctx, &stream, "fetch")?;
    if let Some(scheme) = uri.scheme_str() {
        if let ("http", Some(port)) = (scheme, uri.authority().and_then(|a| a.port_u16())) {
            if BLOCKED_PORTS.contains(&port) {
                return Err(Exception::throw_type(ctx, "Invalid port in URL"));
            }
        }
    }

    let (tx, rx) = tokio::sync::mpsc::channel::<std::result::Result<Bytes, HyperBodyError>>(128);
    let (err_tx, err_rx) = tokio::sync::oneshot::channel::<String>();
    let aborted = Arc::new(AtomicBool::new(false));
    let aborted_reader = aborted.clone();
    let cancel_notify = Arc::new(tokio::sync::Notify::new());
    let cancel_notify_reader = cancel_notify.clone();
    let ctx2 = ctx.clone();

    // Spawn stream reader in JS context
    ctx.spawn_exit_simple({
        async move {
            let get_reader: Function = stream.get("getReader")?;
            let reader: Object = get_reader.call((This(stream.clone()),))?;
            let read_fn: Function = reader.get("read")?;

            loop {
                if aborted_reader.load(Ordering::Acquire) {
                    if let Ok(cancel_fn) = reader.get::<_, Function>("cancel") {
                        let _ = cancel_fn.call::<_, Value>((This(reader.clone()),));
                    }
                    break;
                }
                let promise: rquickjs::Promise = read_fn.call((This(reader.clone()),))?;
                let read_fut = promise.into_future::<Object>();
                let read_result = select! {
                    biased;
                    _ = cancel_notify_reader.notified() => {
                        if let Ok(cancel_fn) = reader.get::<_, Function>("cancel") {
                            let _ = cancel_fn.call::<_, Value>((This(reader.clone()),));
                        }
                        break;
                    }
                    r = read_fut => match r.catch(&ctx2) {
                        Ok(r) => r,
                        Err(e) => {
                            let msg = match e {
                                rquickjs::CaughtError::Exception(ex) => {
                                    ex.message().unwrap_or_else(|| "Stream error".into())
                                },
                                rquickjs::CaughtError::Value(v) => v
                                    .as_string()
                                    .and_then(|s| s.to_string().ok())
                                    .unwrap_or_else(|| "Stream error".into()),
                                rquickjs::CaughtError::Error(e) => e.to_string(),
                            };
                            let _ = err_tx.send(msg.clone());
                            let _ = tx.send(Err(msg.into())).await;
                            break;
                        },
                    }
                };
                if aborted_reader.load(Ordering::Acquire) {
                    if let Ok(cancel_fn) = reader.get::<_, Function>("cancel") {
                        let _ = cancel_fn.call::<_, Value>((This(reader.clone()),));
                    }
                    break;
                }
                let done: bool = read_result.get("done").unwrap_or(true);
                if done {
                    break;
                }
                if let Ok(value) = read_result.get::<_, Value>("value") {
                    // Try TypedArray first, then ArrayBuffer
                    let bytes: Option<Vec<u8>> = if let Ok(typed_array) =
                        rquickjs::TypedArray::<u8>::from_value(value.clone())
                    {
                        typed_array.as_bytes().map(|b| b.to_vec())
                    } else if let Some(array_buffer) =
                        value.as_object().and_then(|o| o.as_array_buffer())
                    {
                        array_buffer.as_bytes().map(|b| b.to_vec())
                    } else {
                        let msg = "Failed to read body: chunk is not a BufferSource".to_string();
                        let _ = err_tx.send(msg.clone());
                        let _ = tx.send(Err(msg.into())).await;
                        break;
                    };

                    if let Some(bytes) = bytes {
                        if !bytes.is_empty() && tx.send(Ok(Bytes::from(bytes))).await.is_err() {
                            break;
                        }
                    }
                }
            }
            Ok(())
        }
    });

    // Build request with streaming body
    let stream_body = StreamingBody { rx };
    let mut req = Request::builder().method(method.clone()).uri(uri.clone());
    let mut detected_headers = HashSet::new();
    if let Some(headers) = headers {
        for (header_name, value) in headers.iter() {
            detected_headers.insert(header_name);
            req = req.header(header_name, header_bytes(value).as_ref())
        }
    }
    apply_default_headers(&mut req, &detected_headers);

    let box_body: BoxBody<Bytes, HyperBodyError> = BoxBody::new(stream_body);
    let mut request = req.body(box_body).or_throw(ctx)?;
    if let Some(headers) = headers {
        headers.apply_spelling(ctx, &mut request)?;
    }

    // Race request against stream error and abort signal
    let request_fut = fetch_request(client, request);
    tokio::pin!(request_fut);
    let mut err_rx = std::pin::pin!(err_rx);
    let mut err_done = false;

    let res = loop {
        if let Some(abort_rx) = abort_receiver {
            select! {
                biased;
                reason = abort_rx.recv() => {
                    aborted.store(true, Ordering::Release);
                    cancel_notify.notify_waiters();
                    return Err(ctx.throw(reason));
                }
                result = &mut err_rx, if !err_done => {
                    err_done = true;
                    if let Ok(msg) = result {
                        aborted.store(true, Ordering::Release);
                        cancel_notify.notify_waiters();
                        return Err(Exception::throw_type(ctx, &msg));
                    }
                }
                res = &mut request_fut => break res.map_err(|e| Exception::throw_type(ctx, &format!("fetch failed: {e}")))?,
            }
        } else {
            select! {
                biased;
                result = &mut err_rx, if !err_done => {
                    err_done = true;
                    if let Ok(msg) = result {
                        aborted.store(true, Ordering::Release);
                        cancel_notify.notify_waiters();
                        return Err(Exception::throw_type(ctx, &msg));
                    }
                }
                res = &mut request_fut => break res.map_err(|e| Exception::throw_type(ctx, &format!("fetch failed: {e}")))?,
            }
        }
    };
    Ok(res)
}

#[allow(clippy::too_many_arguments)]
async fn send<'js>(
    ctx: &Ctx<'js>,
    client: &HyperClient,
    mut method: Method,
    uri: &mut Uri,
    headers: Option<&Headers>,
    mut body: Option<&RequestBody<'js>>,
    abort_receiver: Option<&mc_oneshot::Receiver<Value<'js>>>,
    redirect: &str,
    mut referrer: Referrer,
) -> Result<(hyper::Response<hyper::body::Incoming>, bool, SendTiming)> {
    let mut redirect_count = 0;
    let mut retry_client = None;
    let mut same_origin = true;
    let mut drop_body_headers = false;
    let mut redirect_start_ms = 0.0;
    let mut redirect_end_ms = 0.0;

    let (res, request_start_ms, response_start_ms) = loop {
        let req_start = time::monotonic_elapsed_ms();
        let active = retry_client.as_ref().unwrap_or(client);
        let mut with_referrer;
        let headers = if let Some(value) = referrer.for_target(uri) {
            with_referrer = headers.cloned().unwrap_or_default();
            with_referrer.set(ctx.clone(), "referer".into(), value.into_js(ctx)?)?;
            Some(&with_referrer)
        } else {
            headers
        };
        let res = if let Some(RequestBody::Stream(stream)) = body {
            send_stream(
                ctx,
                active,
                stream.clone(),
                method.clone(),
                uri.clone(),
                headers,
                abort_receiver,
            )
            .await?
        } else {
            let req = build_request(
                ctx,
                &method,
                uri,
                headers,
                body,
                drop_body_headers,
                same_origin,
            )?;
            if let Some(abort_receiver) = abort_receiver {
                select! {
                    biased;
                    reason = abort_receiver.recv() => return Err(ctx.throw(reason)),
                    res = fetch_request(active, req) => res.map_err(|e| Exception::throw_type(ctx, &format!("fetch failed: {e}")))?,
                }
            } else {
                fetch_request(active, req)
                    .await
                    .map_err(|e| Exception::throw_type(ctx, &format!("fetch failed: {e}")))?
            }
        };
        let resp_start = time::monotonic_elapsed_ms();

        let status = res.status().as_u16();
        // Only a 421 explicitly permits resending this request. Never
        // replay a consumed stream or retry arbitrary transport failures.
        if status == 421 && retry_client.is_none() && !matches!(body, Some(RequestBody::Stream(_)))
        {
            retry_client = Some(client.fresh());
            continue;
        }
        if !matches!(status, 301 | 302 | 303 | 307 | 308) || redirect == "manual" {
            break (res, req_start, resp_start);
        }
        let failure = || Exception::throw_type(ctx, "fetch failed");
        if redirect == "error" {
            return Err(failure());
        }
        let Some(location) = res.headers().get(hyper::header::LOCATION) else {
            break (res, req_start, resp_start);
        };
        if redirect_count >= MAX_REDIRECT_COUNT
            || (status != 303 && matches!(body, Some(RequestBody::Stream(_))))
        {
            return Err(failure());
        }

        // Resolve each hop against the response URL. Only a followed redirect
        // may change the response URL or drop credentials and body headers.
        let location = location.to_str().map_err(|_| failure())?;
        let mut target = url::Url::parse(&uri.to_string())
            .and_then(|base| base.join(location))
            .map_err(|_| failure())?;
        if !matches!(target.scheme(), "http" | "https")
            || !target.username().is_empty()
            || target.password().is_some()
        {
            return Err(failure());
        }
        target.set_fragment(None);
        let next: Uri = target.as_str().parse().map_err(|_| failure())?;
        ensure_url_access(ctx, &next)?;
        referrer.redirect(res.headers());
        retry_client = None;
        same_origin &= is_same_origin(uri, &next);
        *uri = next;
        if should_change_method(status, &method) {
            method = Method::GET;
            body = None;
            drop_body_headers = true;
        }

        if redirect_count == 0 {
            redirect_start_ms = req_start;
        }
        redirect_end_ms = resp_start;
        redirect_count += 1;
    };

    Ok((
        res,
        redirect_count > 0,
        SendTiming {
            redirect_start_ms,
            redirect_end_ms,
            request_start_ms,
            response_start_ms,
        },
    ))
}

// Fetch stores field values as Web IDL ByteStrings. A non-ASCII code unit
// is a single byte on the wire, even though Rust strings use UTF-8.
fn header_bytes(value: &str) -> std::borrow::Cow<'_, [u8]> {
    if value.is_ascii() {
        std::borrow::Cow::Borrowed(value.as_bytes())
    } else {
        std::borrow::Cow::Owned(value.chars().map(|ch| ch as u8).collect())
    }
}

fn apply_default_headers(
    req: &mut hyper::http::request::Builder,
    detected_headers: &HashSet<&str>,
) {
    if !detected_headers.contains("user-agent") {
        *req = std::mem::take(req).header("user-agent", ["lexe ", VERSION].concat());
    }
    if !detected_headers.contains("accept-encoding") {
        *req = std::mem::take(req).header("accept-encoding", "zstd, br, gzip, deflate");
    }
    if !detected_headers.contains("accept-language") {
        *req = std::mem::take(req).header("accept-language", "*");
    }
    if !detected_headers.contains("accept") {
        *req = std::mem::take(req).header("accept", "*/*");
    }
}

fn data_content_type(input: &str) -> String {
    const DEFAULT: &str = "text/plain;charset=US-ASCII";
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
    };
    let (essence, mut rest) = input.trim().split_once(';').unwrap_or((input.trim(), ""));
    let mut out = if essence.is_empty() && !rest.is_empty() {
        "text/plain".to_string()
    } else if essence
        .trim()
        .split_once('/')
        .is_some_and(|(a, b)| token(a) && token(b))
    {
        essence.trim().to_ascii_lowercase()
    } else {
        return DEFAULT.to_string();
    };
    let mut seen = HashSet::new();
    while !rest.is_empty() {
        let Some(end) = rest.find([';', '=']) else {
            break;
        };
        let key = rest[..end].trim_start().to_ascii_lowercase();
        let separator = rest.as_bytes()[end];
        rest = &rest[end + 1..];
        if separator == b';' {
            continue;
        }
        let mut value = String::new();
        if let Some(quoted) = rest.strip_prefix('"') {
            let mut chars = quoted.chars();
            while let Some(ch) = chars.next() {
                match ch {
                    '"' => break,
                    '\\' => value.push(chars.next().unwrap_or('\\')),
                    _ => value.push(ch),
                }
            }
            rest = chars.as_str().split_once(';').map_or("", |(_, tail)| tail);
        } else {
            let (param, tail) = rest.split_once(';').unwrap_or((rest, ""));
            rest = tail;
            value.push_str(param.trim_end());
            if value.is_empty() {
                continue;
            }
        }
        if !token(&key)
            || value.chars().any(|ch| ch.is_control() && ch != '\t')
            || !seen.insert(key.clone())
        {
            continue;
        }
        out.push(';');
        out.push_str(&key);
        out.push('=');
        if token(&value) {
            out.push_str(&value);
        } else {
            out.push('"');
            out.push_str(&value.replace('\\', "\\\\").replace('"', "\\\""));
            out.push('"');
        }
    }
    out
}

fn parse_data_url<'js>(
    ctx: &Ctx<'js>,
    data_url: &str,
    method: &Method,
    fetch_start_ms: f64,
) -> Result<Response<'js>> {
    let data_url = data_url.split('#').next().unwrap_or_default();
    let (mime_type, data) = data_url
        .split_once(',')
        .ok_or_else(|| Exception::throw_type(ctx, "Invalid data URL format"))?;
    let (mime_type, is_base64) = match mime_type.rsplit_once(';') {
        Some((mime, last)) if last.trim().eq_ignore_ascii_case("base64") => (mime, true),
        _ => (mime_type, false),
    };
    let content_type = data_content_type(mime_type);
    // A data URL is a sequence of bytes, including for non-UTF-8 payloads.
    // Percent escapes are resolved before optional forgiving base64 decoding.
    let raw: std::borrow::Cow<'_, [u8]> = percent_decode_str(data).into();
    let body = if is_base64 {
        if raw.iter().any(|c| matches!(c, b'-' | b'_')) {
            return Err(Exception::throw_type(ctx, "Invalid base64 data URL"));
        }
        bytes_from_b64(raw).map_err(|_| Exception::throw_type(ctx, "Invalid base64 data URL"))?
    } else {
        raw.into_owned()
    };
    let (blob, body_len) = if method == Method::HEAD {
        (Value::new_null(ctx.clone()), 0)
    } else {
        let len = body.len() as u64;
        (
            Blob::from_bytes(body, Some(content_type.clone())).into_js(ctx)?,
            len,
        )
    };
    let url = ["data:", data_url].concat();

    let headers = Object::new(ctx.clone())?;
    headers.set("content-type", content_type)?;

    let options = Object::new(ctx.clone())?;
    options.set("url", url.as_str())?;
    options.set("headers", headers)?;

    let response = Response::from_local_url(ctx.clone(), blob, options)?;
    let end_ms = time::monotonic_elapsed_ms();
    perf::emit_resource_timing(
        ctx,
        ResourceTimingRecord {
            name: url,
            initiator_type: "fetch".to_string(),
            next_hop_protocol: String::new(),
            start_time: fetch_start_ms,
            duration: (end_ms - fetch_start_ms).max(0.0),
            worker_start: 0.0,
            redirect_start: 0.0,
            redirect_end: 0.0,
            fetch_start: fetch_start_ms,
            domain_lookup_start: fetch_start_ms,
            domain_lookup_end: fetch_start_ms,
            connect_start: fetch_start_ms,
            connect_end: fetch_start_ms,
            secure_connection_start: fetch_start_ms,
            request_start: fetch_start_ms,
            response_start: end_ms,
            response_end: end_ms,
            transfer_size: body_len,
            encoded_body_size: body_len,
            decoded_body_size: body_len,
            response_status: 200,
            delivery_type: String::new(),
        },
    );
    Ok(response)
}

fn file_url_to_path(ctx: &Ctx<'_>, rest: &str) -> Result<PathBuf> {
    let without_frag = rest.split('#').next().unwrap_or("");
    let without_query = without_frag.split('?').next().unwrap_or("");
    let raw_path = if let Some(after_slashes) = without_query.strip_prefix("//") {
        let (host, path_part) = match after_slashes.find('/') {
            Some(idx) => (&after_slashes[..idx], &after_slashes[idx..]),
            None => (after_slashes, "/"),
        };
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            return Err(Exception::throw_type(
                ctx,
                "Failed to fetch file URL: non-local hosts are not supported",
            ));
        }
        path_part
    } else {
        without_query
    };

    let decoded = percent_decode_str(raw_path).decode_utf8().or_throw(ctx)?;
    #[cfg(windows)]
    let normalized = {
        let s = decoded.as_ref();
        let bytes = s.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            s[1..].replace('/', "\\")
        } else {
            s.replace('/', "\\")
        }
    };
    #[cfg(not(windows))]
    let normalized = decoded.into_owned();

    Ok(PathBuf::from(normalized))
}

fn mime_type_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs" | "cjs") => "application/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("txt" | "md" | "ts" | "mts" | "cts") => "text/plain; charset=utf-8",
        Some("xml") => "application/xml; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("wasm") => "application/wasm",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

async fn fetch_file_url<'js>(
    ctx: &Ctx<'js>,
    full_url: &str,
    rest: &str,
    method: &Method,
    abort_receiver: Option<&mc_oneshot::Receiver<Value<'js>>>,
    fetch_start_ms: f64,
) -> Result<Response<'js>> {
    if *method != Method::GET && *method != Method::HEAD {
        return Err(Exception::throw_type(
            ctx,
            "Failed to fetch file URL: only GET and HEAD methods are supported",
        ));
    }

    let mut path = file_url_to_path(ctx, rest)?;
    // Check before metadata (including HEAD and nonexistent paths). Under
    // a scoped grant, resolve once and use the checked target for the read.
    let resolved = if lexe_utils::permissions::has("fs.read", None) {
        Ok(())
    } else {
        let original = path.to_string_lossy();
        lexe_utils::permissions::ensure_fs_read(ctx, &original)?;
        match tokio::fs::canonicalize(&path).await {
            Ok(target) => {
                lexe_utils::permissions::ensure_read_target(ctx, &original, &target)?;
                path = target;
                Ok(())
            },
            Err(err) => Err(err),
        }
    };
    let meta_result = match (resolved, abort_receiver) {
        (Err(err), _) => Err(err),
        (Ok(()), Some(abort_rx)) => select! {
            res = tokio::fs::metadata(&path) => res,
            reason = abort_rx.recv() => return Err(ctx.throw(reason)),
        },
        (Ok(()), None) => tokio::fs::metadata(&path).await,
    };

    let (status, status_text, bytes, content_len, content_type): (
        u16,
        Option<String>,
        Vec<u8>,
        Option<u64>,
        Option<&'static str>,
    ) = match meta_result {
        Ok(meta) if meta.is_dir() => (403, Some("Forbidden".into()), Vec::new(), None, None),
        Ok(meta) => {
            let mime = mime_type_for_path(&path);
            if *method == Method::HEAD {
                (
                    200,
                    Some("OK".into()),
                    Vec::new(),
                    Some(meta.len()),
                    Some(mime),
                )
            } else {
                let read_result = if let Some(abort_rx) = abort_receiver {
                    select! {
                        res = tokio::fs::read(&path) => res,
                        reason = abort_rx.recv() => return Err(ctx.throw(reason)),
                    }
                } else {
                    tokio::fs::read(&path).await
                };
                match read_result {
                    Ok(data) => {
                        let len = data.len() as u64;
                        (200, Some("OK".into()), data, Some(len), Some(mime))
                    },
                    Err(err) => match err.kind() {
                        ErrorKind::NotFound => {
                            (404, Some("Not Found".into()), Vec::new(), None, None)
                        },
                        ErrorKind::PermissionDenied | ErrorKind::IsADirectory => {
                            (403, Some("Forbidden".into()), Vec::new(), None, None)
                        },
                        _ => (
                            500,
                            Some("Internal Server Error".into()),
                            Vec::new(),
                            None,
                            None,
                        ),
                    },
                }
            }
        },
        Err(err) => match err.kind() {
            ErrorKind::NotFound => (404, Some("Not Found".into()), Vec::new(), None, None),
            ErrorKind::PermissionDenied => (403, Some("Forbidden".into()), Vec::new(), None, None),
            _ => (
                500,
                Some("Internal Server Error".into()),
                Vec::new(),
                None,
                None,
            ),
        },
    };

    let mut pairs = Vec::new();
    if let Some(len) = content_len {
        pairs.push(("content-length".to_string(), len.to_string()));
    }
    if let Some(ct) = content_type {
        pairs.push(("content-type".to_string(), ct.to_string()));
    }
    let headers = Headers::from_pairs(pairs, HeadersGuard::Response);
    let body_len = bytes.len() as u64;
    let empty_body = *method == Method::HEAD || status != 200;

    let response = Response::from_buffered_bytes(
        ctx.clone(),
        &bytes,
        status,
        status_text,
        full_url.to_string(),
        headers,
        false,
        method.to_string(),
        None,
        empty_body,
    )?;

    let end_ms = time::monotonic_elapsed_ms();
    perf::emit_resource_timing(
        ctx,
        ResourceTimingRecord {
            name: full_url.to_string(),
            initiator_type: "fetch".to_string(),
            next_hop_protocol: String::new(),
            start_time: fetch_start_ms,
            duration: (end_ms - fetch_start_ms).max(0.0),
            worker_start: 0.0,
            redirect_start: 0.0,
            redirect_end: 0.0,
            fetch_start: fetch_start_ms,
            domain_lookup_start: fetch_start_ms,
            domain_lookup_end: fetch_start_ms,
            connect_start: fetch_start_ms,
            connect_end: fetch_start_ms,
            secure_connection_start: fetch_start_ms,
            request_start: fetch_start_ms,
            response_start: end_ms,
            response_end: end_ms,
            transfer_size: body_len,
            encoded_body_size: body_len,
            decoded_body_size: body_len,
            response_status: status,
            delivery_type: String::new(),
        },
    );

    Ok(response)
}

fn fetch_blob_url<'js>(
    ctx: &Ctx<'js>,
    full_url: &str,
    rest: &str,
    method: &Method,
    fetch_start_ms: f64,
) -> Result<Response<'js>> {
    if *method != Method::GET && *method != Method::HEAD {
        return Err(Exception::throw_type(
            ctx,
            "Failed to fetch blob URL: only GET and HEAD methods are supported",
        ));
    }

    let path = rest.split('#').next().unwrap_or("");
    let Some(id) = path.strip_prefix("nodedata:") else {
        return Err(Exception::throw_type(
            ctx,
            "Failed to fetch blob URL: invalid blob URL",
        ));
    };
    if id.is_empty() || id.contains(':') {
        return Err(Exception::throw_type(
            ctx,
            "Failed to fetch blob URL: invalid blob URL",
        ));
    }

    let store_key = Symbol::new_global(ctx.clone(), "lexe.internal.blobURLStore")?;
    let store_val: Value<'js> = ctx.globals().get(store_key)?;
    let Some(store_obj) = store_val.as_object() else {
        return Err(Exception::throw_type(
            ctx,
            "Failed to fetch blob URL: blob URL not found or revoked",
        ));
    };
    let get_fn: Function<'js> = store_obj.get("get")?;
    let entry: Value<'js> = get_fn.call((This(store_obj.clone()), id))?;

    let (raw_bytes, mime_type) = if let Ok(blob) = Class::<Blob>::from_value(&entry) {
        let b = blob.borrow();
        (b.get_bytes(ctx)?, b.mime_type())
    } else if let Ok(file) = Class::<File>::from_value(&entry) {
        let f = file.borrow();
        (f.get_blob().get_bytes(ctx)?, f.mime_type())
    } else {
        return Err(Exception::throw_type(
            ctx,
            "Failed to fetch blob URL: blob URL not found or revoked",
        ));
    };

    let full_len = raw_bytes.len();
    let body = if *method == Method::HEAD {
        Vec::new()
    } else {
        raw_bytes
    };
    let body_len = body.len() as u64;
    let body_blob = Blob::from_bytes(body, Some(mime_type.clone())).into_js(ctx)?;

    let headers = Object::new(ctx.clone())?;
    headers.set("content-length", full_len.to_string())?;
    if !mime_type.is_empty() {
        headers.set("content-type", mime_type)?;
    }

    let options = Object::new(ctx.clone())?;
    options.set("url", full_url)?;
    options.set("headers", headers)?;

    let response = Response::from_local_url(ctx.clone(), body_blob, options)?;
    let end_ms = time::monotonic_elapsed_ms();
    perf::emit_resource_timing(
        ctx,
        ResourceTimingRecord {
            name: full_url.to_string(),
            initiator_type: "fetch".to_string(),
            next_hop_protocol: String::new(),
            start_time: fetch_start_ms,
            duration: (end_ms - fetch_start_ms).max(0.0),
            worker_start: 0.0,
            redirect_start: 0.0,
            redirect_end: 0.0,
            fetch_start: fetch_start_ms,
            domain_lookup_start: fetch_start_ms,
            domain_lookup_end: fetch_start_ms,
            connect_start: fetch_start_ms,
            connect_end: fetch_start_ms,
            secure_connection_start: fetch_start_ms,
            request_start: fetch_start_ms,
            response_start: end_ms,
            response_end: end_ms,
            transfer_size: body_len,
            encoded_body_size: body_len,
            decoded_body_size: body_len,
            response_status: 200,
            delivery_type: String::new(),
        },
    );
    Ok(response)
}

fn build_request<'js>(
    ctx: &Ctx<'js>,
    method: &hyper::Method,
    uri: &Uri,
    headers: Option<&Headers>,
    body: Option<&RequestBody<'js>>,
    drop_body_headers: bool,
    same_origin: bool,
) -> Result<Request<BoxBody<Bytes, HyperBodyError>>> {
    if let Some(scheme) = uri.scheme_str() {
        if !matches!(scheme, "http" | "https") {
            return Err(Exception::throw_type(ctx, "Invalid scheme in URL"));
        }

        if let ("http", Some(port)) = (scheme, uri.authority().and_then(|a| a.port_u16())) {
            if BLOCKED_PORTS.contains(&port) {
                return Err(Exception::throw_type(ctx, "Invalid port in URL"));
            }
        }
    }

    let mut req = Request::builder().method(method).uri(uri.clone());

    let mut detected_headers = HashSet::new();

    if let Some(headers) = headers {
        for (header_name, value) in headers.iter() {
            detected_headers.insert(header_name);
            // A rewritten GET also loses the old body's framing. Content-Length
            // is separate from the four Fetch request-body header names.
            if drop_body_headers
                && (header_name == "content-length" || is_request_body_header_name(header_name))
            {
                continue;
            }
            if !same_origin && is_cors_non_wildcard_request_header_name(header_name) {
                continue;
            }
            req = req.header(header_name, header_bytes(value).as_ref())
        }
    }

    apply_default_headers(&mut req, &detected_headers);

    // Build the body
    let box_body: BoxBody<Bytes, HyperBodyError> = match body {
        Some(RequestBody::Static(body)) => {
            BoxBody::new(body.clone().map_err(|never: Infallible| match never {}))
        },
        Some(RequestBody::Stream(_)) => {
            unreachable!("Streaming bodies are handled by send_stream")
        },
        None => BoxBody::new(Full::default().map_err(|never: Infallible| match never {})),
    };

    let mut request = req.body(box_body).or_throw(ctx)?;
    if let Some(headers) = headers {
        headers.apply_spelling(ctx, &mut request)?;
    }
    Ok(request)
}

struct StreamingBody {
    rx: tokio::sync::mpsc::Receiver<std::result::Result<Bytes, HyperBodyError>>,
}

impl http_body::Body for StreamingBody {
    type Data = Bytes;
    type Error = HyperBodyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<http_body::Frame<Self::Data>, Self::Error>>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(bytes))) => Poll::Ready(Some(Ok(http_body::Frame::data(bytes)))),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.rx.is_closed() && self.rx.is_empty()
    }
}

fn is_same_origin(uri: &Uri, initial_uri: &Uri) -> bool {
    is_same_scheme(uri, initial_uri)
        && is_same_host(uri, initial_uri)
        && is_same_port(uri, initial_uri)
}

fn is_same_scheme(uri: &Uri, initial_uri: &Uri) -> bool {
    uri.scheme() == initial_uri.scheme()
}

fn is_same_host(uri: &Uri, initial_uri: &Uri) -> bool {
    uri.host() == initial_uri.host()
}

fn is_same_port(uri: &Uri, initial_uri: &Uri) -> bool {
    uri.authority().and_then(|a| a.port()) == initial_uri.authority().and_then(|a| a.port())
}

fn should_change_method(prev_status: u16, method: &Method) -> bool {
    if matches!(prev_status, 301 | 302) {
        return *method == Method::POST;
    }

    if prev_status == 303 {
        return !matches!(*method, Method::GET | Method::HEAD);
    }

    false
}

fn is_request_body_header_name(key: &str) -> bool {
    matches!(
        key,
        "content-encoding" | "content-language" | "content-location" | "content-type"
    )
}

fn is_cors_non_wildcard_request_header_name(key: &str) -> bool {
    matches!(
        key,
        "authorization" | "proxy-authorization" | "cookie" | "host"
    )
}

// Static uploads are acquired synchronously, then resolved once before
// sending. Redirects and 421 retries only retain owned, immutable bytes.
pub(crate) enum RequestBody<'js, B = Full<Bytes>> {
    Static(B),
    Stream(Class<'js, ReadableStream<'js>>),
}

#[derive(Default)]
struct Referrer {
    source: Option<url::Url>,
    policy: String,
}

impl Referrer {
    fn new(ctx: &Ctx<'_>, value: Option<String>, policy: String) -> Result<Self> {
        if !super::request::valid_referrer_policy(&policy) {
            return Err(Exception::throw_type(ctx, "Invalid referrerPolicy option"));
        }
        let Some(value) = value.filter(|v| !v.is_empty() && v != "about:client") else {
            return Ok(Self::default());
        };
        let mut url = url::Url::parse(&value)
            .map_err(|_| Exception::throw_type(ctx, "Invalid referrer URL"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Ok(Self::default());
        }
        let _ = url.set_password(None);
        let _ = url.set_username("");
        url.set_fragment(None);
        Ok(Self {
            source: Some(url),
            policy,
        })
    }

    fn for_target(&mut self, uri: &Uri) -> Option<&str> {
        let source = self.source.as_ref()?;
        let target = url::Url::parse(&uri.to_string()).ok()?;
        let cross = source.origin() != target.origin();
        let downgrade = source.scheme() == "https" && target.scheme() == "http";
        let origin_only = match self.policy.as_str() {
            "no-referrer" => return self.clear(),
            "same-origin" if cross => return self.clear(),
            "no-referrer-when-downgrade" if downgrade => return self.clear(),
            "origin" => true,
            "origin-when-cross-origin" => cross,
            "strict-origin" | "strict-origin-when-cross-origin" | "" => {
                if downgrade {
                    return self.clear();
                }
                cross || self.policy == "strict-origin"
            },
            _ => false,
        };
        let source = self.source.as_mut()?;
        if origin_only || source.as_str().len() > 4096 {
            source.set_path("/");
            source.set_query(None);
        }
        Some(source.as_str())
    }

    fn clear(&mut self) -> Option<&str> {
        self.source = None;
        None
    }

    fn redirect(&mut self, headers: &hyper::HeaderMap) {
        for value in headers.get_all("referrer-policy") {
            if let Ok(value) = value.to_str() {
                for token in value.split(',') {
                    let policy = token.trim().to_ascii_lowercase();
                    if !policy.is_empty() && super::request::valid_referrer_policy(&policy) {
                        self.policy = policy;
                    }
                }
            }
        }
    }
}

struct FetchOptions<'js> {
    method: hyper::Method,
    url: String,
    headers: Option<Headers>,
    body: Option<RequestBody<'js, BodyRead<'js>>>,
    abort_receiver: Option<mc_oneshot::Receiver<Value<'js>>>,
    redirect: String,
    referrer: Referrer,
    integrity: String,
    agent: Option<Class<'js, Agent>>,
}

fn get_fetch_options<'js>(
    ctx: &Ctx<'js>,
    resource: Value<'js>,
    opts: Opt<Value<'js>>,
) -> Result<FetchOptions<'js>> {
    let mut url = None;
    let mut resource_opts = None;
    let mut resource_request: Option<Class<'js, FetchRequest<'js>>> = None;
    let mut arg_opts = None;
    let mut headers = None;
    let mut method = None;
    let mut body = None;
    let mut abort_receiver = None;
    let mut redirect = String::from("follow");
    let mut integrity = String::from("");
    let mut agent = None;

    if let Some(obj) = resource.as_object() {
        let obj = obj.clone();
        if let Some(req_cls) = Class::<FetchRequest>::from_object(&obj) {
            resource_request = Some(req_cls);
            resource_opts = Some(obj);
        } else if let Some(to_string) = obj.get::<_, Option<Function>>(PredefinedAtom::ToString)? {
            url = Some(to_string.call::<_, String>((This(obj),))?);
        } else {
            resource_opts = Some(obj);
        }
    } else {
        url = Some(resource.get::<Coerced<String>>()?.to_string());
    }

    if let Some(options) = opts.0 {
        arg_opts = options.into_object();
    }

    let referrer = Referrer::new(
        ctx,
        get_option::<String>("referrer", arg_opts.as_ref(), resource_opts.as_ref())?,
        get_option::<String>("referrerPolicy", arg_opts.as_ref(), resource_opts.as_ref())?
            .unwrap_or_default(),
    )?;

    if resource_opts.is_some() || arg_opts.is_some() {
        if let Some(method_opt) =
            get_option::<String>("method", arg_opts.as_ref(), resource_opts.as_ref())?
        {
            method = Some(super::request::parse_method(ctx, &method_opt)?);
        }

        if let Some(url_opt) =
            get_option::<String>("url", arg_opts.as_ref(), resource_opts.as_ref())?
        {
            url = Some(url_opt);
        }

        if let Some(headers_op) =
            get_option::<Value>("headers", arg_opts.as_ref(), resource_opts.as_ref())?
        {
            headers = Some(Headers::from_value(ctx, headers_op, HeadersGuard::None)?);
        }

        if let Some(signal) =
            get_option::<Class<AbortSignal>>("signal", arg_opts.as_ref(), resource_opts.as_ref())?
        {
            let signal = signal.try_borrow()?;
            if signal.aborted() {
                if let Some(reason) = signal.reason() {
                    return Err(ctx.throw(reason));
                }
            }
            abort_receiver = Some(signal.sender.subscribe());
        }

        if let Some(redirect_opt) =
            get_option::<String>("redirect", arg_opts.as_ref(), resource_opts.as_ref())?
        {
            let redirect_str = redirect_opt.as_str();
            if !matches!(redirect_str, "follow" | "manual" | "error") {
                return Err(Exception::throw_type(
                    ctx,
                    &["Invalid redirect option: ", redirect_str].concat(),
                ));
            }
            redirect = redirect_opt;
        }

        if let Some(integrity_opt) =
            get_option::<Coerced<String>>("integrity", arg_opts.as_ref(), resource_opts.as_ref())?
        {
            integrity.push_str(&integrity_opt.0);
        }

        if let Some(agent_opt) =
            get_option::<Class<'js, Agent>>("agent", arg_opts.as_ref(), resource_opts.as_ref())?
        {
            agent = Some(agent_opt);
        }
    }

    let url = match url {
        Some(url) => url,
        None => return Err(Exception::throw_reference(ctx, "Missing required url")),
    };

    let method = method.unwrap_or_default();
    let duplex = get_option::<Coerced<String>>("duplex", arg_opts.as_ref(), None)?;
    if let Some(Coerced(value)) = &duplex {
        if value != "half" {
            return Err(Exception::throw_type(
                ctx,
                &format!("Invalid duplex option: {value}"),
            ));
        }
    }

    // Validate overrides before consuming a Request. Avoid invoking the
    // Request.body getter when a body override is supplied.
    let init_body = get_option::<Value>(
        "body",
        arg_opts.as_ref(),
        resource_opts
            .as_ref()
            .filter(|_| resource_request.is_none()),
    )?;
    if let Some(value) = init_body {
        if matches!(method, Method::GET | Method::HEAD) {
            return Err(Exception::throw_type(
                ctx,
                "Request with GET/HEAD method cannot have body",
            ));
        }
        let (source, mime) = body_helpers::extract_body(ctx, value, MIME_TYPE_TEXT)?;
        if let Some(ct) = mime {
            let h = headers.get_or_insert_with(Headers::default);
            if !h.has(ctx.clone(), "content-type".into())? {
                h.set(ctx.clone(), "content-type".into(), ct.into_js(ctx)?)?;
            }
        }
        body = Some(match source {
            BodyInit::Stream(stream) => {
                if duplex.is_none() {
                    return Err(Exception::throw_type(
                        ctx,
                        "Failed to execute 'fetch': The duplex option must be specified as 'half' when sending a ReadableStream body.",
                    ));
                }
                RequestBody::Stream(stream)
            },
            BodyInit::Blob(value) => {
                let ctx = ctx.clone();
                let read: BodyRead =
                    Box::pin(async move { body_helpers::body_bytes(&ctx, &value).map(Some) });
                RequestBody::Static(read)
            },
            BodyInit::Bytes(bytes) => {
                let read: BodyRead = Box::pin(std::future::ready(Ok(Some(bytes))));
                RequestBody::Static(read)
            },
        });
    } else if let Some(req) = resource_request {
        body = req.borrow().take_body_for_fetch(ctx, &method)?;
    }
    Ok(FetchOptions {
        method,
        url,
        headers,
        body,
        abort_receiver,
        redirect,
        referrer,
        integrity,
        agent,
    })
}

fn get_option<'js, V: FromJs<'js> + Sized>(
    arg: &str,
    a: Option<&Object<'js>>,
    b: Option<&Object<'js>>,
) -> Result<Option<V>> {
    if let Some(opt) = a {
        if let Some(value) = opt.get::<_, Option<V>>(arg)? {
            return Ok(Some(value));
        }
    }

    if let Some(opt) = b {
        if let Some(value) = opt.get::<_, Option<V>>(arg)? {
            return Ok(Some(value));
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    #[cfg(any(
        feature = "tls-ring",
        feature = "tls-aws-lc",
        all(feature = "tls-graviola", target_arch = "x86_64")
    ))]
    use lexe_http::{HttpModule, HttpsModule};
    use lexe_test::test_async_with;
    #[cfg(any(
        feature = "tls-ring",
        feature = "tls-aws-lc",
        all(feature = "tls-graviola", target_arch = "x86_64")
    ))]
    use lexe_test::{call_test, ModuleEvaluator};
    use rquickjs::{prelude::Promise, CatchResultExt};
    use wiremock::{matchers, Mock, MockServer, ResponseTemplate};

    use super::*;

    #[test]
    fn test_header_bytes_roundtrip() {
        let mut fields = hyper::HeaderMap::new();
        fields.insert(
            "x-bytes",
            hyper::header::HeaderValue::from_bytes(b"o\xff\x80").unwrap(),
        );
        let headers = Headers::from_http_headers(&fields, HeadersGuard::Immutable).unwrap();
        let (_, field) = headers.iter().next().unwrap();
        assert_eq!(header_bytes(field).as_ref(), b"o\xff\x80");
    }

    #[test]
    fn test_should_change_method() {
        // Test cases for prev_status being 301 or 302
        assert!(should_change_method(301, &Method::POST));
        assert!(should_change_method(302, &Method::POST));

        assert!(!should_change_method(301, &Method::GET));
        assert!(!should_change_method(302, &Method::GET));
        assert!(!should_change_method(301, &Method::HEAD));
        assert!(!should_change_method(302, &Method::HEAD));

        // Test cases for prev_status being 303
        assert!(should_change_method(303, &Method::POST));

        assert!(!should_change_method(303, &Method::GET));
        assert!(!should_change_method(303, &Method::HEAD));

        // Test case for other prev_status values
        assert!(!should_change_method(200, &Method::POST));
        assert!(!should_change_method(404, &Method::GET));
    }

    #[test]
    fn test_is_request_body_header_name() {
        assert!(is_request_body_header_name("content-encoding"));
        assert!(is_request_body_header_name("content-language"));
        assert!(is_request_body_header_name("content-location"));
        assert!(is_request_body_header_name("content-type"));

        assert!(!is_request_body_header_name("content-length"));
        assert!(!is_request_body_header_name("accept"));
    }

    #[test]
    fn test_is_same_origin() {
        let uri1 = Uri::from_static("https://example.com:8080/path");
        let uri2 = Uri::from_static("https://example.com:8080/path");

        assert!(is_same_origin(&uri1, &uri2));

        let uri3 = Uri::from_static("http://example.com/path");
        let uri4 = Uri::from_static("https://example.com/path");

        assert!(!is_same_origin(&uri3, &uri4));

        let uri5 = Uri::from_static("https://example.com:8080/path");
        let uri6 = Uri::from_static("https://example.org:8080/path");

        assert!(!is_same_origin(&uri5, &uri6));

        let uri7 = Uri::from_static("https://example.com:8080/path");
        let uri8 = Uri::from_static("https://example.com:8081/path");

        assert!(!is_same_origin(&uri7, &uri8));
    }

    #[test]
    fn test_is_same_scheme() {
        let uri1 = Uri::from_static("https://example.com");
        let uri2 = Uri::from_static("https://example.com");

        assert!(is_same_scheme(&uri1, &uri2));

        let uri3 = Uri::from_static("http://example.com");
        let uri4 = Uri::from_static("https://example.com");

        assert!(!is_same_scheme(&uri3, &uri4));
    }

    #[test]
    fn test_is_same_host() {
        let uri1 = Uri::from_static("https://example.com");
        let uri2 = Uri::from_static("https://example.com");

        assert!(is_same_host(&uri1, &uri2));

        let uri3 = Uri::from_static("https://example.com");
        let uri4 = Uri::from_static("https://example.org");

        assert!(!is_same_host(&uri3, &uri4));
    }

    #[test]
    fn test_is_same_port() {
        let uri1 = Uri::from_static("https://example.com:8080");
        let uri2 = Uri::from_static("https://example.com:8080");

        assert!(is_same_port(&uri1, &uri2));

        let uri3 = Uri::from_static("https://example.com:8080");
        let uri4 = Uri::from_static("https://example.com:9090");

        assert!(!is_same_port(&uri3, &uri4));

        let uri5 = Uri::from_static("https://example.com");
        let uri6 = Uri::from_static("https://example.com");

        assert!(is_same_port(&uri5, &uri6));

        let uri7 = Uri::from_static("https://example.com:8080");
        let uri8 = Uri::from_static("https://example.com");

        assert!(!is_same_port(&uri7, &uri8));
    }

    #[tokio::test]
    async fn test_fetch_function() {
        let mock_server = MockServer::start().await;
        let welcome_message = "Hello, lexe!";

        Mock::given(matchers::path("expect/200/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(String::from_utf8(welcome_message.into()).unwrap()),
            )
            .mount(&mock_server)
            .await;

        Mock::given(matchers::path("expect/301/"))
            .respond_with(ResponseTemplate::new(301).insert_header(
                "location",
                format!("http://{}/{}", mock_server.address(), "expect/200/"),
            ))
            .mount(&mock_server)
            .await;

        Mock::given(matchers::path("expect/302/"))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "location",
                format!("http://{}/{}", mock_server.address(), "expect/200/"),
            ))
            .mount(&mock_server)
            .await;

        Mock::given(matchers::path("expect/303/"))
            .respond_with(ResponseTemplate::new(303).insert_header(
                "location",
                format!("http://{}/{}", mock_server.address(), "expect/200/"),
            ))
            .mount(&mock_server)
            .await;

        Mock::given(matchers::path("expect/304/"))
            .respond_with(ResponseTemplate::new(304).insert_header(
                "location",
                format!("http://{}/{}", mock_server.address(), "expect/200/"),
            ))
            .mount(&mock_server)
            .await;

        Mock::given(matchers::path("expect/location/"))
            .respond_with(ResponseTemplate::new(200).insert_header(
                "location",
                format!("http://{}/{}", mock_server.address(), "expect/200/"),
            ))
            .mount(&mock_server)
            .await;

        let mut data: Vec<u8> = Vec::new();
        lexe_compression::zstd::encoder(welcome_message.as_bytes(), 3)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        Mock::given(matchers::path("content-encoding/zstd/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .append_header("content-encoding", "zstd")
                    .set_body_raw(data.to_owned(), "text/plain"),
            )
            .mount(&mock_server)
            .await;

        let mut data: Vec<u8> = Vec::new();
        lexe_compression::brotli::encoder(welcome_message.as_bytes())
            .read_to_end(&mut data)
            .unwrap();
        Mock::given(matchers::path("content-encoding/br/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .append_header("content-encoding", "br")
                    .set_body_raw(data.to_owned(), "text/plain"),
            )
            .mount(&mock_server)
            .await;

        let mut data: Vec<u8> = Vec::new();
        lexe_compression::gz::encoder(
            welcome_message.as_bytes(),
            lexe_compression::gz::Compression::default(),
        )
        .read_to_end(&mut data)
        .unwrap();
        Mock::given(matchers::path("content-encoding/gzip/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .append_header("content-encoding", "gzip")
                    .set_body_raw(data.to_owned(), "text/plain"),
            )
            .mount(&mock_server)
            .await;

        let mut data: Vec<u8> = Vec::new();
        lexe_compression::zlib::encoder(
            welcome_message.as_bytes(),
            lexe_compression::zlib::Compression::default(),
        )
        .read_to_end(&mut data)
        .unwrap();
        Mock::given(matchers::path("content-encoding/deflate/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .append_header("content-encoding", "deflate")
                    .set_body_raw(data.to_owned(), "text/plain"),
            )
            .mount(&mock_server)
            .await;

        // NOTE: A minimum redirect test pattern was created. Please add more as needed.
        test_async_with(|ctx| {
            crate::init(&ctx).unwrap();
            Box::pin(async move {
                let globals = ctx.globals();
                let run = async {
                    let fetch: Function = globals.get("fetch")?;

                    let headers = Object::new(ctx.clone())?;
                    headers.set("content-encoding", "gzip")?;
                    headers.set("content-language", "en")?;
                    headers.set("content-location", "/documents/foo.txt")?;
                    headers.set("content-type", "text/plain")?;
                    headers.set("authorization", "Basic YWxhZGRpbjpvcGVuc2VzYW1l")?;

                    let options = Object::new(ctx.clone())?;
                    options.set("redirect", "follow")?;
                    options.set("headers", headers.clone())?;

                    // Method: GET, Redirect Pattern: None
                    options.set("method", "GET")?;
                    let url = format!("http://{}/expect/200/", mock_server.address().clone());

                    let response_promise: Promise = fetch.call((url, options.clone()))?;
                    let response: Class<Response> = response_promise.into_future().await?;
                    let response = response.borrow_mut();
                    let response_text = response.text(ctx.clone()).await?;

                    assert_eq!(response.status(), 200);
                    assert_eq!(
                        response.url(),
                        format!("http://{}/expect/200/", mock_server.address().clone())
                    );
                    assert!(!response.redirected());
                    assert_eq!(response_text, welcome_message);

                    // Method: GET, Redirect Pattern: 301 -> 200
                    options.set("method", "GET")?;
                    let url = format!("http://{}/expect/301/", mock_server.address().clone());

                    let response_promise: Promise = fetch.call((url, options.clone()))?;
                    let response: Class<Response> = response_promise.into_future().await?;
                    let response = response.borrow();

                    assert_eq!(response.status(), 200);
                    assert_eq!(
                        response.url(),
                        format!("http://{}/expect/200/", mock_server.address().clone())
                    );
                    assert!(response.redirected());

                    // Method: GET, Redirect Pattern: 302 -> 200
                    options.set("method", "GET")?;
                    let url = format!("http://{}/expect/302/", mock_server.address().clone());

                    let response_promise: Promise = fetch.call((url, options.clone()))?;
                    let response: Class<Response> = response_promise.into_future().await?;
                    let response = response.borrow();

                    assert_eq!(response.status(), 200);
                    assert_eq!(
                        response.url(),
                        format!("http://{}/expect/200/", mock_server.address().clone())
                    );
                    assert!(response.redirected());

                    // Method: GET, Redirect Pattern: 303 -> 200
                    options.set("method", "GET")?;
                    let url = format!("http://{}/expect/303/", mock_server.address().clone());

                    let response_promise: Promise = fetch.call((url, options.clone()))?;
                    let response: Class<Response> = response_promise.into_future().await?;
                    let response = response.borrow();

                    assert_eq!(response.status(), 200);
                    assert_eq!(
                        response.url(),
                        format!("http://{}/expect/200/", mock_server.address().clone())
                    );
                    assert!(response.redirected());

                    // Method: GET, Non-redirect status with location header (304) - should NOT follow
                    options.set("method", "GET")?;
                    let url = format!("http://{}/expect/location/", mock_server.address().clone());

                    let response_promise: Promise = fetch.call((url, options.clone()))?;
                    let response: Class<Response> = response_promise.into_future().await?;
                    let response = response.borrow();

                    assert_eq!(response.status(), 200);
                    assert_eq!(
                        response.url(),
                        format!("http://{}/expect/location/", mock_server.address().clone())
                    );
                    assert!(!response.redirected());

                    // Content-Encoding: zstd
                    let url = format!(
                        "http://{}/content-encoding/zstd/",
                        mock_server.address().clone()
                    );

                    let response_promise: Promise = fetch.call((url, options.clone()))?;
                    let response: Class<Response> = response_promise.into_future().await?;
                    let response = response.borrow_mut();
                    let response_text = response.text(ctx.clone()).await?;

                    assert_eq!(response_text, welcome_message);

                    // Content-Encoding: br
                    let url = format!(
                        "http://{}/content-encoding/br/",
                        mock_server.address().clone()
                    );

                    let response_promise: Promise = fetch.call((url, options.clone()))?;
                    let response: Class<Response> = response_promise.into_future().await?;
                    let response = response.borrow_mut();
                    let response_text = response.text(ctx.clone()).await?;

                    assert_eq!(response_text, welcome_message);

                    // Content-Encoding: gzip
                    let url = format!(
                        "http://{}/content-encoding/gzip/",
                        mock_server.address().clone()
                    );

                    let response_promise: Promise = fetch.call((url, options.clone()))?;
                    let response: Class<Response> = response_promise.into_future().await?;
                    let response = response.borrow_mut();
                    let response_text = response.text(ctx.clone()).await?;

                    assert_eq!(response_text, welcome_message);

                    // Content-Encoding: deflate
                    let url = format!(
                        "http://{}/content-encoding/deflate/",
                        mock_server.address().clone()
                    );

                    let response_promise: Promise = fetch.call((url, options.clone()))?;
                    let response: Class<Response> = response_promise.into_future().await?;
                    let response = response.borrow_mut();
                    let response_text = response.text(ctx.clone()).await?;

                    assert_eq!(response_text, welcome_message);

                    Ok(())
                };
                run.await.catch(&ctx).unwrap();
            })
        })
        .await;
    }

    #[cfg(any(
        feature = "tls-ring",
        feature = "tls-aws-lc",
        all(feature = "tls-graviola", target_arch = "x86_64")
    ))]
    fn register_https(m: lexe_test_net::ModuleBuilder) -> lexe_test_net::ModuleBuilder {
        m.with_global(|ctx| {
            // The workspace build already registers fetch via the default
            // builder. The standalone test build enables fewer modules.
            if !ctx
                .globals()
                .contains_key(crate::RESPONSE_BRAND_CHECK_KEY)?
            {
                crate::init(ctx)?;
            }
            Ok(())
        })
        .with_module(lexe_net::NetModule)
        .with_module(lexe_tls::TlsModule)
        .with_module(HttpModule)
        .with_module(HttpsModule)
    }

    #[cfg(any(
        feature = "tls-ring",
        feature = "tls-aws-lc",
        all(feature = "tls-graviola", target_arch = "x86_64")
    ))]
    #[tokio::test]
    async fn test_fetch_tls() {
        let mock_server = lexe_test_tls::MockServer::start().await.unwrap();
        let addr = mock_server.address().to_string();
        let ca = mock_server.ca().to_string();

        lexe_test_net::test_with_net(register_https, |ctx| {
            Box::pin(async move {
                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test",
                    r#"
                        import { Agent } from 'https';

                        export async function test(addr, ca) {
                            const response = await fetch(`https://${addr}/echo`, {
                                method: "POST",
                                body: "Hello, lexe!",
                                agent: new Agent({
                                    ca: ca
                                }),
                            });
                            const text = await response.text();
                            return text;
                        }
                    "#,
                )
                .await
                .unwrap();

                let result = call_test::<String, _>(&ctx, &module, (addr, ca)).await;

                assert_eq!(result, "Hello, lexe!");
            })
        })
        .await;
    }

    #[cfg(any(
        feature = "tls-ring",
        feature = "tls-aws-lc",
        all(feature = "tls-graviola", target_arch = "x86_64")
    ))]
    #[tokio::test]
    async fn test_fetch_ignore_certificate_errors() {
        let mock_server = lexe_test_tls::MockServer::start().await.unwrap();
        let addr = mock_server.address().to_string();

        lexe_test_net::test_with_net(register_https, |ctx| {
            Box::pin(async move {
                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test",
                    r#"
                        import { Agent } from 'https';

                        export async function test(addr) {
                            const response = await fetch(`https://${addr}/echo`, {
                                method: "POST",
                                body: "Hello, lexe!",
                                agent: new Agent({
                                    rejectUnauthorized: false,
                                }),
                            });
                            const text = await response.text();
                            return text;
                        }
                    "#,
                )
                .await
                .unwrap();

                let result = call_test::<String, _>(&ctx, &module, (addr,)).await;

                assert_eq!(result, "Hello, lexe!");
            })
        })
        .await;
    }
}
