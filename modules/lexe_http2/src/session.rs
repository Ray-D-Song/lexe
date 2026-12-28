// SPDX-License-Identifier: Apache-2.0

use crate::wire::{Link, PeerEnd, SessionIo};
use lexe_buffer::Buffer;
use lexe_timers::IdleTimeout;
use lexe_utils::bytes::ObjectBytes;
use rquickjs::{prelude::This, Ctx, Function, Object, Result, Symbol, Value};
use std::{cell::RefCell, collections::VecDeque, rc::Rc};
use tokio::io::AsyncWrite;

// h2 couples stream and connection credit. Leave room for other streams when
// a slow reader occupies its full stream window. This grants credit only, it
// does not allocate a buffer or enlarge the individual stream windows.
pub(super) const CONNECTION_WINDOW: u32 = 1024 * 1024;

// A decoded header list is charged 32 bytes per field (RFC 7540 $6.5.2).
// Sending is bounded by the uncompressed HPACK literal encoding instead.
#[derive(Clone)]
pub(crate) struct Limits {
    pub pairs: usize,
    pub header_bytes: usize,
    pub block: usize,
    pub memory: usize,
    pub reserved: usize,
    pub data_sent: Rc<std::cell::Cell<u64>>,
    pub buffered: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Limits {
    fn read(
        options: Option<&Object<'_>>,
        initial: &[u8],
        server: bool,
        link: &Link,
    ) -> Result<Self> {
        let option = |key: &str, default: usize| -> Result<usize> {
            Ok(options
                .map(|o| o.get::<_, Option<u32>>(key))
                .transpose()?
                .flatten()
                .map_or(default, |n| n as usize))
        };
        Ok(Self {
            pairs: option("maxHeaderListPairs", 128)?.max(if server { 4 } else { 1 }),
            header_bytes: pairs(initial)
                .find(|(id, _)| *id == 6)
                .map_or(0xff_ffff, |(_, n)| n.min(0xff_ffff) as usize),
            block: option("maxSendHeaderBlockLength", 65536)?,
            memory: option("maxSessionMemory", 10)?
                .max(1)
                .saturating_mul(1_000_000),
            reserved: option("maxReservedRemoteStreams", 200)?,
            buffered: Default::default(),
            data_sent: link.data_sent.clone(),
        })
    }

    pub fn accepts(&self, map: &http::HeaderMap, pseudo_count: usize, pseudo_bytes: usize) -> bool {
        let count = map.len() + pseudo_count;
        if count > self.pairs {
            return false;
        }
        let size = crate::headers::list_bytes(map) + pseudo_bytes + count * 32;
        size <= self.header_bytes
            && size
                <= self
                    .memory
                    .saturating_sub(self.buffered.load(std::sync::atomic::Ordering::Acquire))
    }
}

pub(super) struct PendingAccept {
    initial: bytes::Bytes,
    link: Rc<Link>,
}

impl PendingAccept {
    pub(super) fn rejection(&self) -> Option<Buffer> {
        self.link.reject_before_handoff(&self.initial).map(Buffer)
    }
}

pub(crate) struct Control<'js> {
    pub limits: Limits,
    pub padding: h2::ext::Padding,
    link: Rc<Link>,
    notify: Function<'js>,
    initial: bytes::Bytes,
    updates: Rc<RefCell<VecDeque<Vec<u8>>>>,
    window: u32,
    applied_target: Option<u32>,
    server: bool,
    idle: IdleTimeout,
    start: Option<f64>,
    invalid_frames: usize,
}

fn pairs(bytes: &[u8]) -> impl Iterator<Item = (u16, u32)> + '_ {
    bytes.chunks_exact(6).map(|entry| {
        (
            u16::from_be_bytes(entry[..2].try_into().unwrap()),
            u32::from_be_bytes(entry[2..].try_into().unwrap()),
        )
    })
}

