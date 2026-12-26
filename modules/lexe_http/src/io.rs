// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    task::{Context, Poll},
};

use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf, ReadHalf, WriteHalf},
    sync::{mpsc, oneshot, watch},
};

// Hyper drops undeclared response trailers or requires TE: trailers. Node's
// addTrailers can be called after headers and body data have already been sent.
// Park the body at the trailer frame until Hyper flushes all preceding bytes.
// The next write starts at the final chunk, even if the body itself contains
// the bytes "0\r\n\r\n". Never scan arbitrary payload for chunk boundaries.
type StagedTrailers = (Vec<u8>, oneshot::Sender<()>);

#[derive(Clone, Default)]
pub(crate) struct ResponseTrailers(Arc<Mutex<Option<StagedTrailers>>>);

impl ResponseTrailers {
    pub(crate) fn stage(&self, fields: &hyper::HeaderMap) -> oneshot::Receiver<()> {
        let mut end = b"0\r\n".to_vec();
        for (name, value) in fields {
            // Keep framing and routing headers out of the trailer section.
            if matches!(
                name.as_str(),
                "transfer-encoding"
                    | "content-length"
                    | "host"
                    | "connection"
                    | "trailer"
                    | "te"
                    | "upgrade"
            ) {
                continue;
            }
            end.extend_from_slice(name.as_str().as_bytes());
            end.extend_from_slice(b": ");
            end.extend_from_slice(value.as_bytes());
            end.extend_from_slice(b"\r\n");
        }
        end.extend_from_slice(b"\r\n");
        let (tx, rx) = oneshot::channel();
        *self.0.lock().unwrap() = Some((end, tx));
        rx
    }
}

pub(crate) enum WriteCmd {
    Bytes(Vec<u8>),
    InjectCloseNextHeader,
    /// Hyper needs an internal response to hand off an upgrade; the application writes the wire response.
    SuppressNextHeader,
    Flush(oneshot::Sender<io::Result<()>>),
    Shutdown(oneshot::Sender<io::Result<()>>),
}

#[derive(Default)]
pub(crate) struct TransportErrors {
    write: OnceLock<(io::ErrorKind, String)>,
    pub(crate) read_reset: OnceLock<Option<i32>>,
}

impl TransportErrors {
    fn set_write(&self, err: &io::Error) {
        self.write.get_or_init(|| (err.kind(), err.to_string()));
    }

    fn write_or_broken_pipe(&self) -> io::Error {
        self.write_error()
            .unwrap_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "HTTP writer closed"))
    }

    fn write_error(&self) -> Option<io::Error> {
        self.write
            .get()
            .map(|(kind, msg)| io::Error::new(*kind, msg.clone()))
    }
}

pub(crate) struct HttpServerIo<T> {
    read: ReadHalf<T>,
    eof: bool,
    write_tx: mpsc::UnboundedSender<WriteCmd>,
    pub(crate) errors: Arc<TransportErrors>,
    flush_rx: Option<oneshot::Receiver<io::Result<()>>>,
    shutdown_rx: Option<oneshot::Receiver<io::Result<()>>>,
    pub(crate) trailers: ResponseTrailers,
    final_chunk: Option<(usize, Vec<u8>)>,
}

impl<T> HttpServerIo<T>
where
    T: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    pub(crate) fn split_with_writer(
        stream: T,
        destroy_rx: watch::Receiver<bool>,
    ) -> (
        Self,
        mpsc::UnboundedSender<WriteCmd>,
        tokio::task::JoinHandle<()>,
    ) {
        let (read, write) = tokio::io::split(stream);
        let (write_tx, write_rx) = mpsc::unbounded_channel();
        let errors = Arc::new(TransportErrors::default());
        let writer_handle =
            tokio::spawn(run_writer_task(write, write_rx, errors.clone(), destroy_rx));
        let io = Self {
            read,
            eof: false,
            write_tx: write_tx.clone(),
            errors,
            flush_rx: None,
            shutdown_rx: None,
            trailers: ResponseTrailers::default(),
            final_chunk: None,
        };
        (io, write_tx, writer_handle)
    }

    pub(crate) fn into_read_half(self) -> ReadHalf<T> {
        self.read
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for HttpServerIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.eof {
            return Poll::Ready(Ok(()));
        }
        let remaining = buf.remaining();
        let result = Pin::new(&mut self.read).poll_read(cx, buf);
        // Hyper treats a reset before the next request header as a clean
        // connection close. Preserve the actual result for socket listeners.
        if let Poll::Ready(Err(error)) = &result {
            if error.kind() == io::ErrorKind::ConnectionReset {
                let _ = self.errors.read_reset.set(error.raw_os_error());
            }
        }
        if matches!(result, Poll::Ready(Ok(()))) && remaining > 0 && buf.remaining() == remaining {
            // Hyper drains reads before polling the service. If a complete
            // request and FIN arrive together, give that request its first
            // poll before reporting EOF. A still-pending response must then
            // see the disconnect, so do not enable permanent half-close.
            self.eof = true;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        result
    }
}

