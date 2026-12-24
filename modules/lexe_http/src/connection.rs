//! HTTP/1 assigns a transport to a socket for its full lifetime. A second
//! implicit Hyper pool would defeat Agent limits and allow cross-agent reuse.
use std::sync::LazyLock;

use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use hyper::{
    body::Incoming,
    client::conn::http1::{handshake, SendRequest},
    rt::{Read, Write},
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
use tokio::sync::watch;
use tower_service::Service;

use crate::{HyperBodyError, HyperClient, RequestConnector};

type Body = BoxBody<Bytes, HyperBodyError>;
type Sender = SendRequest<Body>;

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
    Ok(conn.is_some_and(|c| c.borrow().sender.as_ref().is_some_and(|s| !s.is_closed())))
}

pub(super) enum Handoff<'js> {
    Tcp,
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
        use tokio::io::AsyncReadExt;
        let sender = match adopted {
            // Preserve bytes that arrived between connect and the handoff.
            Some(Handoff::Tcp) if matches!(self, Self::Http | Self::Unix(_)) => {
                let (read, write, prefix) = Socket::begin_tls_handoff(ctx, socket.clone())
                    .await
                    .map_err(|e| e.to_string())?;
                let stream = tokio::io::join(std::io::Cursor::new(prefix).chain(read), write);
                open(ctx, socket, TokioIo::new(stream)).await?
            },
            Some(Handoff::Tcp) => return Err("HTTPS requires a TLS socket".into()),
            Some(Handoff::Tls(tls)) => {
                let (read, write, prefix) =
                    lexe_tls::tls_socket::TlsSocket::begin_http2_handoff(ctx, tls)
                        .await
                        .map_err(|e| e.to_string())?;
                let stream = tokio::io::join(std::io::Cursor::new(prefix).chain(read), write);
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
    ) -> Result<Response<Incoming>, HyperBodyError> {
        if let Self::Multiplexed(client) = self {
            return Ok(client.request(request).await?);
        }
        if socket.borrow().destroyed() {
            return Err("socket hang up".into());
        }
        let key = key(ctx).map_err(|e| e.to_string())?;
        let connection: Class<Connection> = socket.get(key).map_err(|e| e.to_string())?;
        // Never retry a partially submitted request on a new connection.
        let mut sender = connection
            .borrow_mut()
            .sender
            .take()
            .ok_or("Socket is busy")?;
        sender.ready().await?;
        // Host was set from the original authority when creating the request.
        if let Some(path) = request.uri().path_and_query() {
            *request.uri_mut() = Uri::from(path.clone());
        }
        let response = sender.send_request(request).await?;
        connection.borrow_mut().sender = Some(sender);
        Ok(response)
    }
}

async fn open<'js, T>(
    ctx: &Ctx<'js>,
    socket: &Class<'js, Socket<'js>>,
    io: T,
) -> Result<Sender, HyperBodyError>
where
    T: Read + Write + Unpin + Send + 'static,
{
    let (sender, connection) = handshake(io).await?;
    let (destroy, mut closed) = watch::channel(false);
    Socket::mark_connected(socket);
    Socket::attach_raw_destroy(socket, destroy);
    let mut driver = tokio::spawn(async move {
        tokio::select! {
            _ = closed.changed() => (),
            _ = connection => (),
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
        Socket::clear_raw_handles(&sock);
        if !sock.borrow().destroyed() {
            Socket::destroy(This(sock.clone()), Opt(None));
        }
        Socket::emit_str(sock, &js, "close", vec![false.into_js(&js)?], false)?;
        Ok(())
    });
    Ok(sender)
}
