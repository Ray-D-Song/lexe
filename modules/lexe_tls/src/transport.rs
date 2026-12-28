// SPDX-License-Identifier: Apache-2.0
//! TLS can take ownership of an attached TCP socket or wrap an arbitrary JS
//! Duplex (including a tunnel, a Unix socket, or a second layer of TLS).
use crate::tls_socket::TlsSocket;
use lexe_net::{PrefixedTcpStream, Socket};
use rquickjs::{function::This, Class, Ctx, Exception, Function, IntoJs, Promise, Result, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, Mutex};

pub(crate) trait Transport: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Transport for T {}
// Inspect just the first record header before handing it to the provider.
// TLS 1.2 permits at most 2^14 + 2048 bytes. Reject oversized input before
// emitting an alert to a peer that may not speak TLS at all.
pub(crate) struct Io {
    inner: Box<dyn Transport>,
    header: [u8; 5],
    seen: usize,
    pub(crate) ocsp: Option<StatusSlot>,
    pub(crate) trace_records: Option<Arc<AtomicBool>>,
    received: RecordHeaders,
    sent: RecordHeaders,
}

pub(crate) type StatusSlot = Arc<std::sync::Mutex<Option<Vec<u8>>>>;

impl Io {
    pub(crate) fn new(inner: impl Transport + 'static) -> Self {
        Self {
            inner: Box::new(inner),
            header: [0; 5],
            seen: 0,
            ocsp: None,
            trace_records: None,
            received: RecordHeaders::default(),
            sent: RecordHeaders::default(),
        }
    }
}

// enableTrace() can be called after the handshake. Keep track of
// record boundaries even while logging is off, including partial reads
// and writes. Never copy or print a payload.
#[derive(Default)]
struct RecordHeaders {
    header: [u8; 5],
    used: u8,
    remaining: u16,
    hello_seen: bool,
}

impl RecordHeaders {
    fn advance(
        &mut self,
        mut bytes: &[u8],
        mut on_record: impl FnMut(u8, u16, u16, Option<&'static str>),
    ) {
        while !bytes.is_empty() {
            if self.remaining != 0 {
                let n = bytes.len().min(self.remaining as usize);
                self.remaining -= n as u16;
                bytes = &bytes[n..];
                continue;
            }
            let start = self.used as usize;
            let n = bytes.len().min(5 - start);
            self.header[start..start + n].copy_from_slice(&bytes[..n]);
            self.used += n as u8;
            bytes = &bytes[n..];
            if self.used != 5 {
                return;
            }
            let [kind, major, minor, hi, lo] = self.header;
            let size = u16::from_be_bytes([hi, lo]);
            // Only the first cleartext handshake message in each
            // direction can identify the Hello. Its type may be split
            // across transport reads from the record header.
            let hello = if !self.hello_seen && kind == 22 && size != 0 {
                let Some(first) = bytes.first() else {
                    return;
                };
                self.hello_seen = true;
                match first {
                    1 => Some("ClientHello"),
                    2 => Some("ServerHello"),
                    _ => None,
                }
            } else {
                None
            };
            self.used = 0;
            self.remaining = size;
            on_record(kind, u16::from_be_bytes([major, minor]), size, hello);
        }
    }
}

impl Io {
    fn observe(&mut self, received: bool, bytes: &[u8]) {
        let Some(flag) = &self.trace_records else {
            return;
        };
        let enabled = flag.load(Ordering::Relaxed);
        let (records, direction) = if received {
            (&mut self.received, "Received")
        } else {
            (&mut self.sent, "Sent")
        };
        records.advance(bytes, |kind, version, size, hello| {
            if enabled {
                use std::io::Write;
                let label = hello.unwrap_or(match kind {
                    20 => "ChangeCipherSpec",
                    21 => "Alert",
                    22 => "Handshake",
                    23 => "ApplicationData",
                    _ => "Unknown",
                });
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "{direction} TLS Record: {label}, version=0x{version:04x}, length={size}"
                );
            }
        });
    }
}

