//! HTTP/1 assigns a transport to a socket for its full lifetime. A second
//! implicit Hyper pool would defeat Agent limits and allow cross-agent reuse.
use std::{
    cell::RefCell,
    io::{self, IoSlice},
    pin::Pin,
    rc::Rc,
    sync::LazyLock,
    task::{Context, Poll, Waker},
};

use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use hyper::{
    body::Incoming,
    client::conn::http1::{handshake, SendRequest},
    rt::{Read, ReadBufCursor, Write},
    Request, Response, Uri,
};
use hyper_util::{
    client::legacy::connect::{Connection as _, HttpConnector, HttpInfo},
    rt::TokioIo,
};
use lexe_context::CtxExtension;
use lexe_dns_cache::CachedDnsResolver;
use lexe_events::Emitter;
use lexe_net::Socket;
use rquickjs::{
    function::{Opt, This},
    object::Property,
    Class, Ctx, IntoJs, Symbol,
};
use tokio::sync::{oneshot, watch};
use tower_service::Service;

use crate::{HyperBodyError, HyperClient, RequestConnector};

type Body = BoxBody<Bytes, HyperBodyError>;
// The HTTP driver can finish before the response task gets its next turn.
// Keep socket teardown pending until the request either takes ownership or
// drops its sender (error, cancellation or a declined upgrade).
struct Sender {
    http: SendRequest<Body>,
    pending: Rc<RefCell<Option<oneshot::Receiver<()>>>>,
    adopt: for<'js> fn(
        &Ctx<'js>,
        &Class<'js, Socket<'js>>,
        hyper::upgrade::Upgraded,
    ) -> Result<Bytes, HyperBodyError>,
}

static HTTP_CONNECTOR: LazyLock<HttpConnector<CachedDnsResolver>> =
    LazyLock::new(|| CachedDnsResolver::new().into_http_connector());

#[derive(Clone)]
pub(super) enum Transport {
    Http,
    Https(RequestConnector),
    Unix(String),
    // Only used when HTTP/2 negotiation has been explicitly enabled.
    Multiplexed(HyperClient),
}

#[rquickjs::class]
#[derive(rquickjs::JsLifetime, rquickjs::class::Trace)]
struct Connection {
    #[qjs(skip_trace)]
    sender: Option<Sender>,
}

fn key<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Symbol<'js>> {
    Symbol::new_global(ctx.clone(), "lexe.http.connection")
}

pub(crate) fn reusable<'js>(
    ctx: Ctx<'js>,
    socket: rquickjs::Object<'js>,
) -> rquickjs::Result<bool> {
    let conn: Option<Class<Connection>> = socket.get(key(&ctx)?)?;
    Ok(conn.is_some_and(|c| {
        c.borrow()
            .sender
            .as_ref()
            .is_some_and(|s| !s.http.is_closed())
    }))
}

pub(super) enum Handoff<'js> {
    Plain,
    Tls(Class<'js, lexe_tls::tls_socket::TlsSocket<'js>>),
}

impl Transport {
    async fn connect<'js>(
        self,
        ctx: &Ctx<'js>,
        socket: &Class<'js, Socket<'js>>,
        uri: Uri,
    ) -> Result<Sender, HyperBodyError> {
        match self {
            Self::Http => {
                let stream = HTTP_CONNECTOR.clone().call(uri).await?;
                Socket::set_addresses(socket, ctx, stream.inner()).map_err(|e| e.to_string())?;
                open(ctx, socket, stream).await
            },
            Self::Https(mut connector) => {
                let stream = connector.call(uri).await?;
                let mut extras = hyper::http::Extensions::new();
                stream.connected().get_extras(&mut extras);
                if let Some(info) = extras.get::<HttpInfo>() {
                    Socket::set_address_pair(
                        socket,
                        ctx,
                        Ok(info.remote_addr()),
                        Ok(info.local_addr()),
                    )
                    .map_err(|e| e.to_string())?;
                }
                open(ctx, socket, stream).await
            },
            Self::Unix(path) => {
                #[cfg(unix)]
                {
                    let stream = tokio::net::UnixStream::connect(path).await?;
                    open(ctx, socket, TokioIo::new(stream)).await
                }
                #[cfg(not(unix))]
                {
                    let _ = path;
                    Err("Unix socketPath is not supported on this platform".into())
                }
            },
            Self::Multiplexed(_) => unreachable!(),
        }
    }

    pub(super) async fn prepare<'js>(
        self,
        ctx: &Ctx<'js>,
        socket: &Class<'js, Socket<'js>>,
        uri: Uri,
        adopted: Option<Handoff<'js>>,
    ) -> Result<(), HyperBodyError> {
        let sender = match adopted {
            // Preserve bytes that arrived between connect and the handoff.
            Some(Handoff::Plain) if matches!(self, Self::Http | Self::Unix(_)) => {
                let (read, write, prefix) = Socket::begin_handoff(ctx, socket.clone())
                    .await
                    .map_err(|e| e.to_string())?;
                let stream = lexe_net::PrefixedTcpStream::new(prefix, read, write);
                open(ctx, socket, TokioIo::new(stream)).await?
            },
            Some(Handoff::Plain) => return Err("HTTPS requires a TLS socket".into()),
            Some(Handoff::Tls(tls)) => {
                let (read, write, prefix) =
                    lexe_tls::tls_socket::TlsSocket::begin_http2_handoff(ctx, tls)
                        .await
                        .map_err(|e| e.to_string())?;
                let stream = lexe_net::PrefixedTcpStream::new(prefix, read, write);
                open(ctx, socket, TokioIo::new(stream)).await?
            },
            None => self.connect(ctx, socket, uri).await?,
        };
        let connection = Class::instance(
            ctx.clone(),
            Connection {
                sender: Some(sender),
            },
        )
        .map_err(|e| e.to_string())?;
        socket
            .prop(
                key(ctx).map_err(|e| e.to_string())?,
                Property::from(connection),
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(super) async fn send<'js>(
        self,
        ctx: &Ctx<'js>,
        socket: Class<'js, Socket<'js>>,
        mut request: Request<Body>,
    ) -> Result<(Response<Incoming>, Option<Bytes>), HyperBodyError> {
        if let Self::Multiplexed(client) = self {
            return Ok((client.request(request).await?, None));
        }
        if socket.borrow().destroyed() {
            return Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset).into());
        }
        let key = key(ctx).map_err(|e| e.to_string())?;
        let connection: Class<Connection> = socket.get(key).map_err(|e| e.to_string())?;
        // Never retry a partially submitted request on a new connection.
        let mut sender = connection
            .borrow_mut()
            .sender
            .take()
            .ok_or("Socket is busy")?;
        sender.http.ready().await?;
        let connect = request.method() == hyper::Method::CONNECT;
        let handoff =
            (connect || request.headers().contains_key(hyper::header::UPGRADE)).then(|| {
                let (tx, rx) = oneshot::channel();
                *sender.pending.borrow_mut() = Some(rx);
                tx
            });
        // CONNECT uses the authority form. Other requests use origin form.
        if !connect {
            if let Some(path) = request.uri().path_and_query() {
                *request.uri_mut() = Uri::from(path.clone());
            }
        }
        let mut response = sender.http.send_request(request).await?;
        if let Some(done) = handoff {
            if (connect && response.status().is_success())
                || response.status() == hyper::StatusCode::SWITCHING_PROTOCOLS
            {
                let upgraded = hyper::upgrade::on(&mut response).await?;
                let head = (sender.adopt)(ctx, &socket, upgraded)?;
                let _ = done.send(());
                return Ok((response, Some(head)));
            }
            sender.pending.borrow_mut().take();
        }
        connection.borrow_mut().sender = Some(sender);
        Ok((response, None))
    }
}

