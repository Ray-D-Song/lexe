// Shared listener setup for the net, HTTP and TLS servers. Inherited
// descriptors are duplicated, never taken from the application's fd table.
use lexe_utils::{error::socket_error, object::ObjectExt, result::ResultExt};
use rquickjs::{Ctx, Exception, Object, Result, Value};
use socket2::{Domain, Protocol, Socket, Type};
use std::{io, net::SocketAddr};
use tokio::net::{lookup_host, TcpListener};

#[derive(Default)]
pub struct ListenOptions {
    #[cfg(unix)]
    inherited: Option<io::Result<Socket>>,
    #[cfg(not(unix))]
    fd: Option<i32>,
    pub ipv6_only: bool,
    pub reuse_port: bool,
    pub backlog: Option<i32>,
}

impl ListenOptions {
    pub fn parse(object: Option<&Object<'_>>) -> Result<Self> {
        let Some(o) = object else {
            return Ok(Self::default());
        };
        Ok(Self {
            // Duplicate at listen(), before the JS owner (e.g. an IPC
            // message) can close or reuse fd during asynchronous setup.
            #[cfg(unix)]
            inherited: o
                .get_optional::<_, i32>("fd")?
                .map(|fd| lexe_utils::io::duplicate_fd(fd).map(Socket::from)),
            #[cfg(not(unix))]
            fd: o.get_optional("fd")?,
            ipv6_only: o.get_optional("ipv6Only")?.unwrap_or(false),
            reuse_port: o.get_optional("reusePort")?.unwrap_or(false),
            backlog: o.get_optional("backlog")?,
        })
    }

    fn listen(&self, socket: Socket) -> io::Result<TcpListener> {
        socket.set_nonblocking(true)?;
        socket.listen(self.backlog.filter(|n| *n > 0).unwrap_or(511))?;
        TcpListener::from_std(socket.into())
    }

    #[cfg(unix)]
    fn inherited(&self, socket: Socket) -> io::Result<TcpListener> {
        if socket.r#type()? != Type::STREAM
            || socket.local_addr()?.as_socket().is_none()
            || socket.peer_addr().is_ok()
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.listen(socket)
    }

    fn bind(&self, addr: SocketAddr) -> io::Result<TcpListener> {
        let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
        #[cfg(unix)]
        {
            socket.set_reuse_address(true)?;
            #[cfg(not(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin")))]
            if self.reuse_port {
                socket.set_reuse_port(true)?;
            }
        }
        if addr.is_ipv6() {
            socket.set_only_v6(self.ipv6_only)?;
        }
        socket.bind(&addr.into())?;
        self.listen(socket)
    }

    pub async fn bind_tcp<'js>(
        mut self,
        ctx: &Ctx<'js>,
        host: &str,
        port: u16,
    ) -> Result<(TcpListener, Value<'js>)> {
        #[cfg(unix)]
        let inherited = self.inherited.take();
        #[cfg(not(unix))]
        let inherited = self.fd;
        let listener = if let Some(fd) = inherited {
            #[cfg(unix)]
            match fd.and_then(|socket| self.inherited(socket)) {
                Ok(listener) => listener,
                Err(_) => {
                    return Err(socket_error(
                        ctx,
                        "listen",
                        &io::ErrorKind::InvalidInput.into(),
                        "",
                        None,
                        None,
                    )?
                    .throw())
                },
            }
            #[cfg(not(unix))]
            {
                let _ = fd;
                return Err(socket_error(
                    ctx,
                    "listen",
                    &io::ErrorKind::Unsupported.into(),
                    "",
                    None,
                    None,
                )?
                .throw());
            }
        } else {
            let wildcard = host.is_empty();
            let host = if wildcard { "::" } else { host };
            let mut addr = if let Ok(ip) = host.parse() {
                SocketAddr::new(ip, port)
            } else {
                let answer = lookup_host((host, port)).await;
                match answer.ok().and_then(|mut addrs| addrs.next()) {
                    Some(a) => a,
                    None => {
                        let e = Exception::from_message(
                            ctx.clone(),
                            &format!("getaddrinfo ENOTFOUND {host}"),
                        )?;
                        e.as_object().set("code", "ENOTFOUND")?;
                        e.as_object().set("hostname", host)?;
                        e.as_object().set("syscall", "getaddrinfo")?;
                        return Err(e.throw());
                    },
                }
            };
            let mut result = self.bind(addr);
            if wildcard
                && !self.ipv6_only
                && result
                    .as_ref()
                    .is_err_and(|e| e.kind() != io::ErrorKind::AddrInUse)
            {
                addr = SocketAddr::from(([0, 0, 0, 0], port));
                result = self.bind(addr);
            }
            match result {
                Ok(listener) => listener,
                Err(err) => {
                    return Err(socket_error(
                        ctx,
                        "listen",
                        &err,
                        &addr.ip().to_string(),
                        Some(port),
                        None,
                    )?
                    .throw())
                },
            }
        };
        let addr = listener.local_addr().or_throw(ctx)?;
        let address = Object::new(ctx.clone())?;
        address.set("address", addr.ip().to_string())?;
        address.set("port", addr.port())?;
        address.set("family", if addr.is_ipv4() { "IPv4" } else { "IPv6" })?;
        Ok((listener, address.into_value()))
    }
}

/// A pathname belongs to this listener only while it still refers to the
/// inode we bound. Never unlink a socket or file installed in its place.
#[cfg(unix)]
pub(crate) struct BoundPath {
    path: std::path::PathBuf,
    dev: u64,
    ino: u64,
}
#[cfg(unix)]
impl BoundPath {
    pub fn capture(path: &str) -> Option<Self> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let path = std::env::current_dir().ok()?.join(path);
        let meta = std::fs::symlink_metadata(&path).ok()?;
        meta.file_type().is_socket().then(|| Self {
            path,
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
}
#[cfg(unix)]
impl Drop for BoundPath {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;
        if std::fs::symlink_metadata(&self.path)
            .is_ok_and(|m| m.dev() == self.dev && m.ino() == self.ino)
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
