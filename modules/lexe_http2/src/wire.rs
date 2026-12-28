// SPDX-License-Identifier: Apache-2.0

//! h2 owns validation, flow control, SETTINGS acknowledgements and GOAWAY.
//! It doesn't expose peer SETTINGS, arbitrary PING payloads or the GOAWAY
//! debug data. Observe these at the plaintext I/O boundary. DATA, HPACK and
//! unknown frame bodies pass through directly, even for large responses.

use bytes::{Buf, BytesMut};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    io,
    pin::Pin,
    rc::Rc,
    task::{ready, Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf},
    sync::Notify,
};

const PREFACE: usize = 24;
const HEADER: usize = 9;
const DATA: u8 = 0;
const HEADERS: u8 = 1;
const SETTINGS: u8 = 4;
const PUSH_PROMISE: u8 = 5;
pub(super) const PING: u8 = 6;
const GOAWAY: u8 = 7;
const WINDOW_UPDATE: u8 = 8;
const CONTINUATION: u8 = 9;
pub(super) const ALTSVC: u8 = 10;
pub(super) const ORIGIN: u8 = 12;
const ACK: u8 = 1;
const END_HEADERS: u8 = 4;
const END_STREAM: u8 = 1;

// On a handed-off server socket h2 may parse several complete requests and
// see EOF in one poll. Let the accept loop drain its queue before h2 tears
// down the connection and discards those streams.
#[derive(Default, Clone, Copy, PartialEq)]
pub(super) enum PeerEnd {
    #[default]
    PassThrough,
    Watching,
    Pending,
}

#[derive(Default)]
pub struct Link {
    pub(super) peer_end: Cell<PeerEnd>,
    pub ready: Notify,
    pub events: RefCell<VecDeque<(&'static str, Vec<u8>)>>,
    pub settings: RefCell<VecDeque<Vec<u8>>>,
    pub frames: RefCell<BytesMut>,
    pub frame_count: Cell<usize>,
    pub goaway: RefCell<Option<Vec<u8>>>,
    pub next_stream: Rc<Cell<u32>>,
    pub last_stream: Cell<u32>,
    received_goaway: Cell<bool>,
    internal_ping: RefCell<Option<Vec<u8>>>,
    flooded: Cell<bool>,
    pub bytes_sent: Cell<u64>,
    pub data_sent: Rc<Cell<u64>>,
    pub bytes_received: Cell<u64>,
    pub frames_sent: Cell<u64>,
    pub frames_received: Cell<u64>,
    pub target_window: Cell<Option<u32>>,
    pub window_pending: Cell<bool>,
    pub local_window: Cell<i64>,
    pub remote_window: Cell<i64>,
}

impl Link {
    pub fn new(server: bool) -> Rc<Self> {
        Rc::new(Self {
            next_stream: Rc::new(Cell::new(if server { 2 } else { 1 })),
            local_window: Cell::new(65535),
            remote_window: Cell::new(65535),
            ..Default::default()
        })
    }

    pub fn send_frame(&self, kind: u8, id: u32, payload: &[u8]) {
        self.frame_count.set(self.frame_count.get() + 1);
        Self::append_frame(&mut self.frames.borrow_mut(), kind, id, payload);
        self.ready.notify_one();
    }

    fn append_frame(out: &mut BytesMut, kind: u8, id: u32, payload: &[u8]) {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
        out.extend_from_slice(&[kind, 0]);
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(payload);
    }

    // A session listener can reject a connection before h2 owns the socket.
    // A server's first frame must still be SETTINGS, even on this path.
    pub(super) fn reject_before_handoff(&self, settings: &[u8]) -> Option<Vec<u8>> {
        let goaway = self.goaway.take()?;
        let mut frames = BytesMut::with_capacity(2 * HEADER + settings.len() + goaway.len());
        Self::append_frame(&mut frames, SETTINGS, 0, settings);
        Self::append_frame(&mut frames, GOAWAY, 0, &goaway);
        Some(frames.into())
    }

