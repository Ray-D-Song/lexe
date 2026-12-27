// SPDX-License-Identifier: Apache-2.0

//! Adapt a JS Duplex on the VM thread. Only read on demand and stop writing as
//! soon as write() returns false. No Rust task owns an unbounded byte queue.

use bytes::{Buf, Bytes};
use lexe_buffer::Buffer;
use lexe_utils::{
    bytes::ObjectBytes,
    event_loop::{self, EventLoopRef},
};
use rquickjs::{
    prelude::{OnceFn, Opt, This},
    CatchResultExt, Ctx, Function, Object, Result, Value,
};
use std::{
    cell::{Cell, RefCell},
    io,
    pin::Pin,
    rc::Rc,
    sync::Arc,
    task::{ready, Context, Poll, Waker},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

#[derive(Default)]
struct Signals {
    reader: Option<Waker>,
    writer: Option<Waker>,
    blocked: bool,
    eof: bool,
    error: Option<String>,
}

impl Signals {
    fn check(&self) -> io::Result<()> {
        match &self.error {
            Some(error) => Err(io::Error::other(error.clone())),
            None => Ok(()),
        }
    }
}

pub(crate) struct Listeners<'js> {
    socket: Object<'js>,
    listeners: Vec<(&'static str, Function<'js>)>,
}

impl Listeners<'_> {
    pub fn detach(self) -> Result<()> {
        let off: Function = self.socket.get("removeListener")?;
        for (name, callback) in self.listeners {
            off.call::<_, ()>((This(self.socket.clone()), name, callback))?;
        }
        Ok(())
    }
}

pub(crate) struct DuplexIo<'js> {
    socket: Object<'js>,
    read: Function<'js>,
    write: Function<'js>,
    signals: Rc<RefCell<Signals>>,
    buffered: Bytes,
    ended: bool,
    activity: Activity,
}

/// An in-memory Duplex has no OS handle. Give already queued writes and JS
/// continuations a turn to wake the peer before treating it as idle.
#[derive(Clone, Default)]
pub(crate) struct Activity(Option<Rc<Progress>>);

// A JS Duplex can forward data to any other Duplex in this runtime. Its
// peer can advance without waking this endpoint until a later nextTick.
#[derive(Default, Clone, rquickjs::JsLifetime)]
struct DuplexEpoch(Rc<Cell<u64>>);

#[derive(Default)]
struct Progress {
    epoch: Rc<Cell<u64>>,
    writes: Cell<usize>,
    flushed: tokio::sync::Notify,
}

impl Activity {
    pub fn is_duplex(&self) -> bool {
        self.0.is_some()
    }

    fn touch(&self) {
        if let Some(p) = &self.0 {
            p.epoch.set(p.epoch.get().wrapping_add(1));
        }
    }

    pub async fn flushed(&self) {
        if let Some(p) = &self.0 {
            while p.writes.get() != 0 {
                p.flushed.notified().await;
            }
            tokio::task::yield_now().await;
            // A drain listener may resume a producer in a Promise reaction.
            self.touch();
        }
    }

    pub async fn idle(&self, ctx: &Ctx<'_>, handle: Arc<EventLoopRef>) -> Result<()> {
        loop {
            event_loop::wait_until_io_unref(handle.clone()).await;
            let Some(p) = &self.0 else { return Ok(()) };
            // Wait for a JS checkpoint and give the tasks it wakes a poll.
            // A zero-duration timer can expire while the VM is still busy
            // dispatching another stream, before either peer gets a turn.
            let before = p.epoch.get();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let done = Function::new(
                ctx.clone(),
                OnceFn::new(move || {
                    let _ = tx.send(());
                }),
            )?;
            lexe_utils::ctx::enqueue_host_job(ctx.clone(), done, true)?;
            let _ = rx.await;
            tokio::task::yield_now().await;
            if before == p.epoch.get() && !event_loop::keeps_event_loop_alive(&handle) {
                return Ok(());
            }
        }
    }
}

