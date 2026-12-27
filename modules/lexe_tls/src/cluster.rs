//! Cluster workers use stateful TLS session ids. The primary owns the
//! bounded Rustls cache for one listening socket. Only the channel descriptor
//! crosses the JS IPC layer. No keys or serialized sessions are JS values.
use std::{
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    sync::{Arc, Mutex},
    time::Duration,
};

use rquickjs::{Ctx, Exception, Function, Object, Result};
use rustls::server::{ServerSessionMemoryCache, StoresServerSessions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::backend::ServerSharedState;

const GET: u8 = 1;
const TAKE: u8 = 2;
const PUT: u8 = 3;
const MAX_VALUE: usize = 64 * 1024;
const MAX_KEY: usize = 256;

pub fn pool<'js>(ctx: Ctx<'js>) -> Result<Function<'js>> {
    let cache = ServerSessionMemoryCache::new(1024);
    Function::new(ctx, move |ctx: Ctx<'js>| -> Result<Object<'js>> {
        let (fd, socket) = UnixStream::pair()?;
        socket.set_nonblocking(true)?;
        let socket = tokio::net::UnixStream::from_std(socket)?;
        let cache = cache.clone();
        tokio::spawn(async move {
            // EOF and protocol errors close only this worker's channel.
            let _ = serve(socket, cache).await;
        });
        let obj = Object::new(ctx.clone())?;
        obj.set("fd", fd.as_raw_fd())?;
        let handle = Mutex::new(Some(fd));
        obj.set(
            "close",
            Function::new(ctx, move || {
                handle.lock().unwrap().take();
            }),
        )?;
        Ok(obj)
    })
}

async fn serve(
    mut stream: tokio::net::UnixStream,
    cache: Arc<ServerSessionMemoryCache>,
) -> io::Result<()> {
    let mut namespace = [0u8; 32];
    stream.read_exact(&mut namespace).await?;
    loop {
        let op = stream.read_u8().await?;
        let len = usize::from(stream.read_u16().await?);
        if len == 0 || len > MAX_KEY {
            break;
        }
        let mut key = namespace.to_vec();
        key.resize(32 + len, 0);
        stream.read_exact(&mut key[32..]).await?;
        let received = match op {
            GET => cache.get(&key),
            TAKE => cache.take(&key),
            PUT => {
                let length = stream.read_u32().await? as usize;
                if length == 0 || length > MAX_VALUE {
                    break;
                }
                let mut value = vec![0; length];
                stream.read_exact(&mut value).await?;
                stream.write_u32(u32::from(cache.put(key, value))).await?;
                continue;
            },
            _ => break,
        };
        let bytes = received.unwrap_or_default();
        stream.write_u32(bytes.len() as u32).await?;
        stream.write_all(&bytes).await?;
    }
    Ok(())
}

struct SharedCache(Mutex<Option<UnixStream>>);

impl std::fmt::Debug for SharedCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClusterSessionCache")
    }
}

impl SharedCache {
    // Rustls calls the store synchronously. The peer is in a separate
    // process, with bounded messages and a deadline. A missing primary
    // causes a full handshake, never acceptance of an unverified session.
    fn request(&self, op: u8, key: &[u8], value: Option<&[u8]>) -> Option<Vec<u8>> {
        if key.is_empty()
            || key.len() > MAX_KEY
            || value.is_some_and(|v| v.is_empty() || v.len() > MAX_VALUE)
        {
            return None;
        }
        let mut slot = self.0.lock().ok()?;
        let socket = slot.as_mut()?;
        let result = (|| -> io::Result<Option<Vec<u8>>> {
            let mut frame = vec![op];
            frame.extend_from_slice(&(key.len() as u16).to_be_bytes());
            frame.extend_from_slice(key);
            if let Some(v) = value {
                frame.extend_from_slice(&(v.len() as u32).to_be_bytes());
                frame.extend_from_slice(v);
            }
            socket.write_all(&frame)?;
            let mut size = [0; 4];
            socket.read_exact(&mut size)?;
            let size = u32::from_be_bytes(size) as usize;
            if size > MAX_VALUE {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if size == 0 || op == PUT {
                return Ok((size == 1).then(Vec::new));
            }
            let mut data = vec![0; size];
            socket.read_exact(&mut data)?;
            Ok(Some(data))
        })();
        match result {
            Ok(answer) => answer,
            Err(_) => {
                slot.take();
                None
            },
        }
    }
}

impl StoresServerSessions for SharedCache {
    fn put(&self, key: Vec<u8>, value: Vec<u8>) -> bool {
        self.request(PUT, &key, Some(&value)).is_some()
    }
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.request(GET, key, None)
    }
    fn take(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.request(TAKE, key, None)
    }
    fn can_cache(&self) -> bool {
        self.0.lock().is_ok_and(|s| s.is_some())
    }
}

pub fn state(ctx: &Ctx<'_>, fd: i32, namespace: [u8; 32]) -> Result<Arc<ServerSharedState>> {
    let mut socket = UnixStream::from(lexe_utils::io::duplicate_fd(fd)?);
    if !socket.peer_addr()?.is_unnamed() {
        return Err(Exception::throw_type(
            ctx,
            "Expected a local session cache channel",
        ));
    }
    let deadline = Some(Duration::from_millis(250));
    socket.set_read_timeout(deadline)?;
    socket.set_write_timeout(deadline)?;
    socket.write_all(&namespace)?;
    Ok(Arc::new(ServerSharedState {
        session_storage: Arc::new(SharedCache(Mutex::new(Some(socket)))),
        ticketer: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(cache: Arc<ServerSessionMemoryCache>, scope: u8) -> SharedCache {
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        client.write_all(&[scope; 32]).unwrap();
        server.set_nonblocking(true).unwrap();
        let server = tokio::net::UnixStream::from_std(server).unwrap();
        tokio::spawn(serve(server, cache));
        SharedCache(Mutex::new(Some(client)))
    }

    #[tokio::test]
    async fn shares_only_within_one_policy_and_takes_tickets_once() {
        let cache = ServerSessionMemoryCache::new(10);
        let a = channel(cache.clone(), 1);
        let b = channel(cache.clone(), 1);
        let other = channel(cache, 2);
        tokio::task::spawn_blocking(move || {
            let id = vec![1, 2, 3];
            let value = vec![4, 5, 6];
            assert!(a.put(id.clone(), value.clone()));
            assert_eq!(other.take(&id), None);
            assert_eq!(b.get(&id), Some(value.clone()));
            assert_eq!(a.take(&id), Some(value));
            assert_eq!(b.take(&id), None);
            assert!(!a.put(id, vec![0; MAX_VALUE + 1]));
        })
        .await
        .unwrap();
    }
}
