// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    result::Result as StdResult,
    str::FromStr,
};

use lexe_events::Emitter;
use lexe_stream::{readable::ReadableStream, writable::WritableStream};
use lexe_utils::{
    module::{export_default, ModuleInfo},
    result::ResultExt,
};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    prelude::{Func, Opt, This},
    Class, Ctx, Function, Object, Result, Value,
};
#[cfg(windows)]
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions as NamedPipeServerOptions};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::oneshot::Receiver,
};

pub use self::security::{
    check_network_access, ensure_access, get_allow_list, get_deny_list, set_allow_list,
    set_deny_list,
};

mod blocklist;
mod listener;
pub use listener::ListenOptions;
mod security;
mod server;
mod socket;
mod transport;

pub use self::blocklist::BlockList;
pub use self::server::Server;
pub use self::socket::lookup_addresses;
pub use self::socket::{
    apply_keep_alive, apply_tcp_options, parse_port_value, prepare_keep_alive_option,
    prepare_no_delay_option, reset_tcp_linger, Socket, TcpSocketOptions, TransportState,
};
pub use self::transport::{take_transport, PrefixedTcpStream, TransportHalves};

const LOCALHOST: &str = "localhost";

/// Snapshot the count before entering JS. A next-tick callback may close
/// the same server, so callers must have released all class borrows.
pub fn defer_connection_count<'js>(
    ctx: &Ctx<'js>,
    callback: Opt<Value<'js>>,
    count: usize,
) -> Result<()> {
    let callback = callback
        .0
        .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    lexe_utils::ctx::next_tick(ctx, callback, (rquickjs::Null, count))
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
    #[allow(clippy::inherent_to_string)]
    pub fn to_string(&self) -> String {
        String::from(match self {
            ReadyState::Opening => "opening",
            ReadyState::Open => "open",
            ReadyState::Closed => "closed",
            ReadyState::ReadOnly => "readOnly",
            ReadyState::WriteOnly => "writeOnly",
        })
    }
}

pub enum NetStream {
    Tcp((TcpStream, SocketAddr)),
    #[cfg(unix)]
    Unix((UnixStream, tokio::net::unix::SocketAddr)),
    #[cfg(windows)]
    NamedPipe(NamedPipeServer),
}

impl NetStream {
    /// Adopt a connected socket received from a cluster primary. Duplicate
    /// it before returning to JS, since the IPC lease ends with dispatch.
    #[cfg(unix)]
    pub fn from_cluster(fd: i32) -> std::io::Result<Self> {
        let socket = socket2::Socket::from(lexe_utils::io::duplicate_fd(fd)?);
        if socket.r#type()? != socket2::Type::STREAM {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let peer = socket.peer_addr()?;
        socket.set_nonblocking(true)?;
        if let Some(peer) = peer.as_socket() {
            return Ok(Self::Tcp((TcpStream::from_std(socket.into())?, peer)));
        }
        if !peer.is_unix() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let stream = UnixStream::from_std(socket.into())?;
        let peer = stream.peer_addr()?;
        Ok(Self::Unix((stream, peer)))
    }
    pub fn drop_info<'js>(&self, ctx: &Ctx<'js>) -> Result<Object<'js>> {
        let obj = Object::new(ctx.clone())?;
        if let NetStream::Tcp((stream, remote)) = self {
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

    fn start<'js>(
        self,
        socket: &Class<'js, Socket<'js>>,
        ctx: &Ctx<'js>,
        allow_half_open: bool,
    ) -> Result<(Receiver<bool>, Receiver<bool>)> {
        match self {
            NetStream::Tcp((stream, peer)) => {
                // accept already supplied the peer. A reset between accept
                // and dispatch can make a later getpeername fail.
                Socket::set_address_pair(socket, ctx, Ok(peer), stream.local_addr())?;
                Socket::process_tcp_stream(socket, ctx, stream, allow_half_open)
            },
            #[cfg(unix)]
            NetStream::Unix((stream, _)) => {
                Socket::process_unix_stream(socket, ctx, stream, allow_half_open)
            },
            #[cfg(windows)]
            NetStream::NamedPipe(pipe) => {
                Socket::mark_connected(socket);
                Socket::process_io(socket, ctx, pipe, allow_half_open)
            },
        }
    }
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