    fn event(&self, kind: &'static str, data: Vec<u8>) {
        // Bound the number of pending control notifications. A peer can
        // otherwise keep the connection poll busy before JS gets a turn.
        const MAX_PENDING_EVENTS: usize = 1000;
        if self.flooded.get() {
            return;
        }
        let mut events = self.events.borrow_mut();
        if events.len() >= MAX_PENDING_EVENTS {
            events.clear();
            self.flooded.set(true);
            events.push_back(("flood", Vec::new()));
        } else {
            events.push_back((kind, data));
        }
        self.ready.notify_one();
    }
}

// h2 exposes only the reset when END_STREAM and RST_STREAM arrive in one
// read. Remember the frame boundary for live uploads, without copying data
// or retaining IDs after a request is cancelled.
#[derive(Clone)]
pub(super) struct ResponseEnds {
    streams: Rc<RefCell<HashMap<u32, bool>>>,
    opened: Rc<tokio::sync::watch::Sender<u32>>,
    pub goaway: Rc<Cell<Option<u32>>>,
}

pub(super) struct ResponseEnd {
    ends: ResponseEnds,
    id: u32,
}

impl Default for ResponseEnds {
    fn default() -> Self {
        Self {
            streams: Default::default(),
            goaway: Default::default(),
            opened: Rc::new(tokio::sync::watch::Sender::new(0)),
        }
    }
}

impl ResponseEnds {
    pub fn openings(&self) -> tokio::sync::watch::Receiver<u32> {
        self.opened.subscribe()
    }

    pub fn track(&self, id: u32) -> ResponseEnd {
        self.streams.borrow_mut().insert(id, false);
        ResponseEnd {
            ends: self.clone(),
            id,
        }
    }
}

impl ResponseEnd {
    pub fn received(&self) -> bool {
        self.ends.streams.borrow().get(&self.id) == Some(&true)
    }
}

impl Drop for ResponseEnd {
    fn drop(&mut self) {
        self.ends.streams.borrow_mut().remove(&self.id);
    }
}

#[derive(Default)]
struct Cursor {
    header: [u8; HEADER],
    used: usize,
    remaining: usize,
    preface: bool,
    continuation: bool,
    started: bool,
    capture: bool,
    goaway_only: bool,
    uploads: Option<ResponseEnds>,
    body: Vec<u8>,
}

impl Cursor {
    fn new(preface: bool) -> Self {
        Self {
            preface,
            remaining: if preface { PREFACE } else { 0 },
            ..Default::default()
        }
    }

    fn kind(&self) -> u8 {
        self.header[3]
    }
    fn flags(&self) -> u8 {
        self.header[4]
    }
    fn id(&self) -> u32 {
        u32::from_be_bytes(self.header[5..9].try_into().unwrap()) & 0x7fff_ffff
    }

    fn boundary(&self) -> bool {
        self.used == 0 && self.remaining == 0 && !self.continuation && self.started
    }

