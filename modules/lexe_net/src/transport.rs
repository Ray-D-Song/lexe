// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use lexe_stream::{
    readable::{ReadHalf, ReadableStream},
    writable::{WritableStream, WriteHalf},
};
use lexe_utils::bytes::ObjectBytes;
use rquickjs::{prelude::This, Class, Ctx, Exception, Function, Result, Value};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};

pub type TransportHalves = (ReadHalf, WriteHalf, Vec<u8>);

/// Adopt whatever transport is actually driving the socket. Only the transfer
/// pays for boxing the halves. Ordinary socket I/O stays monomorphized.
pub async fn take_transport<'js, S>(
    ctx: &Ctx<'js>,
    socket: &Class<'js, S>,
) -> Result<TransportHalves>
where
    S: ReadableStream<'js> + WritableStream<'js>,
{
    let transfer = async {
        WritableStream::request_flush_barrier(socket.clone(), ctx)?
            .await
            .map_err(|_| Exception::throw_message(ctx, "Flush barrier failed"))?;
        let read = ReadableStream::request_handoff(socket.clone(), ctx)?;
        let write = WritableStream::request_handoff(socket.clone(), ctx)?;
        tokio::try_join!(read, write)
            .map_err(|_| Exception::throw_message(ctx, "Socket handoff failed"))
    };
    let ((read, mut prefix), write) =
        tokio::time::timeout(std::time::Duration::from_secs(10), transfer)
            .await
            .map_err(|_| Exception::throw_message(ctx, "Socket handoff timeout"))??;

    // Bytes already pushed into the JS Duplex precede any unread native
    // bytes. Both drivers are now detached, so no new chunks can race read().
    let owner = socket.borrow().js_owner(ctx);
    if let Some(owner) = owner {
        if let Some(len) = owner
            .get::<_, Option<usize>>("readableLength")?
            .filter(|n| *n > 0)
        {
            let read_js: Function = match owner.get::<_, Option<Function>>("_takeBufferedInput")? {
                Some(take) => take,
                None => owner.get("read")?,
            };
            let chunk: Value = read_js.call((This(owner), len))?;
            if !chunk.is_null() && !chunk.is_undefined() {
                let mut earlier = ObjectBytes::from(ctx, &chunk)?.into_bytes(ctx)?;
                earlier.append(&mut prefix);
                prefix = earlier;
            }
        }
    }
    Ok((read, write, prefix))
}

pub struct PrefixedTcpStream {
    prefix: io::Cursor<Vec<u8>>,
    read: ReadHalf,
    write: WriteHalf,
    // A nested transport can outlive the initial TLS or HTTP handler.
    // Count it as an open server connection until both halves are gone.
    handoff: Option<std::sync::Arc<tokio::sync::watch::Sender<bool>>>,
}

impl PrefixedTcpStream {
    pub fn new(prefix: Vec<u8>, read: ReadHalf, write: WriteHalf) -> Self {
        Self {
            prefix: io::Cursor::new(prefix),
            read,
            write,
            handoff: None,
        }
    }

    pub fn track_close(mut self, guard: std::sync::Arc<tokio::sync::watch::Sender<bool>>) -> Self {
        self.handoff = Some(guard);
        self
    }

    pub fn from_reunited(prefix: Vec<u8>, stream: TcpStream) -> Self {
        let (read, write) = stream.into_split();
        Self::new(prefix, Box::new(read), Box::new(write))
    }
}

impl AsyncRead for PrefixedTcpStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.prefix.position() < self.prefix.get_ref().len() as u64 {
            let pos = self.prefix.position() as usize;
            let remaining = &self.prefix.get_ref()[pos..];
            let to_copy = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..to_copy]);
            self.prefix.set_position((pos + to_copy) as u64);
            return Poll::Ready(Ok(()));
        }

        Pin::new(&mut self.read).poll_read(cx, buf)
    }
}

impl AsyncWrite for PrefixedTcpStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.write).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.write).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.write).poll_shutdown(cx)
    }
}