#[test]
fn observes_fragmented_and_coalesced_tls_records() {
    let mut headers = RecordHeaders::default();
    let mut events = Vec::new();
    for chunk in [
        &[22, 3][..],
        &[1, 0, 2],
        &[1],
        &[0, 23, 3, 3, 0, 0, 22, 3, 3, 0, 1, 2],
    ] {
        headers.advance(chunk, |kind, version, size, hello| {
            events.push((kind, version, size, hello))
        });
    }
    assert_eq!(
        events,
        [
            (22, 0x0301, 2, Some("ClientHello")),
            (23, 0x0303, 0, None),
            (22, 0x0303, 1, None),
        ]
    );
}

impl AsyncRead for Io {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let offset = data.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, data);
        let n = self.seen;
        if n < 5 && matches!(result, Poll::Ready(Ok(()))) {
            let bytes = &data.filled()[offset..];
            let end = n + (5 - n).min(bytes.len());
            self.header[n..end].copy_from_slice(&bytes[..end - n]);
            self.seen = end;
            if end == 5 {
                let issue = if u16::from_be_bytes([self.header[3], self.header[4]]) > 18432 {
                    Some("oversized frame")
                } else if !(20..=24).contains(&self.header[0]) {
                    Some("InvalidContentType")
                } else {
                    None
                };
                if let Some(issue) = issue {
                    data.set_filled(offset);
                    return Poll::Ready(Err(io::Error::new(io::ErrorKind::InvalidData, issue)));
                }
            }
        }
        if matches!(result, Poll::Ready(Ok(()))) {
            self.observe(true, &data.filled()[offset..]);
        }
        result
    }
}