    fn observe(&mut self, mut data: &[u8], link: &Link, incoming: bool) {
        while !data.is_empty() {
            if self.remaining == 0 {
                let n = (HEADER - self.used).min(data.len());
                self.header[self.used..self.used + n].copy_from_slice(&data[..n]);
                self.used += n;
                data = &data[n..];
                if self.used < HEADER {
                    break;
                }
                self.used = 0;
                self.started = true;
                let [a, b, c, ..] = self.header;
                self.remaining = u32::from_be_bytes([0, a, b, c]) as usize;
                let id = self.id();
                // Decide once at the header. Never mistake the tail of an
                // oversized or malformed frame for a separate control event.
                self.capture = (incoming
                    && self.kind() == ALTSVC
                    && (2..=16384).contains(&self.remaining))
                    || id == 0
                        && match self.kind() {
                            SETTINGS if incoming && self.flags() & ACK != 0 => self.remaining == 0,
                            SETTINGS if incoming => {
                                self.remaining <= 16_384 && self.remaining % 6 == 0
                            },
                            PING => self.remaining == 8,
                            ORIGIN if incoming && self.flags() == 0 => self.remaining <= 16384,
                            GOAWAY if incoming => (8..=16_384).contains(&self.remaining),
                            WINDOW_UPDATE => self.remaining == 4,
                            _ => false,
                        };
                match self.kind() {
                    HEADERS | PUSH_PROMISE | CONTINUATION => {
                        self.continuation = self.flags() & END_HEADERS == 0;
                        if self.kind() == HEADERS {
                            if incoming {
                                link.last_stream.set(link.last_stream.get().max(id));
                            } else if id % 2 == link.next_stream.get() % 2 {
                                link.next_stream.set(link.next_stream.get().max(id + 2));
                            }
                        }
                    },
                    DATA => {
                        if incoming && self.remaining == 0 && self.flags() & END_STREAM == 0 {
                            link.event("emptyData", Vec::new());
                        }
                        // Start at the protocol default. A busy stream needs
                        // connection credit beyond its own receive window so
                        // a paused reader cannot stall another request.
                        if incoming
                            && self.remaining > 0
                            && link.target_window.get().is_none()
                            && link.local_window.get() - self.remaining as i64 <= 32768
                        {
                            link.target_window
                                .set(Some(crate::session::CONNECTION_WINDOW));
                            link.ready.notify_one();
                        }
                        let window = if incoming {
                            &link.local_window
                        } else {
                            &link.remote_window
                        };
                        window.set(window.get() - self.remaining as i64);
                    },
                    _ => {},
                }
            }
            let n = self.remaining.min(data.len());
            if !incoming && !self.preface && self.kind() == DATA && n != 0 {
                link.data_sent
                    .set(link.data_sent.get().wrapping_add(n as u64));
            }
            if self.capture {
                self.body.extend_from_slice(&data[..n]);
            }
            self.remaining -= n;
            data = &data[n..];
            if self.remaining == 0 {
                if !self.preface && !self.goaway_only {
                    let count = if incoming {
                        &link.frames_received
                    } else {
                        &link.frames_sent
                    };
                    count.set(count.get() + 1);
                }
                if self.preface {
                    self.preface = false;
                } else if self.capture {
                    self.finish(link, incoming);
                    self.capture = false;
                } else if !incoming
                    && matches!(self.kind(), HEADERS | CONTINUATION)
                    && self.flags() & END_HEADERS != 0
                {
                    if let Some(ends) = &self.uploads {
                        let id = self.id();
                        ends.opened.send_if_modified(|last| {
                            if *last >= id {
                                return false;
                            }
                            *last = id;
                            true
                        });
                    }
                } else if incoming
                    && self.flags() & END_STREAM != 0
                    && matches!(self.kind(), DATA | HEADERS)
                {
                    if let Some(ends) = &self.uploads {
                        if let Some(ended) = ends.streams.borrow_mut().get_mut(&self.id()) {
                            *ended = true;
                        }
                    }
                }
            }
        }
    }

    fn finish(&mut self, link: &Link, incoming: bool) {
        let data = std::mem::take(&mut self.body);
        if self.goaway_only && self.kind() != GOAWAY {
            return;
        }
        let ack = self.flags() & ACK != 0;
        match self.kind() {
            SETTINGS if incoming && data.len() % 6 == 0 => {
                link.event(if ack { "ack" } else { "settings" }, data)
            },
            // Application pings are queued separately by send_frame().
            // Only h2's own shutdown probe is written through this cursor.
            PING if !incoming && !ack => {
                link.internal_ping.replace(Some(data));
            },
            PING if incoming && data.len() == 8 => {
                if ack && link.internal_ping.borrow().as_ref() == Some(&data) {
                    link.internal_ping.take();
                } else {
                    link.event(if ack { "pong" } else { "ping" }, data);
                }
            },
            GOAWAY if incoming && data.len() >= 8 => {
                link.received_goaway.set(true);
                if let Some(ends) = &self.uploads {
                    ends.goaway
                        .set(Some(u32::from_be_bytes(data[4..8].try_into().unwrap())));
                }
                link.event("goaway", data);
            },
            ALTSVC if incoming => {
                let mut frame = self.id().to_be_bytes().to_vec();
                frame.extend_from_slice(&data);
                link.event("altsvc", frame);
            },
            ORIGIN if incoming => link.event("origin", data),
            WINDOW_UPDATE if data.len() == 4 => {
                let delta = u32::from_be_bytes(data.try_into().unwrap()) & 0x7fff_ffff;
                let window = if incoming {
                    &link.remote_window
                } else {
                    &link.local_window
                };
                window.set(window.get() + i64::from(delta));
            },
            _ => {},
        }
    }
}

pub struct SessionIo<T> {
    inner: T,
    link: Rc<Link>,
    rx: Cursor,
    tx: Cursor,
    pending: BytesMut,
    staging_header: bool,
    replaced: bool,
    flush: bool,
    pub split_frames: bool,
    padding_left: usize,
}

impl<T: AsyncWrite + Unpin> SessionIo<T> {
    pub fn new(inner: T, link: Rc<Link>, server: bool) -> Self {
        Self {
            inner,
            link,
            rx: Cursor::new(server),
            tx: Cursor::new(!server),
            pending: BytesMut::new(),
            staging_header: false,
            replaced: false,
            flush: false,
            split_frames: false,
            padding_left: 0,
        }
    }

