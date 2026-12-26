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
mod security;
mod server;
mod socket;
mod transport;

pub use self::blocklist::BlockList;
pub use self::server::{create_accepted_socket, Server};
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

enum NetStream {
    Tcp((TcpStream, SocketAddr)),
    #[cfg(unix)]
    Unix((UnixStream, tokio::net::unix::SocketAddr)),
    #[cfg(windows)]
    NamedPipe(NamedPipeServer),
}

impl NetStream {
    pub(crate) fn drop_info<'js>(&self, ctx: &Ctx<'js>) -> Result<Object<'js>> {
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
    AUTO_SELECT_FAMILY_ATTEMPT_TIMEOUT.set(value as u32);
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
const NET_SOCKET_GLUE_JS: &str = r#"(function () {
  "use strict";

  function build(createHandle) {
    const { Duplex } = require("node:stream");

    class Socket extends Duplex {
      constructor(options) {
        const opts = options || {};
        const superOpts = {
          allowHalfOpen: opts.allowHalfOpen === true,
          readable: true,
          writable: true,
          // The socket emits its own `close`; Duplex must not add one.
          emitClose: false,
          autoDestroy: true,
          // Decode once, before queuing a pending connect or counting bytes.
          decodeStrings: true,
        };
        if (typeof opts.highWaterMark === "number") {
          superOpts.highWaterMark = opts.highWaterMark;
        }
        if (typeof opts.readableHighWaterMark === "number") {
          superOpts.readableHighWaterMark = opts.readableHighWaterMark;
        }
        if (typeof opts.writableHighWaterMark === "number") {
          superOpts.writableHighWaterMark = opts.writableHighWaterMark;
        }
        super(superOpts);

        // A subclass (`tls.TLSSocket`) supplies its own backend through the
        // static `_createHandle`, so one glue class serves both. An explicit
        // `_handleFactory` wraps an already-built native handle (how `tls.connect`
        // hands its TLS backend to the object returned to the caller).
        const makeHandle =
          opts._handleFactory || this.constructor._createHandle || createHandle;
        this._handle = makeHandle(opts);
        if (this._handle && typeof this._handle.setOwner === "function") {
          this._handle.setOwner(this);
        }
        // The native driver emits its own `close` when the transport ends.
        // Remember that so `_destroy` does not emit a second one.
        this._closeEmitted = false;
        this.timeout = undefined;
        this._timeoutTimer = null;
        this._bindAbortSignal(opts.signal);
        this.on("close", (hadError) => {
          this._removeAbortListener?.();
          this._closeEmitted = true;
          this.connecting = false;
          this._clearTimeout();
          if (hadError && !this.destroyed) {
            this.destroy();
          }
        });
        this.on("connect", () => {
          this.connecting = false;
          this.pending = false;
          this._resetTimeout();
        });

        this.connecting = false;
        this.pending = true;
        this.allowHalfOpen = opts.allowHalfOpen === true;
        this.bytesRead = 0;
        this._bytesFlushed = 0;
        const onread = opts.onread;
        if (onread && typeof onread.callback === "function" &&
            (onread.buffer instanceof Uint8Array || typeof onread.buffer === "function")) {
          const { buffer, callback } = onread;
          // The native reader takes at most this many bytes per read. Keep
          // the caller-owned view in JS, never across an asynchronous borrow.
          this._nextReadSize = () => {
            const view = typeof buffer === "function" ? buffer() : buffer;
            if (!(view instanceof Uint8Array) || view.byteLength === 0) {
              throw new TypeError("onread.buffer must supply a non-empty Uint8Array");
            }
            this._readView = view;
            return view.byteLength;
          };
          this._readCallback = callback;
        }

        // `pause()` stops the native loop; `resume()` must restart it. Node only
        // calls `_read` when it wants data, which never happens if the loop is
        // parked, so wake it explicitly on resume.
        this.on("pause", () => {
          if (this._handle && typeof this._handle.pauseReading === "function") {
            this._handle.pauseReading();
          }
        });
        this.on("resume", () => {
          if (this._handle && typeof this._handle.resumeReading === "function") {
            this._handle.resumeReading();
          }
        });
      }

      _clearTimeout() {
        if (this._timeoutTimer !== null) {
          globalThis.clearTimeout(this._timeoutTimer);
          this._timeoutTimer = null;
        }
      }

      _resetTimeout() {
        this._clearTimeout();
        if (this.timeout > 0 && !this.destroyed) {
          const delay = Math.min(Math.trunc(this.timeout), 2147483647);
          this._timeoutTimer = globalThis.setTimeout(() => {
            this._timeoutTimer = null;
            if (!this.destroyed) this.emit("timeout");
          }, delay);
          if (this._timeoutTimer && typeof this._timeoutTimer.unref === "function") {
            this._timeoutTimer.unref();
          }
        }
      }

      push(chunk, encoding) {
        if (chunk !== null && chunk !== undefined && chunk.length > 0) {
          if (this.secureConnecting === undefined) {
            this.bytesRead += chunk.length;
          }
          this._resetTimeout();
          if (this._readCallback && this._readView) {
            const view = this._readView;
            this._readView = null;
            view.set(chunk);
            if (this._readCallback(chunk.length, view) === false) this.pause();
            return !this.isPaused();
          }
        }
        return super.push(chunk, encoding);
      }

      // --- Duplex read hooks ------------------------------------------------
      // The native loop drives `push` directly as bytes arrive. `_read` only
      // tells the handle "the consumer drained, carry on". Returning from a
      // paused loop happens through `resumeReading`, which wakes the native
      // reader without pulling bytes through a second buffer.

      _read(size) {
        const handle = this._handle;
        if (!handle) return;
        // Data is delivered by the native read loop calling `push`; `_read`
        // only tells that loop "the consumer drained, continue". Pulling here
        // as well would create a second data path.
        if (typeof handle.resumeReading === "function") handle.resumeReading();
      }

      _write(chunk, encoding, callback) {
        const handle = this._handle;
        if (!handle) {
          callback(new Error("Socket is closed"));
          return;
        }
        // Before the native writer exists there is nowhere to put these bytes.
        // Hold the callback instead of calling into the handle: `Writable` only
        // runs one `_write` at a time, so every later chunk waits in
        // `_writableState` with correct `writableLength`, ordering and
        // backpressure. `_onWritesReady` re-enters once the transport attaches.
        if (!handle.transportAttached) {
          this._pendingWrite = { chunk, encoding, callback };
          return;
        }
        const bytes = chunk.length;
        this._resetTimeout();
        const onWriteDone = (err) => {
          if (!err) this._bytesFlushed += bytes;
          this._resetTimeout();
          callback(err);
        };
        try {
          handle.write(chunk, onWriteDone);
        } catch (err) {
          callback(err || new Error("Socket write failed"));
        }
      }

      // The native driver attached a writer; flush the write we held back.
      _onWritesReady() {
        const pending = this._pendingWrite;
        if (!pending) return;
        this._pendingWrite = null;
        this._write(pending.chunk, pending.encoding, pending.callback);
      }

      _final(callback) {
        const handle = this._handle;
        if (handle && typeof handle.end === "function") handle.end();
        callback();
      }

      _destroy(err, callback) {
        this._removeAbortListener?.();
        this._clearTimeout();
        this.connecting = false;
        // A write still held back because the transport never attached can
        // never complete: fail it the way Node does instead of dropping it.
        const pending = this._pendingWrite;
        this._pendingWrite = null;
        if (pending) {
          const reason = err || new Error("Socket is closed");
          process.nextTick(() => pending.callback(reason));
        }
        // Duplex reports the error through callback. Passing it to the
        // transport too would emit it twice on an attached socket.
        if (this._handle) this._handle.destroy();
        callback(err);
        // `emitClose: false` above means Duplex adds no `close` of its own. The
        // native side only emits one while it still owns this object, and
        // `handle.destroy()` drops that link first, so emit here. Deferred like
        // Node, so a listener attached right after `destroy()` still sees it.
        if (!this._closeEmitted) {
          this._closeEmitted = true;
          const failed = !!err;
          process.nextTick(() => this.emit("close", failed));
        }
      }

      _onEof() {
        if (this._readableState?.ended) return;
        this.push(null);
        // Flush an empty stream without forcing a paused consumer into
        // flowing mode. Buffered bytes belong to the next read or resume.
        if (!this.readableLength) {
          this.read(0);
        } else if (this.readableFlowing === null && !this.allowHalfOpen &&
                   !this.writableLength && !this.writableEnded) {
          // A peer EOF leaves no active read on the transport. Keep unread
          // bytes for a late consumer without pinning an idle process.
          this._handle?.unref();
        }
      }

      _onClose(hadError) {
        if (this._closeEmitted) return;
        this.connecting = false;
        this._clearTimeout();
        const close = () => {
          if (this._closeEmitted) return;
          this._closeEmitted = true;
          this.emit("close", !!hadError);
        };
        // The transport may already be gone while push(null) and _final
        // still have end/finish queued. An explicit destroy can preempt
        // either wait and owns close in that case.
        const afterEnd = () => {
          if (!hadError && !this.destroyed && this._writableState?.ending && !this.writableFinished) {
            this.once("finish", close);
          } else {
            close();
          }
        };
        if (!hadError && !this.destroyed && this._readableState?.ended && !this.readableEnded) {
          this.once("end", () => process.nextTick(afterEnd));
        } else {
          process.nextTick(afterEnd);
        }
      }

      // --- public surface ---------------------------------------------------

      _bindAbortSignal(signal) {
        if (signal === undefined) return;
        if (typeof signal?.aborted !== "boolean" ||
            typeof signal.addEventListener !== "function" ||
            typeof signal.removeEventListener !== "function") {
          const error = new TypeError('The "signal" option must be an AbortSignal');
          error.code = "ERR_INVALID_ARG_TYPE";
          throw error;
        }
        this._removeAbortListener?.();
        const abort = () => {
          if (this.destroyed) return;
          const err = new Error("The operation was aborted", { cause: signal.reason });
          err.name = "AbortError";
          err.code = "ABORT_ERR";
          this.destroy(err);
        };
        if (signal.aborted) {
          process.nextTick(abort);
          return;
        }
        signal.addEventListener("abort", abort, {
          once: true, [Symbol.for("lexe.event.resistStop")]: true
        });
        this._removeAbortListener = () => {
          signal.removeEventListener("abort", abort);
          this._removeAbortListener = undefined;
        };
      }

      connect(...args) {
        if (!this._removeAbortListener) this._bindAbortSignal(args[0]?.signal);
        if (args[0]?.signal?.aborted) return this;
        // A trailing callback is the `connect` listener. Register it on this
        // Duplex: the handle dispatches events through the JS owner, so a
        // listener stored in the handle's own table would never fire.
        let cb;
        if (typeof args[args.length - 1] === "function") cb = args.pop();
        if (cb) this.once("connect", cb);
        this.connecting = true;
        const dc = globalThis.__diagnosticsChannelState;
        if (dc && dc.hasSubscribers("net.client.socket")) {
          dc.publish("net.client.socket", { socket: this });
        }
        const handle = this._handle;
        if (handle && typeof handle.connect === "function") handle.connect(...args);
        return this;
      }

      address() {
        const handle = this._handle;
        if (!handle) return {};
        return {
          address: handle.localAddress,
          family: handle.localFamily,
          port: handle.localPort,
        };
      }

      setTimeout(msecs, callback) {
        if (typeof msecs !== "number") {
          const err = new TypeError(
            `The "msecs" argument must be of type number. Received ${msecs === null ? "null" : typeof msecs}`
          );
          err.code = "ERR_INVALID_ARG_TYPE";
          throw err;
        }
        if (!Number.isFinite(msecs) || msecs < 0) {
          const err = new RangeError(
            `The value of "msecs" is out of range. It must be a non-negative finite number. Received ${msecs}`
          );
          err.code = "ERR_OUT_OF_RANGE";
          throw err;
        }
        this.timeout = msecs;
        if (typeof callback === "function") this.once("timeout", callback);
        this._resetTimeout();
        return this;
      }

      destroySoon() {
        if (this.writable) {
          this.end();
        }
        if (this.writableFinished || (this._writableState && this._writableState.finished)) {
          this.destroy();
        } else {
          this.once("finish", () => this.destroy());
        }
      }

      resetAndDestroy() {
        if (!this._handle || (!this._handle.transportAttached && !this.connecting)) {
          const err = new Error("Socket is closed");
          err.code = "ERR_SOCKET_CLOSED";
          this.destroy(err);
          return this;
        }
        if (typeof this._handle.resetAndDestroy === "function") {
          this._handle.resetAndDestroy();
        }
        this.destroy();
        return this;
      }

      setNoDelay(noDelay) {
        if (this._handle && typeof this._handle.setNoDelay === "function") {
          this._handle.setNoDelay(noDelay === undefined ? true : !!noDelay);
        }
        return this;
      }

      setKeepAlive(enable, initialDelay) {
        if (this._handle && typeof this._handle.setKeepAlive === "function") {
          // The public API coerces to whole seconds. The handle takes ms.
          const seconds = (initialDelay / 1000) | 0;
          this._handle.setKeepAlive(!!enable, Math.max(0, seconds) * 1000);
        }
        return this;
      }

      ref() {
        if (this._handle && typeof this._handle.ref === "function") this._handle.ref();
        return this;
      }

      unref() {
        if (this._handle && typeof this._handle.unref === "function") this._handle.unref();
        return this;
      }

      destroy(error) {
        // Route through `Duplex.destroy` so `destroyed` flips and `_destroy`
        // tears the handle down; calling `_destroy` directly skipped both.
        return super.destroy(error);
      }

      get bytesWritten() {
        // Writable includes the in-flight chunk, queued writes and corked data.
        return this._bytesFlushed + this.writableLength;
      }
      get bufferSize() {
        return this.writableLength;
      }
      get blockList() {
        return this._handle?.blockList;
      }
      set blockList(list) {
        this._handle.blockList = list;
      }
      get readyState() {
        return this._handle ? this._handle.readyState : "closed";
      }
      get localAddress() {
        return this._handle ? this._handle.localAddress : undefined;
      }
      get localPort() {
        return this._handle ? this._handle.localPort : undefined;
      }
      get localFamily() {
        return this._handle ? this._handle.localFamily : undefined;
      }
      get remoteAddress() {
        return this._handle ? this._handle.remoteAddress : undefined;
      }
      get remotePort() {
        return this._handle ? this._handle.remotePort : undefined;
      }
      get remoteFamily() {
        return this._handle ? this._handle.remoteFamily : undefined;
      }
      get autoSelectFamilyAttemptedAddresses() {
        return this._handle ? this._handle.autoSelectFamilyAttemptedAddresses : [];
      }
      get destroyed() {
        return this._handle ? this._handle.destroyed : true;
      }
    }

    return Socket;
  }

  function makeConnect(SocketClass) {
    return function connect(...args) {
      const options = args[0];
      const instance = new SocketClass(options && typeof options === "object" ? options : undefined);
      if (instance && typeof instance.connect === "function") {
        instance.connect(...args);
      }
      return instance;
    };
  }

  const normalizedArgsSymbol = Symbol("normalizedArgs");

  function toNumber(x) {
    return (x = Number(x)) >= 0 ? x : false;
  }

  function isPipeName(s) {
    return typeof s === "string" && toNumber(s) === false;
  }

  function normalizeArgs(args) {
    let arr;
    if (args.length === 0) {
      arr = [{}, null];
      arr[normalizedArgsSymbol] = true;
      return arr;
    }

    const arg0 = args[0];
    let options = {};
    if (typeof arg0 === "object" && arg0 !== null) {
      options = arg0;
    } else if (isPipeName(arg0)) {
      options.path = arg0;
    } else {
      options.port = arg0;
      if (args.length > 1 && typeof args[1] === "string") {
        options.host = args[1];
      }
    }

    const cb = args[args.length - 1];
    arr = typeof cb !== "function" ? [options, null] : [options, cb];
    arr[normalizedArgsSymbol] = true;
    return arr;
  }

  return { build, makeConnect, normalizeArgs };
})()"#;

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

            Server::add_event_emitter_prototype(ctx)?;

            // `net.Socket` is a JS `Duplex`; the native class is its `_handle`.
            let handle_ctor = Function::new(ctx.clone(), Socket::handle_factory)?;
            let glue: Object = ctx.eval(NET_SOCKET_GLUE_JS)?;
            let build = glue.get::<_, Function>("build")?;
            let make_connect = glue.get::<_, Function>("makeConnect")?;
            let normalize_args: Value = glue.get("normalizeArgs")?;
            let socket_class: Function = build.call((handle_ctor,))?;
            default.set("Socket", socket_class.clone())?;
            default.set("Stream", socket_class.clone())?;
            default.set("_normalizeArgs", normalize_args)?;
            // The server constructs accepted sockets through the same class.
            ctx.globals()
                .set("__lexeNetSocketClass", socket_class.clone())?;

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
            default.set(
                "createServer",
                Func::from(|ctx, args| {
                    struct Args<'js>(Ctx<'js>);
                    let Args(ctx) = Args(ctx);
                    Server::new(ctx.clone(), args)
                }),
            )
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