impl<'js> Control<'js> {
    pub fn new(
        ctx: &Ctx<'js>,
        session: &Object<'js>,
        options: Option<&Object<'js>>,
        server: bool,
        idle: IdleTimeout,
    ) -> Result<Self> {
        let init: Function = session.get(Symbol::new_global(ctx.clone(), "lexe.http2.session")?)?;
        let link = Link::new(server);
        let updates = Rc::new(RefCell::new(VecDeque::new()));
        let target = link.clone();
        let queue = updates.clone();
        let send = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, kind: String, data: Value<'js>| -> Result<()> {
                if kind == "nextStreamID" {
                    if let Some(n) = data.as_number() {
                        let id = n as u32;
                        if id % 2 == 1 && id <= 0x7fff_ffff && id > target.next_stream.get() {
                            target.next_stream.set(id);
                        }
                    }
                    return Ok(());
                }
                if kind == "window" {
                    if let Some(n) = data
                        .as_number()
                        .filter(|n| (0.0..=2147483647.0).contains(n))
                    {
                        target.window_pending.set(true);
                        target.target_window.set(Some(n as u32));
                        target.ready.notify_one();
                    }
                    return Ok(());
                }
                let bytes = ObjectBytes::from(&ctx, &data)?.into_bytes(&ctx)?;
                if kind == "ping" && bytes.len() == 8 {
                    target.send_frame(crate::wire::PING, 0, &bytes);
                } else if kind == "goaway" && (8..=16_384).contains(&bytes.len()) {
                    target.goaway.replace(Some(bytes));
                    target.ready.notify_one();
                } else if kind == "origin" && bytes.len() <= 16_384 {
                    target.send_frame(crate::wire::ORIGIN, 0, &bytes);
                } else if kind == "altsvc" && (6..=16_388).contains(&bytes.len()) {
                    let id = u32::from_be_bytes(bytes[..4].try_into().unwrap()) & 0x7fff_ffff;
                    target.send_frame(crate::wire::ALTSVC, id, &bytes[4..]);
                } else if kind == "settings" {
                    queue.borrow_mut().push_back(bytes);
                    target.ready.notify_one();
                }
                Ok(())
            },
        )?;
        let state = link.clone();
        let snapshot = Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
            let out = Object::new(ctx)?;
            let effective = i64::from(state.target_window.get().unwrap_or(65535));
            let mut window = state.local_window.get();
            // An increase is immediately available to the receiver, before
            // h2 flushes WINDOW_UPDATE. Existing credit cannot be retracted.
            if state.window_pending.get() {
                window = window.max(effective);
            }
            out.set("effectiveLocalWindowSize", effective)?;
            out.set("effectiveRecvDataLength", (effective - window).max(0))?;
            out.set("nextStreamID", state.next_stream.get())?;
            out.set("bytesWritten", state.bytes_sent.get())?;
            out.set("bytesRead", state.bytes_received.get())?;
            out.set("localWindowSize", window)?;
            out.set("lastProcStreamID", state.last_stream.get())?;
            out.set("remoteWindowSize", state.remote_window.get())?;
            out.set(
                "outboundQueueSize",
                state.frame_count.get() + state.settings.borrow().len(),
            )?;
            // h2 does not expose the sizes of its HPACK dynamic tables.
            out.set("deflateDynamicTableSize", 0)?;
            out.set("inflateDynamicTableSize", 0)?;
            Ok(out)
        })?;
        let result: Object = init.call((
            This(session.clone()),
            options.cloned(),
            server,
            send,
            snapshot,
        ))?;
        let initial = ObjectBytes::from(ctx, &result.get("initial")?)?.into_bytes(ctx)?;
        let window = pairs(&initial)
            .find(|(id, _)| *id == 4)
            .map_or(65535, |(_, value)| value);
        Ok(Self {
            padding: match options
                .map(|o| o.get::<_, Option<u32>>("paddingStrategy"))
                .transpose()?
                .flatten()
            {
                Some(1) => h2::ext::Padding::Aligned,
                Some(2) => h2::ext::Padding::Max,
                _ => h2::ext::Padding::None,
            },
            limits: Limits::read(options, &initial, server, &link)?,
            link,
            notify: result.get("notify")?,
            initial: initial.into(),
            updates,
            window,
            server,
            idle,
            invalid_frames: options
                .map(|o| o.get::<_, Option<u32>>("maxSessionInvalidFrames"))
                .transpose()?
                .flatten()
                .unwrap_or(1000) as usize,
            start: lexe_utils::perf::has_observers(
                lexe_utils::perf::rt_key_for_ctx(ctx),
                lexe_utils::perf::PerfEntryKind::Http2,
            )
            .then(lexe_utils::time::monotonic_elapsed_ms),
            applied_target: None,
        })
    }

    pub fn ids(&self) -> Rc<std::cell::Cell<u32>> {
        self.link.next_stream.clone()
    }

    pub fn client_builder(&self, cap: u32) -> h2::client::Builder {
        let mut builder = h2::client::Builder::new();
        builder.initial_max_send_streams(cap as usize);
        builder.max_local_error_reset_streams(Some(self.invalid_frames.saturating_add(1)));
        for (id, value) in pairs(&self.initial) {
            match id {
                1 => builder.header_table_size(value),
                2 => builder.enable_push(value != 0),
                3 => builder.max_concurrent_streams(value),
                4 => builder.initial_window_size(value),
                5 => builder.max_frame_size(value),
                // Enforce a small advertised limit on the decoded stream,
                // retaining a bounded HPACK decoder to keep the connection
                // usable after an oversized request.
                6 => builder.max_header_list_size(value.clamp(16384, 0xff_ffff)),
                _ => continue,
            };
        }
        builder
    }

    pub fn server_builder(&self) -> h2::server::Builder {
        let mut builder = h2::server::Builder::new();
        builder.max_local_error_reset_streams(Some(self.invalid_frames.saturating_add(1)));
        for (id, value) in pairs(&self.initial) {
            match id {
                3 => builder.max_concurrent_streams(value),
                4 => builder.initial_window_size(value),
                5 => builder.max_frame_size(value),
                // Enforce a small advertised limit on the decoded stream,
                // retaining a bounded HPACK decoder to keep the connection
                // usable after an oversized request.
                6 => builder.max_header_list_size(value.clamp(16384, 0xff_ffff)),
                8 if value != 0 => builder.enable_connect_protocol(),
                _ => continue,
            };
        }
        builder
    }

    pub fn wrap<T: AsyncWrite + Unpin>(&self, io: T) -> SessionIo<T> {
        // A client handshake can still be buffered when the first explicit
        // update is submitted. Include even the empty initial frame so each
        // payload maps to the correct non-ACK SETTINGS on the wire.
        self.link
            .settings
            .borrow_mut()
            .push_back(self.initial.to_vec());
        SessionIo::new(io, self.link.clone(), self.server)
    }

    pub fn report(&self, ctx: &Ctx<'js>) -> Result<()> {
        let Some(start) = self.start else {
            return Ok(());
        };
        let elapsed = (lexe_utils::time::monotonic_elapsed_ms() - start).max(0.0);
        lexe_utils::perf::emit_node_entry(
            ctx,
            lexe_utils::perf::PerfEntryKind::Http2,
            "Http2Session",
            start,
            elapsed,
            |ctx| {
                let detail = Object::new(ctx.clone())?;
                detail.set("type", if self.server { "server" } else { "client" })?;
                detail.set("framesReceived", self.link.frames_received.get())?;
                detail.set("framesSent", self.link.frames_sent.get())?;
                detail.set("bytesRead", self.link.bytes_received.get())?;
                detail.set("bytesWritten", self.link.bytes_sent.get())?;
                Ok(detail.into_value())
            },
        );
        Ok(())
    }

    pub(super) fn pending_accept(&self) -> PendingAccept {
        PendingAccept {
            initial: self.initial.clone(),
            link: self.link.clone(),
        }
    }

    pub fn connected(&self) -> Result<()> {
        self.notify.call(("connected",))
    }

    pub fn watch_peer_end(&self) {
        self.link.peer_end.set(PeerEnd::Watching);
    }

    pub fn peer_end_pending(&self) -> bool {
        self.link.peer_end.get() == PeerEnd::Pending
    }

    pub fn resume_peer_end(&self) {
        self.link.peer_end.set(PeerEnd::PassThrough);
    }

    pub async fn ready(&self) {
        self.link.ready.notified().await;
    }

    pub fn goaway(&self) -> Option<(u32, h2::Reason, bytes::Bytes)> {
        let bytes = self.link.goaway.take()?;
        let id = u32::from_be_bytes(bytes[..4].try_into().unwrap());
        let code = u32::from_be_bytes(bytes[4..8].try_into().unwrap());
        Some((id, code.into(), bytes::Bytes::from(bytes).slice(8..)))
    }

    pub fn target_change(&mut self) -> Option<u32> {
        let target = self.link.target_window.get();
        if target == self.applied_target {
            return None;
        }
        self.link.window_pending.set(false);
        self.applied_target = target;
        target
    }

    // Finish writing the queued SETTINGS before going away. Waiting for
    // ACKs here would let an unresponsive peer keep an idle session alive.
    pub fn settings_queued(&self) -> bool {
        !self.updates.borrow().is_empty() || !self.link.settings.borrow().is_empty()
    }

    pub fn deliver(&mut self) -> Result<()> {
        loop {
            let event = self.link.events.borrow_mut().pop_front();
            let Some((name, payload)) = event else { break };
            self.idle.touch();
            self.notify.call::<_, ()>((name, Buffer(payload)))?;
        }
        Ok(())
    }

    /// Mirror each JS SETTINGS frame in h2 so receive windows are applied
    /// on the corresponding ACK, including updates queued before handshake.
    pub fn submit(&mut self, mut submit: impl FnMut(u32)) {
        for payload in self.updates.borrow_mut().drain(..) {
            if let Some((_, size)) = pairs(&payload).find(|(id, _)| *id == 4) {
                self.window = size;
            }
            submit(self.window);
            self.link.settings.borrow_mut().push_back(payload);
        }
    }
}