    pub(super) fn observe_responses(&mut self, uploads: ResponseEnds) {
        self.tx.uploads = Some(uploads.clone());
        self.rx.uploads = Some(uploads);
    }

    fn poll_pending(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        loop {
            if self.pending.is_empty() && self.tx.boundary() {
                let mut frames = self.link.frames.borrow_mut();
                if !frames.is_empty() {
                    std::mem::swap(&mut self.pending, &mut frames);
                    let count = self.link.frame_count.replace(0);
                    self.link
                        .frames_sent
                        .set(self.link.frames_sent.get() + count as u64);
                    self.flush = true;
                }
            }
            if self.pending.is_empty() {
                break;
            }
            let n = ready!(Pin::new(&mut self.inner).poll_write(cx, &self.pending))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.link
                .bytes_sent
                .set(self.link.bytes_sent.get() + n as u64);
            self.pending.advance(n);
        }
        if self.flush {
            ready!(Pin::new(&mut self.inner).poll_flush(cx))?;
            self.flush = false;
        }
        Poll::Ready(Ok(()))
    }
}

impl<T: AsyncRead + Unpin> SessionIo<T> {
    // After an early response, DATA may still arrive from the client's
    // previous flow-control window. Closing the read half with bytes queued
    // can reset the TCP connection, even after GOAWAY. Read through EOF,
    // allowing frame overhead, without keeping a stalled peer alive.
    pub async fn drain_uploads(&mut self) {
        let limit = 2 * u64::from(crate::session::CONNECTION_WINDOW);
        let mut input = (&mut self.inner).take(limit);
        let mut sink = tokio::io::sink();
        let drain = tokio::io::copy(&mut input, &mut sink);
        let _ = tokio::time::timeout(std::time::Duration::from_millis(100), drain).await;
    }