impl<T: Unpin> AsyncWrite for HttpServerIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Some(err) = self.errors.write_error() {
            return Poll::Ready(Err(err));
        }
        let bytes = if let Some((matched, mut end)) = self.final_chunk.take() {
            let expected = &b"0\r\n\r\n"[matched..];
            let n = expected.len().min(buf.len());
            if buf[..n] != expected[..n] {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Unexpected HTTP chunk terminator",
                )));
            }
            if n < expected.len() {
                self.final_chunk = Some((matched + n, end));
                return Poll::Ready(Ok(n));
            }
            end.extend_from_slice(&buf[n..]);
            end
        } else {
            buf.to_vec()
        };
        if self.write_tx.send(WriteCmd::Bytes(bytes)).is_err() {
            return Poll::Ready(Err(self.errors.write_or_broken_pipe()));
        }
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some(err) = self.errors.write_error() {
            self.flush_rx = None;
            return Poll::Ready(Err(err));
        }
        let staged = self.trailers.0.lock().unwrap().take();
        if let Some((end, resume)) = staged {
            if resume.send(()).is_ok() {
                self.final_chunk = Some((0, end));
            }
        }
        if self.flush_rx.is_none() {
            let (tx, rx) = oneshot::channel();
            if self.write_tx.send(WriteCmd::Flush(tx)).is_err() {
                return Poll::Ready(Err(self.errors.write_or_broken_pipe()));
            }
            self.flush_rx = Some(rx);
        }
        let rx = self.flush_rx.as_mut().expect("flush_rx initialized");
        match Pin::new(rx).poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(res)) => {
                self.flush_rx = None;
                Poll::Ready(res)
            },
            Poll::Ready(Err(_)) => {
                self.flush_rx = None;
                Poll::Ready(Err(self.errors.write_or_broken_pipe()))
            },
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some(err) = self.errors.write_error() {
            self.shutdown_rx = None;
            return Poll::Ready(Err(err));
        }
        if self.shutdown_rx.is_none() {
            let (tx, rx) = oneshot::channel();
            if self.write_tx.send(WriteCmd::Shutdown(tx)).is_err() {
                return Poll::Ready(Err(self.errors.write_or_broken_pipe()));
            }
            self.shutdown_rx = Some(rx);
        }
        let rx = self.shutdown_rx.as_mut().expect("shutdown_rx initialized");
        match Pin::new(rx).poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(res)) => {
                self.shutdown_rx = None;
                Poll::Ready(res)
            },
            Poll::Ready(Err(_)) => {
                self.shutdown_rx = None;
                Poll::Ready(Err(self.errors.write_or_broken_pipe()))
            },
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn is_1xx_status_line(line: &[u8]) -> bool {
    let Some(space) = line.iter().position(|&b| b == b' ') else {
        return false;
    };
    let rest = &line[space + 1..];
    rest.len() >= 3 && rest[0] == b'1' && rest[1].is_ascii_digit() && rest[2].is_ascii_digit()
}

/// Rewrite one serialized HTTP/1.x response header block (`head` without `\r\n\r\n`)
/// so that it carries `connection: close` (replacing `connection: keep-alive` if any).
fn rewrite_header_with_close(head: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(head);
    let mut lines = text.split("\r\n");
    let Some(status_line) = lines.next() else {
        return head.to_vec();
    };
    let mut out = String::with_capacity(head.len() + 24);
    out.push_str(status_line);
    let mut has_close = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("connection") {
                let lower_val = val.trim().to_ascii_lowercase();
                if lower_val == "keep-alive" {
                    continue;
                }
                if lower_val.split(',').any(|p| p.trim() == "close") {
                    has_close = true;
                }
            }
        }
        out.push_str("\r\n");
        out.push_str(line);
    }
    if !has_close {
        out.push_str("\r\nconnection: close");
    }
    out.push_str("\r\n\r\n");
    out.into_bytes()
}