impl Listener {
    async fn accept_io(&mut self) -> std::io::Result<NetStream> {
        match self {
            Listener::Tcp(tcp) => tcp
                .accept()
                .await
                .map(|(stream, addr)| NetStream::Tcp((stream, addr))),
            #[cfg(unix)]
            Listener::Unix(unix) => unix
                .accept()
                .await
                .map(|(stream, addr)| NetStream::Unix((stream, addr))),
            #[cfg(windows)]
            Listener::NamedPipe { path, server } => {
                server.connect().await?;
                let next = NamedPipeServerOptions::new().create(path.as_str())?;
                let connected = std::mem::replace(server, next);
                Ok(NetStream::NamedPipe(connected))
            },
        }
    }
}

pub fn get_hostname(host: &str, port: u16) -> String {
    [host, itoa::Buffer::new().format(port)].join(":")
}

pub fn get_address_parts(
    ctx: &Ctx,
    addr: StdResult<SocketAddr, std::io::Error>,
) -> Result<(String, u16, String)> {
    let addr = addr.or_throw(ctx)?;
    Ok((
        addr.ip().to_string(),
        addr.port(),
        String::from(if addr.is_ipv4() { "IPv4" } else { "IPv6" }),
    ))
}

/// An I/O error on one half must wake the other half, even if a JS error
/// listener handled it. During handoff the new transport owns both halves.
pub async fn join_socket_io<'js, S>(
    ctx: &Ctx<'js>,
    socket: &Class<'js, S>,
    mut readable_done: Receiver<bool>,
    mut writable_done: Receiver<bool>,
    detached: fn(&S) -> bool,
) -> Result<bool>
where
    S: ReadableStream<'js> + WritableStream<'js>,
{
    let (readable_res, writable_res) = tokio::select! {
        r = &mut readable_done => {
            if matches!(r, Ok(true)) && !detached(&socket.borrow()) {
                WritableStream::destroy(This(socket.clone()), Opt(None));
            }
            let w = writable_done.await;
            (r, w)
        },
        w = &mut writable_done => {
            if matches!(w, Ok(true)) && !detached(&socket.borrow()) {
                ReadableStream::destroy(This(socket.clone()), Opt(None));
            }
            let r = readable_done.await;
            (r, w)
        },
    };
    let had_error = readable_res.or_throw_msg(ctx, "Readable sender dropped")?
        || writable_res.or_throw_msg(ctx, "Writable sender dropped")?;
    Ok(had_error)
}

/// Node-compatible scope / zone-id character set for `ip%zone`.
///
/// Empirically Node accepts ASCII alphanumerics plus `.`, `:`, and `-`
/// (`fe80::1%lo0`, `fe80::1%a:b`, `fe80::1%a.b`, `fe80::1%a-b`) and rejects
/// `_`, `/`, and non-ASCII (e.g. `fe80::1%🚀`).
fn is_valid_ipv6_zone_id(zone: &str) -> bool {
    !zone.is_empty()
        && zone
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'-'))
}

/// Node-compatible `net.isIP(input)` → `0 | 4 | 6`.
///
/// Node coerces the input with `String(input)` only after checking it is a
/// string or a typed array: a `Buffer`/`Uint8Array` of ASCII digits and a
/// `new String("1.2.3.4")` both pass, while `null`, numbers, plain objects and
/// arrays all return `0` (`internal/net` → `isIP`). It never throws.
///
/// IPv6 zone IDs (`fe80::1%lo0`) are accepted only when:
/// - there is exactly one `%`
/// - the zone id is non-empty and uses the allowed character set
/// - the host part is a valid IPv6 address (IPv4 must not carry a zone id)
pub fn is_ip<'js>(ctx: Ctx<'js>, value: Value<'js>) -> i32 {
    let input = match coerce_address_input(&ctx, &value) {
        Some(input) => input,
        None => return 0,
    };
    if input.is_empty() || input.chars().any(|c| c.is_whitespace()) {
        return 0;
    }

    if !input.contains('%') {
        if Ipv4Addr::from_str(&input).is_ok() {
            return 4;
        }
        if Ipv6Addr::from_str(&input).is_ok() {
            return 6;
        }
        return 0;
    }

    // Zone ID form: only IPv6%zone with a single non-empty zone segment.
    let mut parts = input.split('%');
    let Some(host) = parts.next() else {
        return 0;
    };
    let Some(zone) = parts.next() else {
        return 0;
    };
    // Reject empty zone (`fe80::1%`) and multiple `%` (`fe80::1%a%b`).
    if parts.next().is_some() || !is_valid_ipv6_zone_id(zone) {
        return 0;
    }
    // IPv4 with zone is never valid (Node returns 0 for `127.0.0.1%x`).
    if Ipv4Addr::from_str(host).is_ok() {
        return 0;
    }
    if Ipv6Addr::from_str(host).is_ok() {
        return 6;
    }
    0
}