    // h2 completes a local close after shutting down the write half. When
    // both sides close together, the peer's final GOAWAY may still be in
    // flight. Continue the existing frame parser through EOF, with bounds
    // for peers that leave the connection open or keep sending other data.
    pub async fn drain_goaway(&mut self) {
        if self.link.received_goaway.get() || self.link.next_stream.get() == 1 {
            return;
        }
        // The write half is closed. Only deliver the peer's final GOAWAY.
        // In particular h2 may send its shutdown PING in the same packet.
        self.rx.goaway_only = true;
        let drain = async {
            let mut buf = [0; 4096];
            let mut remaining = 64 * 1024;
            while remaining != 0 && !self.link.received_goaway.get() {
                let len = remaining.min(buf.len());
                match self.inner.read(&mut buf[..len]).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        self.rx.observe(&buf[..n], &self.link, true);
                        remaining -= n;
                    },
                }
            }
        };
        let _ = tokio::time::timeout(std::time::Duration::from_millis(100), drain).await;
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin> AsyncRead for SessionIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let io = &mut *self;
        if io.link.flooded.get() {
            // Give the session task a chance to deliver the failure before
            // accepting any more input. The write half can still send GOAWAY.
            return Poll::Pending;
        }
        // A ping may be the only work queued on an otherwise idle session.
        // A blocked write must never prevent reads (including window updates).
        if let Poll::Ready(result) = io.poll_pending(cx) {
            result?;
        }
        if io.link.peer_end.get() == PeerEnd::Pending {
            return Poll::Pending;
        }
        let start = buf.filled().len();
        ready!(Pin::new(&mut io.inner).poll_read(cx, buf))?;
        if buf.filled().len() == start
            && buf.remaining() > 0
            && io.link.peer_end.get() == PeerEnd::Watching
        {
            io.link.peer_end.set(PeerEnd::Pending);
            return Poll::Pending;
        }
        io.link
            .bytes_received
            .set(io.link.bytes_received.get() + (buf.filled().len() - start) as u64);
        io.rx.observe(&buf.filled()[start..], &io.link, true);
        Poll::Ready(Ok(()))
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for SessionIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let io = &mut *self;
        ready!(io.poll_pending(cx))?;
        let tx = &mut io.tx;
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let mut n = data.len();
        if io.replaced {
            n = n.min(tx.remaining);
            tx.observe(&data[..n], &io.link, false);
            io.replaced = tx.remaining != 0;
            return Poll::Ready(Ok(n));
        }
        // JS Duplex transports expose each write to data listeners. Keep
        // frame boundaries, and pass a padded DATA frame as header, pad
        // length, unmodified user bytes, then trailing padding.
        if io.split_frames {
            if tx.remaining == 0 && tx.used == 0 && data.len() >= HEADER {
                let size = u32::from_be_bytes([0, data[0], data[1], data[2]]) as usize;
                n = n.min(if data[3] == DATA {
                    HEADER
                } else {
                    HEADER + size
                });
            } else if tx.remaining != 0 {
                n = n.min(tx.remaining);
                if !tx.preface && tx.kind() == DATA && tx.flags() & 8 != 0 {
                    let [a, b, c, ..] = tx.header;
                    let size = u32::from_be_bytes([0, a, b, c]) as usize;
                    if tx.remaining == size {
                        io.padding_left = data[0] as usize;
                        n = 1;
                    } else if tx.remaining > io.padding_left {
                        n = n.min(tx.remaining - io.padding_left);
                    }
                }
            }
        }
        // Only stage a header while adding settings h2 cannot encode. Never
        // rewrite ACKs or split a HEADERS/CONTINUATION sequence with a PING.
        if !io.link.settings.borrow().is_empty() {
            if tx.remaining != 0 {
                n = n.min(tx.remaining);
            } else {
                n = n.min(HEADER - tx.used);
                if tx.used == 0 || io.staging_header {
                    io.staging_header = true;
                    tx.observe(&data[..n], &io.link, false);
                    if tx.used == 0 {
                        io.staging_header = false;
                        let mut header = tx.header;
                        if tx.kind() == SETTINGS && tx.flags() & ACK == 0 {
                            let payload = io.link.settings.borrow_mut().pop_front().unwrap();
                            if io.link.settings.borrow().is_empty() {
                                // Wake a close waiting for the final SETTINGS to
                                // enter the output buffer. poll_shutdown flushes it.
                                io.link.ready.notify_one();
                            }
                            header[..3].copy_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
                            io.pending.extend_from_slice(&header);
                            io.pending.extend_from_slice(&payload);
                            io.replaced = tx.remaining != 0;
                        } else {
                            io.pending.extend_from_slice(&header);
                        }
                    }
                    return Poll::Ready(Ok(n));
                }
            }
        }
        let written = ready!(Pin::new(&mut io.inner).poll_write(cx, &data[..n]))?;
        io.link
            .bytes_sent
            .set(io.link.bytes_sent.get() + written as u64);
        tx.observe(&data[..written], &io.link, false);
        Poll::Ready(Ok(written))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.poll_pending(cx))?;
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.as_mut().poll_flush(cx))?;
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn records_only_complete_final_frames_for_live_uploads() {
        let link = Link::new(false);
        let ends = ResponseEnds::default();
        let mut input = Cursor::new(false);
        input.uploads = Some(ends.clone());
        let first = ends.track(1);
        let second = ends.track(3);
        input.observe(&[0, 0, 1, DATA, END_STREAM, 0, 0, 0, 1], &link, true);
        assert!(!first.received());
        input.observe(
            &[42, 0, 0, 0, HEADERS, END_HEADERS, 0, 0, 0, 3],
            &link,
            true,
        );
        assert!(first.received());
        assert!(!second.received());
        drop((first, second));
        input.observe(&[0, 0, 0, DATA, END_STREAM, 0, 0, 0, 3], &link, true);
        assert!(ends.streams.borrow().is_empty());
    }

    #[test]
    fn observes_fragmented_control_frames_without_scanning_data_payloads() {
        let link = Link::new(true);
        let mut input = Cursor::new(true);
        let frames = [
            &b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"[..],
            &[0, 0, 6, SETTINGS, 0, 0, 0, 0, 0, 0, 55, 0, 0, 0, 12],
            &[0, 0, 0, SETTINGS, ACK, 0, 0, 0, 0],
            &[0, 0, 0, HEADERS, END_HEADERS, 0, 0, 0, 3],
            &[
                0, 0, 9, DATA, 0, 0, 0, 0, 3, 0, 0, 0, SETTINGS, ACK, 0, 0, 0, 0,
            ],
            &[0, 0, 4, WINDOW_UPDATE, 0, 0, 0, 0, 0, 0, 0, 0, 10],
            &[0, 0, 8, PING, ACK, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8],
        ]
        .concat();
        for byte in frames.chunks(1) {
            input.observe(byte, &link, true);
        }
        assert_eq!(link.last_stream.get(), 3);
        assert_eq!(link.remote_window.get(), 65545);
        assert_eq!(link.local_window.get(), 65526);
        assert_eq!(
            *link.events.borrow(),
            [
                ("settings", vec![0, 55, 0, 0, 0, 12]),
                ("ack", vec![]),
                ("pong", vec![1, 2, 3, 4, 5, 6, 7, 8]),
            ]
        );
    }

    #[tokio::test]
    async fn closing_finishes_fragmented_goaway_without_dispatching_shutdown_ping() {
        let (sender, mut peer) = tokio::io::duplex(64);
        let link = Link::new(false);
        let mut io = SessionIo::new(sender, link.clone(), false);
        link.next_stream.set(3);
        let frames = [
            0, 0, 8, GOAWAY, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 8, PING, 0, 0, 0, 0, 0,
            1, 2, 3, 4, 5, 6, 7, 8,
        ];
        io.rx.observe(&frames[..12], &link, true);
        peer.write_all(&frames[12..]).await.unwrap();
        peer.shutdown().await.unwrap();
        io.drain_goaway().await;
        assert_eq!(
            *link.events.borrow(),
            [("goaway", vec![0, 0, 0, 1, 0, 0, 0, 0])]
        );
    }

    #[tokio::test]
    async fn closing_server_reads_in_flight_upload_past_goaway() {
        let (sender, mut peer) = tokio::io::duplex(4096);
        let link = Link::new(true);
        link.received_goaway.set(true);
        let mut io = SessionIo::new(sender, link, true);
        let upload = async {
            peer.write_all(&vec![0x61; 139837]).await.unwrap();
            peer.shutdown().await.unwrap();
        };
        let drain = async {
            io.drain_uploads().await;
            drop(io);
        };
        tokio::join!(drain, upload);
    }

    #[tokio::test]
    async fn only_extends_non_ack_settings_and_preserves_header_blocks_under_pressure() {
        let (sender, mut peer) = tokio::io::duplex(3);
        let link = Link::new(true);
        let mut io = SessionIo::new(sender, link.clone(), true);
        link.settings
            .borrow_mut()
            .push_back(vec![0, 55, 0, 0, 0, 12]);
        let mut output = Vec::new();
        let (_, result) = tokio::join!(
            async {
                for b in [
                    0, 0, 0, SETTINGS, 0, 0, 0, 0, 0, 0, 0, 0, SETTINGS, ACK, 0, 0, 0, 0, 0, 0, 1,
                    HEADERS, 0, 0, 0, 0, 1, 42,
                ] {
                    io.write_u8(b).await.unwrap();
                }
                link.send_frame(PING, 0, b"abcdefgh");
                io.write_all(&[0, 0, 1, CONTINUATION, END_HEADERS, 0, 0, 0, 1, 1])
                    .await
                    .unwrap();
                io.shutdown().await.unwrap();
            },
            peer.read_to_end(&mut output)
        );
        result.unwrap();
        assert_eq!(
            output,
            [
                &[0, 0, 6, SETTINGS, 0, 0, 0, 0, 0, 0, 55, 0, 0, 0, 12][..],
                &[0, 0, 0, SETTINGS, ACK, 0, 0, 0, 0],
                &[0, 0, 1, HEADERS, 0, 0, 0, 0, 1, 42],
                &[0, 0, 1, CONTINUATION, END_HEADERS, 0, 0, 0, 1, 1],
                &[0, 0, 8, PING, 0, 0, 0, 0, 0],
                b"abcdefgh",
            ]
            .concat()
        );
    }
}