impl AsyncWrite for Io {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        // The outer handshake driver consumes this slot and schedules the
        // next poll. A JS listener can still cancel before Finished is sent.
        if self
            .ocsp
            .as_ref()
            .is_some_and(|slot| slot.lock().unwrap().is_some())
        {
            return Poll::Pending;
        }
        let result = Pin::new(&mut self.inner).poll_write(cx, data);
        if let Poll::Ready(Ok(written)) = result {
            self.observe(false, &data[..written]);
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub(crate) async fn attach<'js>(
    ctx: &Ctx<'js>,
    target: &Class<'js, TlsSocket<'js>>,
    value: &Value<'js>,
) -> Result<Io> {
    let source = value
        .as_object()
        .ok_or_else(|| Exception::throw_type(ctx, "socket must be a Duplex"))?;
    // take_transport collects bytes the plaintext reader pushed into JS,
    // including an unshifted prefix. A pending JS write must stay ordered
    // ahead of ClientHello, so keep its Duplex in the transport path.
    if let Some(socket) = crate::client::net_handle_of(value) {
        let (control, options) = socket.borrow().tcp_control_and_options();
        if socket.borrow().transport_attached()
            && source
                .get::<_, Option<usize>>("writableLength")?
                .unwrap_or(0)
                == 0
        {
            let attempts: Value = source.get("autoSelectFamilyAttemptedAddresses")?;
            if attempts.is_array() {
                let owner = target.borrow().js_owner_ref();
                owner
                    .as_ref()
                    .unwrap_or(target)
                    .set("autoSelectFamilyAttemptedAddresses", attempts)?;
            }
            let guard = socket.borrow_mut().track_handoff();
            let (read, write, prefix) = Socket::begin_handoff(ctx, socket.clone()).await?;
            TlsSocket::adopt_tcp_control(target, ctx, control, options)?;
            let addresses = socket.borrow();
            let mut dest = target.borrow_mut();
            dest.listener = Some(std::sync::Arc::downgrade(&guard));
            dest.remote_address = addresses.remote_address();
            dest.remote_port = addresses.remote_port();
            dest.remote_family = addresses.remote_family();
            dest.local_address = addresses.local_address();
            dest.local_port = addresses.local_port();
            dest.local_family = addresses.local_family();
            return Ok(Io::new(
                PrefixedTcpStream::new(prefix, read, write).track_close(guard),
            ));
        }
    }

    // A CONNECT tunnel may itself be encrypted. Transfer both halves of
    // the outer TLS stream as a unit so its old plaintext listeners cannot
    // consume inner records, even if an earlier write is still flushing.
    if let Some(parent) = source
        .get::<_, Option<Value>>("_handle")?
        .and_then(|value| Class::<TlsSocket>::from_value(&value).ok())
        .filter(|socket| socket.borrow().transport_attached())
    {
        let (read, write, prefix) = TlsSocket::begin_http2_handoff(ctx, parent).await?;
        TlsSocket::js_ref(This(target.clone()));
        return Ok(Io::new(PrefixedTcpStream::new(prefix, read, write)));
    }
    // The functions only capture Rust IO halves. No JS reference is hidden
    // from the GC. Bound both directions and let the JS stream apply pressure.
    let (writer, input) = mpsc::channel(1);
    let (output, reader) = mpsc::channel(1);
    let io = JsTransport {
        input,
        reading: None,
        output: Some(output),
        pending: None,
    };
    let reader = Arc::new(Mutex::new(reader));
    let writer = std::cell::RefCell::new(Some(writer));
    let receive = Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
        let reader = reader.clone();
        Promise::wrap_future(&ctx.clone(), async move {
            let Some((data, ack)) = reader.lock().await.recv().await else {
                return rquickjs::Null.into_js(&ctx);
            };
            let ack = std::cell::Cell::new(Some(ack));
            let packet = rquickjs::Array::new(ctx.clone())?;
            packet.set(0, lexe_buffer::Buffer(data))?;
            packet.set(
                1,
                Function::new(ctx.clone(), move |ok: bool| {
                    if let Some(tx) = ack.take() {
                        let _ = tx.send(ok);
                    }
                })?,
            )?;
            Ok(packet.into_value())
        })
    })?;
    let send = Function::new(ctx.clone(), move |ctx: Ctx<'js>, value: Value<'js>| {
        // Submit synchronously, while the source is still in its data
        // callback. Resume the JS reader only once TLS consumed this chunk.
        if value.is_null() {
            writer.borrow_mut().take();
            return Promise::wrap_future(&ctx, async { false });
        }
        let bytes = lexe_utils::bytes::ObjectBytes::from(&ctx, &value)?
            .as_bytes(&ctx)?
            .to_vec();
        let (tx, rx) = oneshot::channel();
        if let Some(writer) = writer.borrow().as_ref() {
            if let Err(mpsc::error::TrySendError::Full(_)) = writer.try_send((bytes, tx)) {
                return Err(Exception::throw_message(&ctx, "TLS input still pending"));
            }
        }
        Promise::wrap_future(&ctx, async move { rx.await.unwrap_or(false) })
    })?;
    let owner = target
        .borrow()
        .js_owner_ref()
        .ok_or_else(|| Exception::throw_message(ctx, "Socket closed"))?;
    owner
        .get::<_, Function>("_bindEncryptedStream")?
        .call::<_, ()>((This(owner), source.clone(), send, receive))?;
    Ok(Io::new(io))
}

// Each encrypted write must cross the JS stream before a flush (or
// close_notify) can complete. A duplex pipe alone would acknowledge the
// write as soon as the bytes were copied into its intermediate buffer.
struct JsTransport {
    input: mpsc::Receiver<(Vec<u8>, oneshot::Sender<bool>)>,
    reading: Option<(io::Cursor<Vec<u8>>, oneshot::Sender<bool>)>,
    output: Option<mpsc::Sender<(Vec<u8>, oneshot::Sender<bool>)>>,
    pending: Option<oneshot::Receiver<bool>>,
}