// Hyper probes a new HTTP/1 connection for idle data before dispatching
// the first request. An early response (including already buffered socket
// data) belongs to that request. Allow reads once Hyper starts its write.
struct ClientIo<T> {
    inner: T,
    started: bool,
    reader: Option<Waker>,
}

impl<T> ClientIo<T> {
    fn start(&mut self) {
        if !self.started {
            self.started = true;
            if let Some(reader) = self.reader.take() {
                reader.wake();
            }
        }
    }
}

impl<T: Read + Unpin> Read for ClientIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.started {
            self.reader = Some(cx.waker().clone());
            return Poll::Pending;
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: Write + Unpin> Write for ClientIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.start();
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.start();
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

fn adopt<'js, T>(
    ctx: &Ctx<'js>,
    socket: &Class<'js, Socket<'js>>,
    upgraded: hyper::upgrade::Upgraded,
) -> Result<Bytes, HyperBodyError>
where
    T: Read + Write + Unpin + Send + 'static,
{
    let parts = upgraded
        .downcast::<ClientIo<T>>()
        .map_err(|_| "Unexpected HTTP transport")?;
    Socket::adopt_io(socket, ctx, TokioIo::new(parts.io.inner)).map_err(|e| e.to_string())?;
    Ok(parts.read_buf)
}

async fn open<'js, T>(
    ctx: &Ctx<'js>,
    socket: &Class<'js, Socket<'js>>,
    io: T,
) -> Result<Sender, HyperBodyError>
where
    T: Read + Write + Unpin + Send + 'static,
{
    let (sender, connection) = handshake(ClientIo {
        inner: io,
        started: false,
        reader: None,
    })
    .await?;
    let (destroy, mut closed) = watch::channel(false);
    Socket::mark_connected(socket);
    Socket::attach_raw_destroy(socket, destroy);
    let sender = Sender {
        http: sender,
        pending: Rc::default(),
        adopt: adopt::<T>,
    };
    let pending = sender.pending.clone();
    let mut driver = tokio::spawn(async move {
        tokio::select! {
            _ = closed.changed() => (),
            _ = connection.with_upgrades() => (),
        }
    });
    let sock = socket.clone();
    let js = ctx.clone();
    let loop_ref = sock.borrow().loop_ref();
    ctx.spawn_exit_simple(async move {
        tokio::select! {
            _ = &mut driver => {}
            // Agents unref pooled sockets. Do not wait for the peer's idle
            // timeout once all referenced requests and handles are gone.
            _ = lexe_utils::event_loop::wait_until_io_unref(loop_ref) => driver.abort(),
        }
        // Process the final response and its nextTick callbacks before close.
        tokio::task::yield_now().await;
        let handoff = pending.borrow_mut().take();
        if let Some(handoff) = handoff {
            if handoff.await.is_ok() {
                return Ok(());
            }
        }
        Socket::clear_raw_handles(&sock);
        if !sock.borrow().destroyed() {
            Socket::destroy(This(sock.clone()), Opt(None));
        }
        Socket::emit_str(sock, &js, "close", vec![false.into_js(&js)?], false)?;
        Ok(())
    });
    Ok(sender)
}