async fn write_bytes_checked<T: AsyncWrite + Unpin>(
    writer: &mut WriteHalf<T>,
    bytes: &[u8],
    err_store: &TransportErrors,
) -> bool {
    if let Err(err) = writer.write_all(bytes).await {
        err_store.set_write(&err);
        false
    } else {
        true
    }
}

pub(crate) async fn wait_destroy(destroy_rx: &mut watch::Receiver<bool>) {
    while !*destroy_rx.borrow() {
        if destroy_rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

async fn run_writer_task<T: AsyncWrite + Unpin>(
    mut writer: WriteHalf<T>,
    mut write_rx: mpsc::UnboundedReceiver<WriteCmd>,
    err_store: Arc<TransportErrors>,
    mut destroy_rx: watch::Receiver<bool>,
) {
    tokio::select! {
        biased;
        _ = wait_destroy(&mut destroy_rx) => {},
        _ = run_writer_loop(&mut writer, &mut write_rx, &err_store) => {},
    }
}

async fn run_writer_loop<T: AsyncWrite + Unpin>(
    writer: &mut WriteHalf<T>,
    write_rx: &mut mpsc::UnboundedReceiver<WriteCmd>,
    err_store: &TransportErrors,
) {
    let mut inject_close_next = false;
    let mut suppress_header: Option<usize> = None;
    let mut pending_head: Vec<u8> = Vec::new();
    let mut failed = false;

    while let Some(cmd) = write_rx.recv().await {
        match cmd {
            WriteCmd::SuppressNextHeader => {
                suppress_header = Some(0);
            },
            WriteCmd::InjectCloseNextHeader => {
                if !failed && !pending_head.is_empty() {
                    let drained = std::mem::take(&mut pending_head);
                    if !write_bytes_checked(writer, &drained, err_store).await {
                        failed = true;
                    }
                }
                inject_close_next = true;
            },
            WriteCmd::Bytes(bytes) => {
                if failed {
                    continue;
                }
                // Consume only the internal header, including when Hyper splits it
                // across writes/flushes. Bytes following its terminator are raw data.
                let mut bytes = bytes.as_slice();
                if let Some(mut matched) = suppress_header {
                    let terminator = b"\r\n\r\n";
                    let mut consumed = 0;
                    for &byte in bytes {
                        consumed += 1;
                        matched = if byte == terminator[matched] {
                            matched + 1
                        } else if byte == b'\r' {
                            1
                        } else {
                            0
                        };
                        if matched == terminator.len() {
                            break;
                        }
                    }
                    if matched < terminator.len() {
                        suppress_header = Some(matched);
                        continue;
                    }
                    suppress_header = None;
                    bytes = &bytes[consumed..];
                }
                if !inject_close_next {
                    if !write_bytes_checked(writer, bytes, err_store).await {
                        failed = true;
                    }
                    continue;
                }
                pending_head.extend_from_slice(bytes);
                while inject_close_next {
                    let Some(end) = find_header_end(&pending_head) else {
                        if pending_head.len() > 256 * 1024 {
                            // Safety bound: stop buffering if malformed large write arrives.
                            let drained = std::mem::take(&mut pending_head);
                            if !write_bytes_checked(writer, &drained, err_store).await {
                                failed = true;
                            }
                            inject_close_next = false;
                        }
                        break;
                    };
                    let head_block: Vec<u8> = pending_head.drain(..end + 4).collect();
                    let first_line_end = head_block
                        .windows(2)
                        .position(|w| w == b"\r\n")
                        .unwrap_or(end);
                    if is_1xx_status_line(&head_block[..first_line_end]) {
                        if !write_bytes_checked(writer, &head_block, err_store).await {
                            failed = true;
                            inject_close_next = false;
                            break;
                        }
                        continue;
                    }
                    let rewritten = rewrite_header_with_close(&head_block[..end]);
                    inject_close_next = false;
                    if !write_bytes_checked(writer, &rewritten, err_store).await {
                        failed = true;
                        break;
                    }
                    if !pending_head.is_empty() {
                        let rest = std::mem::take(&mut pending_head);
                        if !write_bytes_checked(writer, &rest, err_store).await {
                            failed = true;
                        }
                    }
                }
            },
            WriteCmd::Flush(ack) => {
                if !failed && !pending_head.is_empty() {
                    let drained = std::mem::take(&mut pending_head);
                    if !write_bytes_checked(writer, &drained, err_store).await {
                        failed = true;
                    }
                    inject_close_next = false;
                }
                if failed {
                    let _ = ack.send(Err(err_store.write_or_broken_pipe()));
                    continue;
                }
                match writer.flush().await {
                    Ok(()) => {
                        let _ = ack.send(Ok(()));
                    },
                    Err(err) => {
                        err_store.set_write(&err);
                        failed = true;
                        let _ = ack.send(Err(err));
                    },
                }
            },
            WriteCmd::Shutdown(ack) => {
                if !failed && !pending_head.is_empty() {
                    let drained = std::mem::take(&mut pending_head);
                    if !write_bytes_checked(writer, &drained, err_store).await {
                        failed = true;
                    }
                }
                if failed {
                    let _ = ack.send(Err(err_store.write_or_broken_pipe()));
                    break;
                }
                match writer.shutdown().await {
                    Ok(()) => {
                        let _ = ack.send(Ok(()));
                    },
                    Err(err) => {
                        err_store.set_write(&err);
                        let _ = ack.send(Err(err));
                    },
                }
                break;
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn trailers_survive_split_terminators_without_consuming_the_next_response() {
        let (stream, mut peer) = tokio::io::duplex(4096);
        let (_destroy, receiver) = watch::channel(false);
        let (mut io, _tx, writer) = HttpServerIo::split_with_writer(stream, receiver);
        let mut fields = hyper::HeaderMap::new();
        fields.append("x-test", "one".parse().unwrap());
        fields.append("x-test", "two".parse().unwrap());
        fields.insert("content-length", "12".parse().unwrap());

        let resume = io.trailers.stage(&fields);
        io.write_all(b"5\r\n0\r\n\r\n\r\n").await.unwrap();
        io.flush().await.unwrap();
        resume.await.unwrap();
        io.write_all(b"0\r").await.unwrap();
        io.flush().await.unwrap();
        io.write_all(b"\n\r\nHTTP/1.1 204 No Content\r\n\r\n")
            .await
            .unwrap();
        io.shutdown().await.unwrap();
        let mut bytes = Vec::new();
        peer.read_to_end(&mut bytes).await.unwrap();
        writer.await.unwrap();
        assert_eq!(bytes, b"5\r\n0\r\n\r\n\r\n0\r\nx-test: one\r\nx-test: two\r\n\r\nHTTP/1.1 204 No Content\r\n\r\n");
    }

    #[tokio::test]
    async fn upgrade_suppresses_only_internal_header_across_writes_and_flushes() {
        let (stream, mut peer) = tokio::io::duplex(4096);
        let (destroy, receiver) = watch::channel(false);
        let (_io, tx, writer) = HttpServerIo::split_with_writer(stream, receiver);
        tx.send(WriteCmd::Bytes(b"earlier response".to_vec()))
            .unwrap();
        tx.send(WriteCmd::SuppressNextHeader).unwrap();
        tx.send(WriteCmd::Bytes(
            b"HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r".to_vec(),
        ))
        .unwrap();
        let (ack, flushed) = oneshot::channel();
        tx.send(WriteCmd::Flush(ack)).unwrap();
        flushed.await.unwrap().unwrap();
        tx.send(WriteCmd::Bytes(b"\n\r".to_vec())).unwrap();
        tx.send(WriteCmd::Bytes(b"\napplication handshake".to_vec()))
            .unwrap();
        tx.send(WriteCmd::Bytes(b" and websocket frame".to_vec()))
            .unwrap();
        let (ack, closed) = oneshot::channel();
        tx.send(WriteCmd::Shutdown(ack)).unwrap();
        let mut bytes = Vec::new();
        peer.read_to_end(&mut bytes).await.unwrap();
        closed.await.unwrap().unwrap();
        writer.await.unwrap();
        assert_eq!(
            bytes,
            b"earlier responseapplication handshake and websocket frame"
        );
        drop(destroy);
    }
}