/// Coerce a `net.isIP` argument the way Node does: strings, `String` objects
/// and typed arrays are stringified; anything else is rejected.
///
/// Node's check is `typeof input === 'string' || isArrayBufferView(input)` and
/// then `String(input)` — so `Buffer.from("1.2.3.4")` passes and `null`,
/// numbers, plain objects and arrays do not.
fn coerce_address_input<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Option<String> {
    if let Some(s) = value.as_string() {
        return s.to_string().ok();
    }
    let obj = value.as_object()?;
    let is_wrapper_or_view = obj
        .get::<_, Value<'js>>("constructor")
        .ok()
        .and_then(|c| c.as_object().cloned())
        .and_then(|c| c.get::<_, Value<'js>>("name").ok())
        .and_then(|n| n.as_string().and_then(|n| n.to_string().ok()))
        .is_some_and(|name| matches!(name.as_str(), "String" | "Buffer" | "Uint8Array"));
    if !is_wrapper_or_view {
        return None;
    }
    // Defer to JS `String(x)` for the exact coercion.
    let global: Object<'js> = ctx.globals();
    let string_fn: Function = global.get("String").ok()?;
    let coerced: rquickjs::String = string_fn.call((value.clone(),)).ok()?;
    coerced.to_string().ok()
}

/// Node-compatible `net.isIPv4(input)`.
///
/// Strictly `isIP(input) === 4`. Node stringifies non-string inputs (a
/// `Buffer` or `new String("1.2.3.4")` is accepted) and never throws, so this
/// delegates to the same coercion path as `isIP`.
pub fn is_ipv4<'js>(ctx: Ctx<'js>, value: Value<'js>) -> bool {
    is_ip(ctx, value) == 4
}

/// Node-compatible `net.isIPv6(input)`.
pub fn is_ipv6<'js>(ctx: Ctx<'js>, value: Value<'js>) -> bool {
    is_ip(ctx, value) == 6
}

// Each worker owns its networking defaults. Changing a timeout in one
// isolate must not compound it in workers created from that isolate.
thread_local! {
    static AUTO_SELECT_FAMILY: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    static AUTO_SELECT_FAMILY_ATTEMPT_TIMEOUT: std::cell::Cell<u32> = const { std::cell::Cell::new(250) };
}

/// Apply CLI defaults to this isolate before any connections are started.
pub fn configure_auto_select_family(enabled: bool, timeout_ms: Option<u32>) {
    AUTO_SELECT_FAMILY.set(enabled);
    AUTO_SELECT_FAMILY_ATTEMPT_TIMEOUT.set(timeout_ms.unwrap_or(250));
}

pub fn get_default_auto_select_family() -> bool {
    AUTO_SELECT_FAMILY.get()
}

/// `net.setDefaultAutoSelectFamily(value)`.
pub fn set_default_auto_select_family(ctx: Ctx<'_>, value: Value<'_>) -> Result<bool> {
    let Some(value) = value.as_bool() else {
        return Err(crate::blocklist::throw_coded(
            &ctx,
            crate::blocklist::CodedError::Type,
            "ERR_INVALID_ARG_TYPE",
            "The \"value\" argument must be of type boolean",
        ));
    };
    AUTO_SELECT_FAMILY.set(value);
    Ok(value)
}

pub fn get_default_auto_select_family_attempt_timeout() -> u32 {
    AUTO_SELECT_FAMILY_ATTEMPT_TIMEOUT.get()
}

/// `net.setDefaultAutoSelectFamilyAttemptTimeout(value)` — `1..=2147483647`.
pub fn set_default_auto_select_family_attempt_timeout(
    ctx: Ctx<'_>,
    value: Value<'_>,
) -> Result<u32> {
    let Some(value) = value.as_number() else {
        return Err(crate::blocklist::throw_coded(
            &ctx,
            crate::blocklist::CodedError::Type,
            "ERR_INVALID_ARG_TYPE",
            "The \"value\" argument must be of type number",
        ));
    };
    let value = value.trunc();
    if !(1.0..=2147483647.0).contains(&value) {
        return Err(crate::blocklist::throw_coded(
            &ctx,
            crate::blocklist::CodedError::Range,
            "ERR_OUT_OF_RANGE",
            "The value of \"value\" is out of range. It must be >= 1 && <= 2147483647",
        ));
    }
    AUTO_SELECT_FAMILY_ATTEMPT_TIMEOUT.set((value as u32).max(10));
    Ok(value as u32)
}