impl<'js> DuplexIo<'js> {
    pub fn attach(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<(Self, Listeners<'js>)> {
        let Some(socket) = value.as_object().filter(|socket| {
            ["read", "write", "on", "removeListener", "end"]
                .iter()
                .all(|k| socket.get::<_, Function>(*k).is_ok())
        }) else {
            let err: Object = ctx
                .globals()
                .get::<_, rquickjs::function::Constructor>("TypeError")?
                .construct(("The \"socket\" argument must be a Duplex stream",))?;
            err.set("code", "ERR_INVALID_ARG_TYPE")?;
            return Err(ctx.throw(err.into_value()));
        };
        let epoch = match ctx.userdata::<DuplexEpoch>().map(|epoch| epoch.clone()) {
            Some(epoch) => epoch,
            None => {
                let epoch = DuplexEpoch::default();
                ctx.store_userdata(epoch.clone())?;
                epoch
            },
        };
        let signals = Rc::new(RefCell::new(Signals::default()));
        let mut listeners = Vec::new();
        let on: Function = socket.get("on")?;
        for name in ["readable", "drain", "end", "close", "error"] {
            let weak = Rc::downgrade(&signals);
            let callback = Function::new(ctx.clone(), move |arg: Opt<Value<'js>>| {
                let Some(signals) = weak.upgrade() else {
                    return;
                };
                // Reading a JS accessor may synchronously emit another event.
                let error = (name == "error").then(|| {
                    arg.0
                        .and_then(|v| v.as_object()?.get("message").ok())
                        .unwrap_or_else(|| "Duplex stream failed".to_owned())
                });
                let mut s = signals.borrow_mut();
                if error.is_some() {
                    s.error = error;
                }
                if matches!(name, "end" | "close") {
                    s.eof = true;
                }
                if name != "drain" {
                    if let Some(waker) = s.reader.take() {
                        waker.wake();
                    }
                }
                if matches!(name, "drain" | "close" | "error") {
                    s.blocked = false;
                    if let Some(waker) = s.writer.take() {
                        waker.wake();
                    }
                }
            })?;
            on.call::<_, ()>((This(socket.clone()), name, callback.clone()))?;
            listeners.push((name, callback));
        }
        Ok((
            Self {
                socket: socket.clone(),
                // read() without a size coalesces buffered writes. A Duplex
                // may have additional data listeners observing these chunks.
                read: ctx.eval(
                    r#"(function readChunk() {
                    const n = this._readableState?.buffer?.head?.data?.length;
                    return n ? this.read(n) : this.read();
                })"#,
                )?,
                write: socket.get("write")?,
                signals,
                buffered: Bytes::new(),
                ended: false,
                activity: Activity(Some(Rc::new(Progress {
                    epoch: epoch.0,
                    ..Default::default()
                }))),
            },
            Listeners {
                socket: socket.clone(),
                listeners,
            },
        ))
    }

    pub fn activity(&self) -> Activity {
        self.activity.clone()
    }

    fn poll_drain(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut s = self.signals.borrow_mut();
        s.check()?;
        if s.blocked {
            s.writer = Some(cx.waker().clone());
            return Poll::Pending;
        }
        Poll::Ready(Ok(()))
    }
}

impl Drop for DuplexIo<'_> {
    fn drop(&mut self) {
        if let Some(p) = &self.activity.0 {
            p.writes.set(0);
            p.flushed.notify_waiters();
        }
    }
}

impl AsyncRead for DuplexIo<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        if self.buffered.is_empty() {
            self.signals.borrow().check()?;
            self.signals.borrow_mut().reader = Some(cx.waker().clone());
            let ctx = self.socket.ctx();
            let bytes = (|| -> Result<Vec<u8>> {
                let chunk: Value = self.read.call((This(self.socket.clone()),))?;
                if chunk.is_null() || chunk.is_undefined() {
                    return Ok(Vec::new());
                }
                ObjectBytes::from(ctx, &chunk)?.into_bytes(ctx)
            })()
            .catch(ctx)
            .map_err(|e| io::Error::other(e.to_string()))?;
            if bytes.is_empty() {
                let s = self.signals.borrow();
                s.check()?;
                return if s.eof {
                    Poll::Ready(Ok(()))
                } else {
                    Poll::Pending
                };
            }
            self.buffered = Bytes::from(bytes);
        }
        let n = buf.remaining().min(self.buffered.len());
        buf.put_slice(&self.buffered[..n]);
        self.buffered.advance(n);
        self.activity.touch();
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for DuplexIo<'_> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        ready!(self.poll_drain(cx))?;
        let progress = self.activity.0.as_ref().unwrap();
        let weak = Rc::downgrade(progress);
        let complete = Function::new(self.socket.ctx().clone(), move || {
            if let Some(p) = weak.upgrade() {
                p.writes.set(p.writes.get().saturating_sub(1));
                if p.writes.get() == 0 {
                    p.flushed.notify_waiters();
                }
            }
        })
        .catch(self.socket.ctx())
        .map_err(|e| io::Error::other(e.to_string()))?;
        progress.writes.set(progress.writes.get() + 1);
        let ok: bool = self
            .write
            .call((This(self.socket.clone()), Buffer(data.to_vec()), complete))
            .catch(self.socket.ctx())
            .map_err(|e| io::Error::other(e.to_string()))?;
        self.signals.borrow_mut().blocked = !ok;
        self.activity.touch();
        Poll::Ready(Ok(data.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_drain(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.poll_drain(cx))?;
        if !self.ended {
            self.ended = true;
            self.socket
                .get::<_, Function>("end")
                .and_then(|end| end.call::<_, ()>((This(self.socket.clone()),)))
                .catch(self.socket.ctx())
                .map_err(|e| io::Error::other(e.to_string()))?;
        }
        Poll::Ready(Ok(()))
    }
}