impl AsyncRead for JsTransport {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.reading.is_none() {
            let Some((chunk, done)) = std::task::ready!(self.input.poll_recv(cx)) else {
                return Poll::Ready(Ok(()));
            };
            self.reading = Some((io::Cursor::new(chunk), done));
        }
        let (mut chunk, done) = self.reading.take().unwrap();
        let bytes = &chunk.get_ref()[chunk.position() as usize..];
        let n = bytes.len().min(buf.remaining());
        buf.put_slice(&bytes[..n]);
        if n == bytes.len() {
            let _ = done.send(true);
        } else {
            chunk.set_position(chunk.position() + n as u64);
            self.reading = Some((chunk, done));
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for JsTransport {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        std::task::ready!(self.as_mut().poll_flush(cx))?;
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let output = self.output.as_ref().ok_or(io::ErrorKind::BrokenPipe)?;
        let n = data.len().min(16 * 1024);
        let (tx, rx) = oneshot::channel();
        output
            .try_send((data[..n].to_vec(), tx))
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        self.pending = Some(rx);
        Poll::Ready(Ok(n))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        use std::future::Future;
        if let Some(rx) = self.pending.as_mut() {
            let result = std::task::ready!(Pin::new(rx).poll(cx));
            self.pending = None;
            if !matches!(result, Ok(true)) {
                return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
            }
        }
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        std::task::ready!(self.as_mut().poll_flush(cx))?;
        self.output.take();
        Poll::Ready(Ok(()))
    }
}

// The JS socket can query an established TLS connection synchronously.
// The two I/O tasks own the stream and the socket holds only a Weak handle.
// Each poll releases its lock before any JS callback is invoked.
use std::{
    io,
    pin::Pin,
    sync::{Mutex as SyncMutex, Weak},
    task::{Context, Poll},
};
use tokio::io::ReadBuf;

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
type Engine = tokio_rustls::TlsStream<Io>;
#[cfg(not(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola")))]
type Engine = tokio_openssl::SslStream<Io>;

#[derive(Clone)]
pub(crate) struct Connection(Arc<SyncMutex<Engine>>);

#[derive(Default)]
pub(crate) struct Control(Weak<SyncMutex<Engine>>);

impl Control {
    pub(crate) fn attach(&mut self, stream: impl Into<Engine>) -> Connection {
        let io = Arc::new(SyncMutex::new(stream.into()));
        self.0 = Arc::downgrade(&io);
        Connection(io)
    }

    pub(crate) fn export(
        &self,
        length: usize,
        label: &str,
        context: Option<&[u8]>,
    ) -> std::result::Result<Vec<u8>, String> {
        let io = self.0.upgrade().ok_or("TLS socket is closed")?;
        let stream = io.lock().map_err(|_| "TLS socket is unavailable")?;
        let data = vec![0; length];
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        {
            use tokio_rustls::TlsStream;
            let value = match &*stream {
                TlsStream::Client(s) => {
                    s.get_ref()
                        .1
                        .export_keying_material(data, label.as_bytes(), context)
                },
                TlsStream::Server(s) => {
                    s.get_ref()
                        .1
                        .export_keying_material(data, label.as_bytes(), context)
                },
            };
            value.map_err(|err| err.to_string())
        }
        #[cfg(not(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola")))]
        {
            let mut data = data;
            stream
                .ssl()
                .export_keying_material(&mut data, label, context)
                .map_err(|err| err.to_string())?;
            Ok(data)
        }
    }

    pub(crate) fn finished(&self, peer: bool) -> Option<Vec<u8>> {
        let io = self.0.upgrade()?;
        let stream = io.lock().ok()?;
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        {
            let state = stream.get_ref().1;
            let data = if peer {
                state.peer_finished()
            } else {
                state.local_finished()
            };
            data.map(<[u8]>::to_vec)
        }
        #[cfg(not(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola")))]
        {
            let mut buf = [0u8; 64];
            let ssl = stream.ssl();
            let len = if peer {
                ssl.peer_finished(&mut buf)
            } else {
                ssl.finished(&mut buf)
            };
            (len > 0 && len <= buf.len()).then(|| buf[..len].to_vec())
        }
    }

    pub(crate) fn group(&self) -> Option<&'static str> {
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        {
            let io = self.0.upgrade()?;
            let stream = io.lock().ok()?;
            let name = stream.get_ref().1.negotiated_key_exchange_group()?.name();
            name.as_str()
        }
        #[cfg(not(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola")))]
        None
    }
}

impl AsyncRead for Connection {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.0.lock().unwrap()).poll_read(cx, data)
    }
}

impl AsyncWrite for Connection {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut *self.0.lock().unwrap()).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.0.lock().unwrap()).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.0.lock().unwrap()).poll_shutdown(cx)
    }
}