/// JS implementation of `net.Socket`.
///
/// The object users hold is a `Duplex`; the Rust class is only its `_handle`
/// (same shape as Bun, `refs/bun/src/js/node/net.ts`). rquickjs binds native
/// class instances with `JS_NewObjectProtoClass` and a later `JS_SetPrototype`
/// has no effect, so the stream surface has to be built in JS.
///
/// Read path: the native loop pushes into this object and stops when `push`
/// returns false; `_read` resumes it. There is one authority over "keep
/// reading" — `_readableState` — and the internal `ReadableStreamInner.state`
/// is never consulted on this path.
const NET_SOCKET_GLUE_JS: &str = include_str!("socket.js");

pub struct NetModule;

#[cfg(test)]
async fn test_net<F>(func: F)
where
    F: for<'js> FnOnce(Ctx<'js>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + 'js>>
        + Send,
{
    lexe_test_net::test_with_net(|m| m.with_module(NetModule), func).await;
}

impl ModuleDef for NetModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("createConnection")?;
        declare.declare("connect")?;
        declare.declare("createServer")?;
        declare.declare("isIP")?;
        declare.declare("isIPv4")?;
        declare.declare("isIPv6")?;
        declare.declare("BlockList")?;
        declare.declare("SocketAddress")?;
        declare.declare("getDefaultAutoSelectFamily")?;
        declare.declare("setDefaultAutoSelectFamily")?;
        declare.declare("getDefaultAutoSelectFamilyAttemptTimeout")?;
        declare.declare("setDefaultAutoSelectFamilyAttemptTimeout")?;
        declare.declare(stringify!(Socket))?;
        declare.declare("Stream")?;
        declare.declare("_normalizeArgs")?;
        declare.declare(stringify!(Server))?;
        declare.declare("default")?;

        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        export_default(ctx, exports, |default| {
            Class::<Socket>::define(default)?;
            Class::<Server>::define(default)?;

            let server = Server::inherit_event_emitter(ctx)?;
            for key in [
                "address",
                "close",
                "getConnections",
                "listen",
                "ref",
                "unref",
            ] {
                server.prop(key, lexe_utils::class::Enumerable)?;
            }

            // `net.Socket` is a JS `Duplex`; the native class is its `_handle`.
            let handle_ctor = Function::new(ctx.clone(), Socket::handle_factory)?;
            let glue: Object = ctx.eval(NET_SOCKET_GLUE_JS)?;
            let build = glue.get::<_, Function>("build")?;
            let make_connect = glue.get::<_, Function>("makeConnect")?;
            let normalize_args: Value = glue.get("normalizeArgs")?;
            let socket_class: Function = build.call((
                handle_ctor,
                default.clone(),
                lexe_utils::error::validators(ctx)?,
            ))?;
            default.set("Socket", socket_class.clone())?;
            default.set("Stream", socket_class.clone())?;
            default.set("_normalizeArgs", normalize_args)?;
            // The server constructs accepted sockets through the same class.
            ctx.globals().prop(
                "__lexeNetSocketClass",
                rquickjs::object::Property::from(socket_class.clone())
                    .configurable()
                    .writable(),
            )?;

            let connect: Value = make_connect.call((socket_class,))?;

            default.set("createConnection", connect.clone())?;
            default.set("connect", connect)?;
            default.set("isIP", Func::from(is_ip))?;
            blocklist::export(ctx, default)?;
            default.set("isIPv4", Func::from(is_ipv4))?;
            default.set("isIPv6", Func::from(is_ipv6))?;
            default.set(
                "getDefaultAutoSelectFamily",
                Func::from(get_default_auto_select_family),
            )?;
            default.set(
                "setDefaultAutoSelectFamily",
                Func::from(set_default_auto_select_family),
            )?;
            default.set(
                "getDefaultAutoSelectFamilyAttemptTimeout",
                Func::from(get_default_auto_select_family_attempt_timeout),
            )?;
            default.set(
                "setDefaultAutoSelectFamilyAttemptTimeout",
                Func::from(set_default_auto_select_family_attempt_timeout),
            )?;
            let install: Function = ctx.eval(include_str!("server.js"))?;
            install.call::<_, ()>((default.clone(), lexe_utils::error::validators(ctx)?))
        })?;
        Ok(())
    }
}

impl From<NetModule> for ModuleInfo<NetModule> {
    fn from(val: NetModule) -> Self {
        ModuleInfo {
            name: "net",
            module: val,
        }
    }
}
