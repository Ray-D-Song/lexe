// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use lexe_timers::IdleTimeout;
use std::{
    collections::VecDeque,
    future::poll_fn,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
};

use bytes::Bytes;
use http::{
    header::{HeaderName, HeaderValue},
    HeaderMap, Request, Uri,
};
use lexe_async_hooks::{NativeAsyncResource, NativeAsyncScope};
use lexe_buffer::Buffer;
use lexe_context::CtxExtension;
use lexe_events::{Emitter, EventEmitter, EventList};
use lexe_utils::{bytes::ObjectBytes, ctx::next_tick};
use rquickjs::{
    class::{Trace, Tracer},
    prelude::{Opt, Rest, This},
    Array, Class, Ctx, Exception, Function, IntoJs, JsLifetime, Null, Object, Result, Undefined,
    Value,
};
use tokio::sync::{mpsc, oneshot, Notify};

const HIGH_WATER_MARK: usize = if cfg!(windows) { 16 * 1024 } else { 64 * 1024 };

// Keep JS callbacks on their isolate. Only completion signals cross the
// transport boundary. A reset settles anything still pending after close.
#[derive(Default)]
struct WriteCallbacks<'js> {
    writes: VecDeque<Function<'js>>,
    end: Option<Function<'js>>,
}

#[derive(Default)]
pub struct PendingWrites {
    session: Option<Arc<AtomicUsize>>,
    bytes: AtomicUsize,
    failed: AtomicBool,
    empty: Notify,
}

impl PendingWrites {
    pub async fn wait_empty(&self) {
        loop {
            // Subscribe before checking: the network thread may finish between
            // the check and the await. Both finish and drain can be waiting.
            let changed = self.empty.notified();
            if self.bytes.load(Ordering::Acquire) == 0 {
                return;
            }
            changed.await;
        }
    }
}

// h2 can keep a DATA frame pending after accepting it. Account for it until
// the last slice is sent or discarded, including resets and connection errors.
pub struct WriteChunk {
    bytes: Vec<u8>,
    pending: Arc<PendingWrites>,
    submitted: bool,
    callbacks: Vec<oneshot::Sender<()>>,
}

impl WriteChunk {
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    fn into_bytes(mut self) -> Bytes {
        self.submitted = true;
        Bytes::from_owner(self)
    }

    pub async fn send(
        self,
        stream: &mut h2::SendStream<Bytes>,
        end: bool,
    ) -> std::result::Result<(), h2::Reason> {
        let pending = self.pending.clone();
        // Hold the owner until the result is known. A failed capacity wait
        // can release the last DATA slice on a different thread.
        let bytes = self.into_bytes();
        let result = send_h2_bytes(stream, &bytes, end).await;
        if result.is_err() {
            pending.failed.store(true, Ordering::Release);
        }
        result
    }
}

impl AsRef<[u8]> for WriteChunk {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for WriteChunk {
    fn drop(&mut self) {
        if !self.submitted {
            // The writer went away with messages still in its channel.
            self.pending.failed.store(true, Ordering::Release);
        } else if !self.pending.failed.load(Ordering::Acquire) {
            for done in self.callbacks.drain(..) {
                let _ = done.send(());
            }
        }
        let size = self.bytes.len();
        if let Some(total) = &self.pending.session {
            total.fetch_sub(size, Ordering::AcqRel);
        }
        if self.pending.bytes.fetch_sub(size, Ordering::AcqRel) == size {
            self.pending.empty.notify_waiters();
        }
    }
}

pub enum ClientStreamMsg {
    Data(WriteChunk),
    End(Option<WriteChunk>),
    Trailers(HeaderMap),
    Reset(u32),
}

pub type PushStreamHandle = (
    mpsc::UnboundedSender<ServerStreamMsg>,
    oneshot::Receiver<Option<u32>>,
    u32,
);
pub type PushPromiseReplyTx = oneshot::Sender<std::result::Result<PushStreamHandle, String>>;
pub type ClientPushStreamInit<'js> = (Class<'js, Http2Stream<'js>>, Object<'js>);

pub enum ServerStreamMsg {
    Informational(http::Response<()>),
    Head {
        status: u16,
        headers: HeaderMap,
        order: Option<h2::ext::FieldOrder>,
        end_stream: bool,
    },
    Data(WriteChunk),
    End {
        body: Option<WriteChunk>,
        trailers: HeaderMap,
    },
    PushPromise {
        request: Request<()>,
        header_pairs: Vec<(String, String)>,
        reply_tx: PushPromiseReplyTx,
    },
    ResetAfterWrite(Bytes, u32, Arc<PendingWrites>),
    Reset(u32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StreamRole {
    Request,
    Response,
}

#[derive(PartialEq, Eq, Clone, Copy, Default)]
enum TrailerState {
    #[default]
    Disabled,
    Waiting,
    Ready,
    Sent,
}

fn stream_error(ctx: &Ctx<'_>, code: &str, message: &str) -> rquickjs::Error {
    lexe_utils::error::with_code(ctx, Exception::throw_message(ctx, message), code)
}

#[rquickjs::class]
pub struct Http2Stream<'js> {
    pub(crate) idle: IdleTimeout,
    pub(crate) session_idle: IdleTimeout,
    emitter: Class<'js, EventEmitter<'js>>,
    resource: Option<NativeAsyncResource>,
    role: StreamRole,
    method: String,
    path: String,
    scheme: String,
    authority: String,
    pub(crate) headers: Object<'js>,
    server_response_headers: Option<Object<'js>>,
    pub(crate) status_code: u16,
    server_head_sent: bool,
    block_limit: usize,
    data_sent: Option<std::rc::Rc<std::cell::Cell<u64>>>,
    oversized_head: bool,
    user_destroy_error: bool,
    response_announced: bool,
    server_trailers: HeaderMap,
    trailer_state: TrailerState,
    pub(crate) closed: bool,
    pending_close: Option<u32>,
    awaiting_end: bool,
    pub(crate) destroyed: bool,
    rst_code: u32,
    aborted: bool,
    read_blocked: bool,
    progress: Arc<Notify>,
    pending: Arc<PendingWrites>,
    callbacks: Option<Box<WriteCallbacks<'js>>>,
    need_drain: bool,
    writable_ended: bool,
    writable_disabled: bool,
    writable_finished: bool,
    close_after_finish: bool,
    write_tx: Option<mpsc::UnboundedSender<ClientStreamMsg>>,
    server_tx: Option<mpsc::UnboundedSender<ServerStreamMsg>>,
    flush_scheduled: bool,
    corked: usize,
    buffered_write: Option<WriteChunk>,
    server_end: Option<WriteChunk>,
}

unsafe impl<'js> JsLifetime<'js> for Http2Stream<'js> {
    type Changed<'to> = Http2Stream<'to>;
}

impl<'js> Trace<'js> for Http2Stream<'js> {
    fn trace<'a>(&self, t: Tracer<'a, 'js>) {
        self.emitter.trace(t);
        self.headers.trace(t);
        self.server_response_headers.trace(t);
        if let Some(callbacks) = &self.callbacks {
            for cb in &callbacks.writes {
                cb.trace(t);
            }
            callbacks.end.trace(t);
        }
    }
}

impl<'js> Emitter<'js> for Http2Stream<'js> {
    fn get_event_list(&self) -> Arc<std::sync::RwLock<EventList<'js>>> {
        self.emitter.borrow().get_event_list()
    }
}

impl<'js> Http2Stream<'js> {
    pub(crate) fn initialize(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        session: Object<'js>,
        id: Option<u32>,
        signal: Option<Value<'js>>,
    ) -> Result<()> {
        EventEmitter::bind_to(ctx, this, this.borrow().emitter.clone())?;
        let resource = NativeAsyncResource::new(ctx, this.clone().into_inner(), "HTTP2STREAM")?;
        this.borrow_mut().resource = Some(resource);
        let server = this.borrow().role == StreamRole::Response;
        let limits = session
            .as_class::<crate::server::ServerHttp2Session>()
            .and_then(|s| s.borrow().limits.clone())
            .or_else(|| {
                session
                    .as_class::<crate::client::ClientHttp2Session>()
                    .and_then(|s| s.borrow().limits.clone())
            });
        if let Some(limits) = limits {
            let mut stream = this.borrow_mut();
            stream.block_limit = limits.block;
            stream.data_sent = Some(limits.data_sent);
            if let Some(pending) = Arc::get_mut(&mut stream.pending) {
                pending.session = Some(limits.buffered);
            }
        }
        let init: Function = this.get(rquickjs::Symbol::new_global(
            ctx.clone(),
            "lexe.http2.init",
        )?)?;
        let stream_id = if let Some(id) = id {
            id.into_js(ctx)?
        } else {
            Value::new_undefined(ctx.clone())
        };
        init.call::<_, ()>((This(this.clone()), session, stream_id, server, signal))?;
        Self::publish(this, ctx, "created", None, None)?;
        if id.is_some() {
            Self::publish(this, ctx, "start", None, None)?;
        }
        Ok(())
    }

    // The session can multiplex many different request contexts. Scope only
    // the synchronous JS call, never the wait for the next frame.
    pub(crate) fn enter(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
    ) -> Result<Option<NativeAsyncScope<'js>>> {
        let resource = this.borrow().resource;
        resource
            .map(|r| r.enter(ctx, this.clone().into_inner()))
            .transpose()
    }

    pub(crate) fn emit_in_scope(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        event: &str,
        args: Vec<Value<'js>>,
    ) -> Result<()> {
        let _scope = Self::enter(&this, ctx)?;
        Self::emit_str(this, ctx, event, args, false)
    }

    pub(crate) fn handler_failed(this: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        Self::terminate(
            this,
            ctx,
            h2::Reason::INTERNAL_ERROR.into(),
            None,
            true,
            true,
        )
    }

    pub(crate) fn needs_open_notification(&self) -> bool {
        self.pending_close.is_some() || self.has_listener_str("ready")
    }

    pub(crate) fn ready(this: &Class<'js, Self>, ctx: &Ctx<'js>, id: u32) -> Result<()> {
        if this.get::<_, Option<u32>>("id")?.is_none() {
            this.set("id", id)?;
            Self::publish(this, ctx, "start", None, None)?;
        }
        Self::emit_in_scope(this.clone(), ctx, "ready", vec![])?;
        let requested = this.borrow_mut().pending_close.take();
        if let Some(code) = requested {
            Self::end_readable(this, ctx)?;
            return Self::terminate(this, ctx, code, reset_error(ctx, code)?, false, true);
        }
        Ok(())
    }

    fn publish(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        event: &str,
        response: Option<(Object<'js>, u32)>,
        error: Option<Value<'js>>,
    ) -> Result<()> {
        let side = if this.borrow().role == StreamRole::Response {
            "server"
        } else {
            "client"
        };
        lexe_utils::diagnostics::publish(ctx, &format!("http2.{side}.stream.{event}"), |ctx| {
            let msg = Object::new(ctx.clone())?;
            msg.set("stream", this.clone())?;
            if let Some((headers, flags)) = response {
                msg.set("headers", headers)?;
                msg.set("flags", flags)?;
            } else if event == "created" || event == "start" {
                msg.set("headers", this.borrow().headers.clone())?;
            }
            if let Some(error) = error {
                msg.set("error", error)?;
            }
            Ok(msg)
        })
    }

    pub(crate) fn received_headers(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        headers: &Object<'js>,
        flags: u32,
    ) -> Result<()> {
        this.set("endAfterHeaders", flags & 1 != 0)?;
        Self::publish(this, ctx, "finish", Some((headers.clone(), flags)), None)
    }

    pub(crate) fn complete(this: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        // h2 can accept END_STREAM before the last DATA frame releases its
        // write buffer. Keep the normal close behind the writable finish.
        {
            let mut state = this.borrow_mut();
            if state.closed {
                return Ok(());
            }
            // A response EOF only closes the inbound half. In particular a
            // POST source can still be paused on flow control. Pushed streams
            // have no client writer, so they never wait for a local end().
            if (!state.writable_finished && (state.writable_ended || state.write_tx.is_some()))
                || (state.write_tx.is_some()
                    && matches!(
                        state.trailer_state,
                        TrailerState::Waiting | TrailerState::Ready
                    ))
            {
                state.close_after_finish = true;
                return Ok(());
            }
        }
        Self::finish_response(this, ctx, false, 0)
    }

    pub(crate) fn finish_response(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        abort_upload: bool,
        code: u32,
    ) -> Result<()> {
        if this.borrow().closed() {
            return Ok(());
        }
        if this.get::<_, Option<usize>>("readableLength")?.unwrap_or(0) > 0
            && (this.borrow().role == StreamRole::Request || Self::has_request_consumer(this)?)
        {
            // The transport is done but a late reader still owns the queued
            // body. Closing now would make async iteration stop before EOF.
            this.borrow_mut().awaiting_end = true;
            let on_end = Function::new(
                ctx.clone(),
                move |stream: This<Class<'js, Self>>, ctx: Ctx<'js>| {
                    ctx.clone().spawn_exit_simple(async move {
                        Self::terminate(&stream, &ctx, code, reset_error(&ctx, code)?, false, false)
                    });
                },
            )?;
            Self::add_event_listener_str(this.clone(), ctx, "end", on_end, false, true)?;
            if abort_upload {
                // The peer is done with the upload. The response is still
                // readable, even to an iterator created by the abort listener.
                {
                    let mut state = this.borrow_mut();
                    state.write_tx.take();
                    state.aborted = true;
                }
                Self::emit_in_scope(this.clone(), ctx, "aborted", vec![])?;
            }
            return Ok(());
        }
        Self::terminate(
            this,
            ctx,
            code,
            reset_error(ctx, code)?,
            abort_upload,
            false,
        )
    }

    pub(crate) fn reject_headers(this: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        let code = h2::Reason::ENHANCE_YOUR_CALM.into();
        Self::terminate(this, ctx, code, reset_error(ctx, code)?, false, true)
    }

    pub(crate) fn header_error(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        reason: h2::Reason,
    ) -> Result<()> {
        let session: Object = this.get("session")?;
        let id: Value = this.get("id")?;
        let frame_code = u32::from(h2::Reason::FRAME_SIZE_ERROR);
        Self::emit_in_scope(
            this.clone(),
            ctx,
            "frameError",
            vec![1.into_js(ctx)?, frame_code.into_js(ctx)?, id],
        )?;
        let code = reason.into();
        Self::terminate(this, ctx, code, reset_error(ctx, code)?, false, true)?;
        if this.borrow().role == StreamRole::Response {
            let close: Function = session.get("close")?;
            close.call::<_, ()>((This(session),))?;
        }
        Ok(())
    }

    pub(crate) fn out_of_streams(this: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        let err = lexe_utils::error::system_error(
            ctx,
            "No stream ID is available because maximum stream ID has been reached",
        )?;
        err.set("code", "ERR_HTTP2_OUT_OF_STREAMS")?;
        Self::terminate(this, ctx, 0, Some(err.into_value()), false, false)
    }

    pub(crate) fn reject_pending(this: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        let err = lexe_utils::error::system_error(
            ctx,
            "New streams cannot be created after receiving a GOAWAY",
        )?;
        err.set("code", "ERR_HTTP2_GOAWAY_SESSION")?;
        Self::terminate(this, ctx, 0, Some(err.into_value()), false, false)
    }

    pub(crate) fn has_request_consumer(this: &Class<'js, Self>) -> Result<bool> {
        {
            let state = this.borrow();
            if state.role != StreamRole::Response || !state.writable_ended || state.closed {
                return Ok(false);
            }
        }
        // Match drainUnusedRequest. Explicit pause and pull-mode reads retain
        // ownership even between two reads, with no data listener attached.
        Ok(this.get::<_, Option<bool>>("readableFlowing")?.is_some()
            || this
                .get::<_, Option<bool>>("readableDidRead")?
                .unwrap_or(false))
    }

    pub(crate) fn session_error(this: &Class<'js, Self>, ctx: &Ctx<'js>, code: u32) -> Result<()> {
        let err = lexe_utils::error::system_error(
            ctx,
            &format!("Session closed with error code {code}"),
        )?;
        err.set("code", "ERR_HTTP2_SESSION_ERROR")?;
        Self::terminate(this, ctx, code, Some(err.into_value()), false, false)
    }

    pub(crate) fn close_reader(
        this: Class<'js, Self>,
        ctx: Ctx<'js>,
        shutdown: Opt<Value<'js>>,
    ) -> Result<()> {
        if let Some(info) = shutdown.0.as_ref().and_then(|v| v.as_object()) {
            let code = info.get::<_, u32>("code")?;
            let error = info.get::<_, Option<Value>>("error")?;
            if error.is_none()
                && this.borrow().role == StreamRole::Request
                && this.get::<_, bool>("pending")?
            {
                let err =
                    lexe_utils::error::system_error(&ctx, "The pending stream has been canceled")?;
                err.set("code", "ERR_HTTP2_STREAM_CANCEL")?;
                return Self::terminate(&this, &ctx, 0, Some(err.into_value()), false, false);
            }
            if error.is_none() && !this.borrow().closed {
                Self::end_readable(&this, &ctx)?;
            }
            this.borrow_mut().writable_ended = true;
            let send_reset = code == 0 && this.borrow().role == StreamRole::Response;
            Self::terminate(&this, &ctx, code, error, false, send_reset)?;
            this.set("session", rquickjs::Undefined)?;
            return Ok(());
        }
        if this.borrow().read_blocked
            || this.borrow().awaiting_end
            || (this.borrow().close_after_finish && !this.borrow().writable_ended)
        {
            Self::reset_by_peer(&this, &ctx, h2::Reason::CANCEL.into())?;
        }
        Ok(())
    }

    pub(crate) fn discard_request(this: Class<'js, Self>, ctx: Ctx<'js>) -> Result<()> {
        // Drop the receive half only after END_STREAM was queued. h2 sends
        // NO_ERROR behind the response when the remote writer is still open.
        if !this.borrow().closed && this.borrow().server_tx.is_none() {
            Self::push_readable(&this, &ctx, Null.into_js(&ctx)?)?;
            Self::complete(&this, &ctx)?;
        }
        Ok(())
    }

    fn terminate(
        this: &Class<'js, Self>,
        ctx: &Ctx<'js>,
        code: u32,
        error: Option<Value<'js>>,
        aborted: bool,
        reset: bool,
    ) -> Result<()> {
        let notify_abort = {
            let mut state = this.borrow_mut();
            if state.closed {
                return Ok(());
            }
            state.closed = true;
            let notify_abort = aborted && !state.aborted;
            state.aborted |= aborted;
            state.destroyed = code != 0 || state.aborted || error.is_some();
            state.rst_code = code;
            if reset && state.role == StreamRole::Response && code != 8 {
                state.flush_write();
            }
            state.buffered_write.take();
            state.idle.cancel();
            state.read_blocked = false;
            state.progress.notify_waiters();
            if let Some(tx) = state.write_tx.take() {
                if reset {
                    let _ = tx.send(ClientStreamMsg::Reset(code));
                }
            }
            if let Some(tx) = state.server_tx.take() {
                if reset {
                    let _ = if code != 8 && state.pending.bytes.load(Ordering::Acquire) > 0 {
                        tx.send(ServerStreamMsg::ResetAfterWrite(
                            Bytes::new(),
                            code,
                            state.pending.clone(),
                        ))
                    } else {
                        tx.send(ServerStreamMsg::Reset(code))
                    };
                }
            }
            notify_abort
        };
        let release: Function = this.get(rquickjs::Symbol::new_global(
            ctx.clone(),
            "lexe.http2.release",
        )?)?;
        release.call::<_, ()>((This(this.clone()),))?;
        if reset {
            // Run behind the write callback, after the caller has had a
            // chance to install an error listener, before later user ticks.
            let notify = Function::new(ctx.clone(), Self::notify_terminated)?;
            next_tick(
                ctx,
                notify.into_value(),
                (this.clone(), error, notify_abort),
            )
        } else {
            Self::notify_terminated(this.clone(), ctx.clone(), error, notify_abort)
        }
    }

    fn notify_terminated(
        stream: Class<'js, Self>,
        js: Ctx<'js>,
        error: Option<Value<'js>>,
        aborted: bool,
    ) -> Result<()> {
        if aborted {
            Self::emit_in_scope(stream.clone(), &js, "aborted", vec![])?;
        }
        if let Some(error) = &error {
            Self::publish(&stream, &js, "error", None, Some(error.clone()))?;
            if stream.borrow().has_listener_str("error") {
                Self::emit_in_scope(stream.clone(), &js, "error", vec![error.clone()])?;
            } else if stream.borrow().user_destroy_error {
                let err = rquickjs::CaughtError::from_error(&js, js.throw(error.clone()));
                lexe_context::report_callback_error(&js, err);
            }
        }
        // Normal close diagnostics observe a closed, still live stream.
        // A reset already set destroyed before publishing the error.
        Self::publish(&stream, &js, "close", None, None)?;
        stream.borrow_mut().destroyed = true;
        let result = Self::emit_in_scope(stream.clone(), &js, "close", vec![]);
        let callbacks = stream.borrow_mut().callbacks.take();
        if let Some(callbacks) = callbacks {
            let canceled = lexe_utils::error::system_error(&js, "write ECANCELED")?;
            canceled.set("code", "ECANCELED")?;
            canceled.set("syscall", "write")?;
            let canceled = canceled.into_value();
            for cb in callbacks.writes {
                cb.defer((canceled.clone(),))?;
            }
            if let Some(cb) = callbacks.end {
                cb.defer((error.unwrap_or(canceled),))?;
            }
        }
        let resource = stream.borrow_mut().resource.take();
        if let Some(resource) = resource {
            resource.destroy(&js);
        }
        result
    }

    pub(crate) fn reset_by_peer(this: &Class<'js, Self>, ctx: &Ctx<'js>, code: u32) -> Result<()> {
        // A reset aborts only a still-open writable side. A completed
        // request can receive an error on its response without being aborted.
        let aborted = !this.borrow().writable_ended;
        let error = reset_error(ctx, code)?;
        if error.is_none() && this.borrow().role == StreamRole::Request && !this.borrow().closed() {
            Self::end_readable(this, ctx)?;
        }
        Self::terminate(this, ctx, code, error, aborted, false)
    }

    fn high_water_mark(this: &Class<'js, Self>) -> usize {
        this.get::<_, Object>("_writableState")
            .ok()
            .and_then(|state| state.get::<_, usize>("highWaterMark").ok())
            .unwrap_or(HIGH_WATER_MARK)
    }

    fn track_write(this: &Class<'js, Self>, ctx: &Ctx<'js>, size: usize) -> Arc<PendingWrites> {
        let pending = this.borrow().pending.clone();
        if let Some(total) = &pending.session {
            total.fetch_add(size, Ordering::AcqRel);
        }
        let queued = pending.bytes.fetch_add(size, Ordering::AcqRel) + size;
        if queued >= Self::high_water_mark(this) && !this.borrow().need_drain {
            this.borrow_mut().need_drain = true;
            let stream = this.clone();
            let context = ctx.clone();
            let state = pending.clone();
            ctx.spawn_exit_simple(async move {
                // Releasing a DATA frame can wake both sides of an in-memory
                // transport. Give readable callbacks a turn before drain.
                loop {
                    state.wait_empty().await;
                    // Destroying a session discards queued DATA and detaches
                    // stream.session before this drain task can resume.
                    if stream.borrow().closed {
                        break;
                    }
                    let session: Object = stream.get("session")?;
                    let transport = if let Some(s) =
                        session.as_class::<crate::server::ServerHttp2Session>()
                    {
                        s.borrow().activity.clone()
                    } else if let Some(s) = session.as_class::<crate::client::ClientHttp2Session>()
                    {
                        s.borrow().activity.clone()
                    } else {
                        Default::default()
                    };
                    transport.flushed().await;
                    if state.bytes.load(Ordering::Acquire) == 0 {
                        break;
                    }
                }
                let emit = {
                    let mut s = stream.borrow_mut();
                    s.need_drain = false;
                    !s.destroyed
                        && !s.closed
                        && !s.writable_ended
                        && !state.failed.load(Ordering::Acquire)
                };
                if emit {
                    Self::emit_in_scope(stream, &context, "drain", vec![])?;
                }
                Ok(())
            });
        }
        pending
    }

    fn enqueue(this: &Class<'js, Self>, ctx: &Ctx<'js>, bytes: Vec<u8>) -> WriteChunk {
        WriteChunk {
            pending: Self::track_write(this, ctx, bytes.len()),
            bytes,
            submitted: false,
            callbacks: Vec::new(),
        }
    }

    fn flush_write(&mut self) -> bool {
        let Some(data) = self.buffered_write.take() else {
            return true;
        };
        if self.role == StreamRole::Response {
            self.server_tx
                .as_ref()
                .is_some_and(|tx| tx.send(ServerStreamMsg::Data(data)).is_ok())
        } else {
            self.write_tx
                .as_ref()
                .is_some_and(|tx| tx.send(ClientStreamMsg::Data(data)).is_ok())
        }
    }

    pub(crate) fn wait_for_trailers(&mut self) {
        self.trailer_state = TrailerState::Waiting;
    }

    async fn wait_while(this: &Class<'js, Self>, pending: impl Fn(&Self) -> bool) {
        let progress = this.borrow().progress.clone();
        loop {
            let changed = progress.notified();
            {
                let state = this.borrow();
                if state.closed || state.destroyed || !pending(&state) {
                    return;
                }
            }
            changed.await;
        }
    }

    // A response can reach EOF in the same turn that end(data) queues
    // the last upload frames. The session still owns the writable
    // completion until its finish task runs or the stream is reset.
    pub(crate) async fn wait_for_finish(this: &Class<'js, Self>) {
        Self::wait_while(this, |state| !state.writable_finished).await;
    }

    pub(crate) async fn wait_for_delivery(this: &Class<'js, Self>) {
        Self::wait_while(this, |state| state.awaiting_end || state.close_after_finish).await;
    }

    pub(crate) fn finish(this: &Class<'js, Self>, ctx: &Ctx<'js>) {
        if this.borrow().writable_ended {
            return;
        }
        this.borrow_mut().writable_ended = true;
        let stream = this.clone();
        let context = ctx.clone();
        ctx.spawn_exit_simple(async move {
            let state = stream.borrow().pending.clone();
            state.wait_empty().await;
            if !state.failed.load(Ordering::Acquire) && !stream.borrow().destroyed {
                let callbacks = {
                    let mut state = stream.borrow_mut();
                    state.writable_finished = true;
                    state.progress.notify_waiters();
                    state.callbacks.take()
                };
                if let Some(callbacks) = callbacks {
                    let _scope = Self::enter(&stream, &context)?;
                    for cb in callbacks.writes.into_iter().chain(callbacks.end) {
                        cb.call::<_, ()>(())?;
                    }
                }
                Self::emit_in_scope(stream.clone(), &context, "finish", vec![])?;
                if !stream.borrow().closed && stream.borrow().trailer_state == TrailerState::Waiting
                {
                    stream.borrow_mut().trailer_state = TrailerState::Ready;
                    if stream.borrow().has_listener_str("wantTrailers") {
                        Self::emit_in_scope(stream, &context, "wantTrailers", vec![])?;
                    } else {
                        let empty = Object::new(context.clone())?;
                        Self::send_trailers(This(stream), context, empty.into_value())?;
                    }
                } else if stream.borrow().close_after_finish {
                    return Self::complete(&stream, &context);
                }
            }
            Ok(())
        });
    }

    fn end_readable(stream: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        Http2Stream::push_readable(stream, ctx, Null.into_js(ctx)?)?;
        // Empty requests and HEAD responses need a read checkpoint even if
        // nobody installed a data listener. Buffered bytes stay with Duplex.
        if stream.get::<_, Option<usize>>("readableLength")? == Some(0) {
            let _scope = Http2Stream::enter(stream, ctx)?;
            stream
                .get::<_, Function>("read")?
                .call::<_, ()>((This(stream.clone()), 0))?;
        }
        while ctx.execute_pending_job() {}
        Ok(())
    }

    fn push_readable(this: &Class<'js, Self>, ctx: &Ctx<'js>, value: Value<'js>) -> Result<bool> {
        let _scope = Self::enter(this, ctx)?;
        if let Some(push) = this.get::<_, Option<Function>>("push")? {
            return push.call((This(this.clone()), value));
        }
        // An embedder without node:stream has no JS readable queue.
        if value.is_null() {
            Self::emit_str(this.clone(), ctx, "end", vec![], false)?;
        } else {
            Self::emit_str(this.clone(), ctx, "data", vec![value], false)?;
        }
        Ok(true)
    }

    pub(crate) fn activity(&self) {
        self.idle.touch();
        self.session_idle.touch();
    }

    pub fn new_server_stream(
        ctx: &Ctx<'js>,
        method: String,
        path: String,
        scheme: String,
        authority: String,
        headers: Object<'js>,
        server_tx: mpsc::UnboundedSender<ServerStreamMsg>,
    ) -> Result<Class<'js, Self>> {
        let instance = Class::instance(
            ctx.clone(),
            Self {
                idle: IdleTimeout::default(),
                session_idle: IdleTimeout::default(),
                emitter: Class::instance(ctx.clone(), EventEmitter::new())?,
                resource: None,
                role: StreamRole::Response,
                method,
                path,
                scheme,
                authority,
                headers,
                server_response_headers: None,
                status_code: 200,
                server_head_sent: false,
                block_limit: 65536,
                data_sent: None,
                oversized_head: false,
                user_destroy_error: false,
                response_announced: false,
                server_trailers: HeaderMap::new(),
                trailer_state: TrailerState::Disabled,
                closed: false,
                pending_close: None,
                awaiting_end: false,
                destroyed: false,
                rst_code: 0,
                aborted: false,
                read_blocked: false,
                progress: Arc::default(),
                pending: Arc::default(),
                callbacks: None,
                need_drain: false,
                writable_disabled: false,
                writable_ended: false,
                writable_finished: false,
                close_after_finish: false,
                flush_scheduled: false,
                corked: 0,
                buffered_write: None,
                server_end: None,
                write_tx: None,
                server_tx: Some(server_tx),
            },
        )?;
        Ok(instance)
    }

    pub fn new_client_request(
        ctx: &Ctx<'js>,
        method: String,
        path: String,
        scheme: String,
        authority: String,
        write_tx: mpsc::UnboundedSender<ClientStreamMsg>,
    ) -> Result<Class<'js, Self>> {
        let instance = Class::instance(
            ctx.clone(),
            Self {
                idle: IdleTimeout::default(),
                session_idle: IdleTimeout::default(),
                emitter: Class::instance(ctx.clone(), EventEmitter::new())?,
                resource: None,
                role: StreamRole::Request,
                method,
                path,
                scheme,
                authority,
                headers: Object::new(ctx.clone())?,
                server_response_headers: None,
                status_code: 200,
                server_head_sent: false,
                block_limit: 65536,
                data_sent: None,
                oversized_head: false,
                user_destroy_error: false,
                response_announced: false,
                server_trailers: HeaderMap::new(),
                trailer_state: TrailerState::Disabled,
                closed: false,
                pending_close: None,
                awaiting_end: false,
                destroyed: false,
                rst_code: 0,
                aborted: false,
                read_blocked: false,
                progress: Arc::default(),
                pending: Arc::default(),
                callbacks: None,
                need_drain: false,
                writable_disabled: false,
                writable_ended: false,
                writable_finished: false,
                close_after_finish: false,
                flush_scheduled: false,
                corked: 0,
                buffered_write: None,
                server_end: None,
                write_tx: Some(write_tx),
                server_tx: None,
            },
        )?;
        Ok(instance)
    }

    pub fn new_client_push_stream(
        ctx: &Ctx<'js>,
        method: String,
        path: String,
        scheme: String,
        authority: String,
        header_map: &HeaderMap,
    ) -> Result<ClientPushStreamInit<'js>> {
        let headers = headers_to_js_object_no_status(ctx, header_map)?;
        let _ = headers.set(":method", method.as_str());
        let _ = headers.set(":path", path.as_str());
        let _ = headers.set(":scheme", scheme.as_str());
        let _ = headers.set(":authority", authority.as_str());
        let instance = Class::instance(
            ctx.clone(),
            Self {
                idle: IdleTimeout::default(),
                session_idle: IdleTimeout::default(),
                emitter: Class::instance(ctx.clone(), EventEmitter::new())?,
                resource: None,
                role: StreamRole::Request,
                method,
                path,
                scheme,
                authority,
                headers: headers.clone(),
                server_response_headers: None,
                status_code: 200,
                server_head_sent: false,
                block_limit: 65536,
                data_sent: None,
                oversized_head: false,
                user_destroy_error: false,
                response_announced: false,
                server_trailers: HeaderMap::new(),
                trailer_state: TrailerState::Disabled,
                closed: false,
                pending_close: None,
                awaiting_end: false,
                destroyed: false,
                rst_code: 0,
                aborted: false,
                read_blocked: false,
                progress: Arc::default(),
                pending: Arc::default(),
                callbacks: None,
                need_drain: false,
                writable_disabled: false,
                writable_ended: false,
                writable_finished: false,
                close_after_finish: false,
                flush_scheduled: false,
                corked: 0,
                buffered_write: None,
                server_end: None,
                write_tx: None,
                server_tx: None,
            },
        )?;
        Ok((instance, headers))
    }

    fn collect_server_headers(&self) -> Result<HeaderMap> {
        let Some(target) = &self.server_response_headers else {
            return Ok(HeaderMap::new());
        };
        let never = crate::headers::sensitivity(target)?;
        let mut out = HeaderMap::new();
        for entry in target.props::<String, Value>() {
            let (key, val) = entry?;
            if key.starts_with(':') {
                continue;
            }
            let Ok(name) = HeaderName::from_bytes(key.as_bytes()) else {
                continue;
            };
            let mut add = |text: String| {
                if let Some(value) = crate::headers::wire_value(name.as_str(), &text, &never) {
                    out.append(name.clone(), value);
                }
            };
            if let Some(arr) = val.as_array() {
                for item in arr.iter::<String>() {
                    add(item?);
                }
            } else if let Some(text) = val.as_string() {
                add(text.to_string()?);
            }
        }
        Ok(out)
    }

    fn announce_headers(this: &Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        let mut state = this.borrow_mut();
        if !state.server_head_sent || state.response_announced {
            return Ok(());
        }
        state.response_announced = true;
        if state.oversized_head {
            drop(state);
            return Self::header_error(this, ctx, h2::Reason::FRAME_SIZE_ERROR);
        }
        let headers = state.server_response_headers.clone();
        let status = state.status_code;
        drop(state);
        let headers = match headers {
            Some(h) => h,
            None => Object::new(ctx.clone())?,
        };
        headers.set(":status", status)?;
        this.set("sentHeaders", headers.clone())?;
        if lexe_utils::diagnostics::has_subscribers(ctx, "http2.server.stream.finish") {
            Self::publish(this, ctx, "finish", Some((headers, 5)), None)?;
        }
        Ok(())
    }

    fn send_server_head(&mut self, end_stream: bool, send_date: bool) -> Result<()> {
        if self.server_head_sent {
            return Ok(());
        }
        if self.server_response_headers.is_none() {
            self.server_response_headers = Some(Object::new(self.headers.ctx().clone())?);
        }
        if let Some(headers) = &self.server_response_headers {
            if send_date && !headers.contains_key("date")? {
                headers.set(
                    "date",
                    httpdate::fmt_http_date(std::time::SystemTime::now()),
                )?;
            }
        }
        let headers = self.collect_server_headers()?;
        let order = self
            .server_response_headers
            .as_ref()
            .map(crate::headers::field_order)
            .transpose()?
            .flatten();
        self.server_head_sent = true;
        if crate::headers::block_bound(headers.len() + 1, crate::headers::list_bytes(&headers) + 10)
            > self.block_limit
        {
            self.oversized_head = true;
            return Ok(());
        }
        if let Some(ref tx) = self.server_tx {
            let _ = tx.send(ServerStreamMsg::Head {
                status: self.status_code,
                headers,
                order,
                end_stream,
            });
        }
        if end_stream {
            self.server_tx = None;
        }
        Ok(())
    }
}

fn field_map<'js>(ctx: &Ctx<'js>, headers: &Object<'js>, info: bool) -> Result<HeaderMap> {
    let mut fields = HeaderMap::new();
    for entry in headers.props::<String, Value>() {
        let (name, value) = entry?;
        if info && name == ":status" {
            continue;
        }
        if name.starts_with(':') {
            return Err(lexe_utils::error::with_code(
                ctx,
                Exception::throw_type(
                    ctx,
                    &format!(r#""{name}" is an invalid pseudoheader or is used incorrectly"#),
                ),
                "ERR_HTTP2_INVALID_PSEUDOHEADER",
            ));
        }
        let key = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| stream_error(ctx, "ERR_INVALID_HTTP_TOKEN", "Invalid header name"))?;
        let mut append = |value| -> Result<()> {
            let text = value_to_string(ctx, value)?;
            let value = HeaderValue::from_str(&text)
                .map_err(|_| stream_error(ctx, "ERR_INVALID_CHAR", "Invalid header value"))?;
            fields.append(key.clone(), value);
            Ok(())
        };
        if let Some(arr) = value.as_array() {
            for item in arr.iter::<Value>() {
                append(item?)?;
            }
        } else if !value.is_undefined() {
            append(value)?;
        }
    }
    Ok(fields)
}

pub fn headers_to_js_object<'js>(
    ctx: &Ctx<'js>,
    status: u16,
    map: &HeaderMap,
) -> Result<Object<'js>> {
    let obj = headers_to_js_object_no_status(ctx, map)?;
    obj.set(":status", status)?;
    Ok(obj)
}

pub fn headers_to_js_object_no_status<'js>(ctx: &Ctx<'js>, map: &HeaderMap) -> Result<Object<'js>> {
    crate::headers::decode(ctx, map, false, Vec::new(), None).map(|(obj, _)| obj)
}

pub async fn send_h2_bytes(
    stream: &mut h2::SendStream<Bytes>,
    bytes: &Bytes,
    end_stream: bool,
) -> std::result::Result<(), h2::Reason> {
    let mut offset = 0;
    let reason = loop {
        let start = offset;
        let remaining = bytes.len() - offset;
        if remaining != 0 {
            stream.reserve_capacity(remaining);
            match poll_fn(|cx| stream.poll_capacity(cx)).await {
                Some(Ok(0)) => continue,
                Some(Ok(cap)) => offset += cap.min(remaining),
                Some(Err(e)) => break e.reason(),
                None => break None,
            }
        }
        let chunk = bytes.slice(start..offset);
        let last = offset == bytes.len();
        if let Err(e) = stream.send_data(chunk, end_stream && last) {
            break e.reason();
        }
        if last {
            return Ok(());
        }
    };
    // poll_capacity can just return None on reset. Query the stream once
    // without waiting for another frame on a failed transport.
    use std::task::Poll;
    let reset = poll_fn(|cx| Poll::Ready(stream.poll_reset(cx))).await;
    Err(match reset {
        Poll::Ready(Ok(code)) => code,
        _ => reason.unwrap_or(h2::Reason::CANCEL),
    })
}

fn reset_error<'js>(ctx: &Ctx<'js>, code: u32) -> Result<Option<Value<'js>>> {
    if code == 0 || code == u32::from(h2::Reason::CANCEL) {
        return Ok(None);
    }
    let message = format!(
        "Stream closed with error code NGHTTP2_{:?}",
        h2::Reason::from(code)
    );
    let err = lexe_utils::error::system_error(ctx, &message)?;
    err.set("code", "ERR_HTTP2_STREAM_ERROR")?;
    Ok(Some(err.into_value()))
}

pub fn emit_stream_error_and_close<'js>(
    ctx: &Ctx<'js>,
    stream: &Class<'js, Http2Stream<'js>>,
    message: &str,
    emit_aborted: bool,
) -> Result<()> {
    if stream.borrow().closed {
        return Ok(());
    }
    let err = lexe_utils::error::system_error(ctx, message)?;
    err.set("code", "ERR_HTTP2_STREAM_ERROR")?;
    Http2Stream::terminate(stream, ctx, 2, Some(err.into_value()), emit_aborted, false)
}

pub(super) struct ClientResponse<'a> {
    pub parts: &'a http::response::Parts,
    pub shutdown: &'a mut tokio::sync::watch::Receiver<bool>,
    pub end: Option<crate::wire::ResponseEnd>,
}

pub(super) async fn pump_h2_recv_stream<'js>(
    ctx: &Ctx<'js>,
    stream: &Class<'js, Http2Stream<'js>>,
    body: &mut h2::RecvStream,
    mut client: Option<ClientResponse<'_>>,
) -> Result<(u64, bool)> {
    let mut reset_after_end = None;
    let mut bytes_read = 0u64;
    let reader = stream.borrow().progress.clone();
    loop {
        if stream.borrow().destroyed || stream.borrow().closed {
            return Ok((bytes_read, false));
        }
        let data = tokio::select! {
            data = body.data() => data,
            _ = reader.notified(), if client.is_none() => continue,
        };
        // A DATA frame can become ready in the same turn as local close.
        if stream.borrow().closed {
            return Ok((bytes_read, false));
        }
        let Some(chunk_res) = data else { break };
        match chunk_res {
            Ok(chunk) => {
                stream.borrow().activity();
                bytes_read += chunk.len() as u64;
                if !chunk.is_empty() {
                    let data = Buffer(chunk.to_vec()).into_js(ctx)?;
                    let ready = Http2Stream::push_readable(stream, ctx, data)?;
                    stream.borrow_mut().read_blocked = !ready;
                    // Iterators and data listeners may consume, pause or cancel
                    // synchronously. Never borrow the JS object across await.
                    while ctx.execute_pending_job() {}
                    while stream.borrow().read_blocked && !stream.borrow().closed {
                        // A paused reader cannot reach EOF by itself. Release it
                        // on transport teardown just like explicit destroy().
                        if let Some(response) = &mut client {
                            let shutdown = &mut response.shutdown;
                            if *shutdown.borrow() {
                                Http2Stream::close_reader(stream.clone(), ctx.clone(), Opt(None))?;
                                return Ok((bytes_read, false));
                            }
                            tokio::select! {
                                _ = reader.notified() => {},
                                _ = shutdown.changed() => {},
                            }
                        } else {
                            reader.notified().await;
                        }
                    }
                    if stream.borrow().closed {
                        return Ok((bytes_read, false));
                    }
                    let _ = body.flow_control().release_capacity(chunk.len());
                }
            },
            Err(e) => {
                // A reset after a complete response stops only the upload.
                // h2 can report the reset in place of EOF. Never infer EOF
                // from a cancellation alone when DATA may still be missing.
                let after_end = e.is_remote()
                    && e.is_reset()
                    && client
                        .as_ref()
                        .and_then(|c| c.end.as_ref())
                        .is_some_and(|end| end.received());
                if let Some(response) = client
                    .as_ref()
                    .filter(|_| after_end || e.reason() == Some(h2::Reason::NO_ERROR))
                {
                    let parts = response.parts;
                    // A reset that arrived before END_STREAM bypasses h2's
                    // final length check. Never acknowledge a short response.
                    let expected = parts
                        .headers
                        .get(http::header::CONTENT_LENGTH)
                        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
                    if stream.borrow().method != "HEAD"
                        && !matches!(parts.status.as_u16(), 204 | 304)
                        && expected.is_some_and(|length| length != bytes_read)
                    {
                        Http2Stream::reset_by_peer(stream, ctx, h2::Reason::PROTOCOL_ERROR.into())?;
                        return Ok((bytes_read, false));
                    }
                    if after_end {
                        reset_after_end = e.reason().filter(|r| *r != h2::Reason::NO_ERROR);
                    }
                    break;
                }
                if let Some(reason) = e.reason() {
                    Http2Stream::reset_by_peer(stream, ctx, reason.into())?;
                } else {
                    emit_stream_error_and_close(ctx, stream, &e.to_string(), client.is_none())?;
                }
                return Ok((bytes_read, false));
            },
        }
    }

    if !stream.borrow().destroyed && !stream.borrow().closed {
        stream.borrow().activity();
        if let Ok(Some(trailers)) = body.trailers().await {
            let strict = crate::headers::strict(&stream.get::<_, Object>("session")?)?;
            let (trailer_obj, raw) =
                crate::headers::decode(ctx, &trailers, strict, Vec::new(), None)?;
            Http2Stream::emit_in_scope(
                stream.clone(),
                ctx,
                "trailers",
                vec![trailer_obj.into_value(), 5.into_js(ctx)?, raw.into_js(ctx)?],
            )?;
        }
        Http2Stream::end_readable(stream, ctx)?;
    }
    if let Some(reason) = reset_after_end {
        let aborted = !stream.borrow().writable_ended;
        Http2Stream::finish_response(stream, ctx, aborted, reason.into())?;
        return Ok((bytes_read, false));
    }
    Ok((bytes_read, true))
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> Http2Stream<'js> {
    #[qjs(get, enumerable)]
    fn method(&self) -> String {
        self.method.clone()
    }

    #[qjs(get, enumerable)]
    fn url(&self) -> String {
        self.path.clone()
    }

    #[qjs(get, enumerable)]
    fn scheme(&self) -> String {
        self.scheme.clone()
    }

    #[qjs(get, enumerable)]
    fn authority(&self) -> String {
        self.authority.clone()
    }

    #[qjs(get, enumerable)]
    fn headers(&self) -> Object<'js> {
        self.headers.clone()
    }

    #[qjs(get, enumerable)]
    fn http_version(&self) -> &'static str {
        "2.0"
    }

    #[qjs(get, enumerable)]
    fn closed(&self) -> bool {
        self.closed || self.awaiting_end || self.pending_close.is_some()
    }

    #[qjs(get, enumerable)]
    fn destroyed(&self) -> bool {
        self.destroyed
    }

    #[qjs(set, rename = "destroyed")]
    fn set_destroyed(&mut self, destroyed: bool) {
        self.destroyed = destroyed;
    }

    #[qjs(get, enumerable)]
    fn aborted(&self) -> bool {
        self.aborted
    }

    #[qjs(get, enumerable)]
    fn rst_code(&self) -> u32 {
        self.rst_code
    }

    #[qjs(get, enumerable)]
    fn push_allowed(&self) -> bool {
        self.role == StreamRole::Response
            && !self.closed
            && !self.destroyed
            && self.server_tx.is_some()
    }

    #[qjs(get, rename = "statusCode")]
    fn status_code_get(&self) -> u16 {
        self.status_code
    }

    #[qjs(set, rename = "statusCode")]
    fn status_code_set(&mut self, code: u16) {
        self.status_code = code;
    }

    #[qjs(rename = "_read")]
    fn read(&mut self) {
        if std::mem::take(&mut self.read_blocked) {
            self.progress.notify_waiters();
        }
    }

    pub fn set_timeout(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        msecs: Opt<Value<'js>>,
        cb: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let idle = this.borrow().idle.clone();
        if !this.borrow().closed() {
            let pending = this.borrow().pending.clone();
            let progress = crate::timeout::progress(this.borrow().data_sent.clone(), move || {
                pending.bytes.load(Ordering::Acquire) > 0
            });
            crate::timeout::set(&idle, progress, &ctx, this.0.clone(), msecs.0, cb.0)?;
        }
        Ok(this.0)
    }

    #[qjs(get, enumerable)]
    pub fn headers_sent(&self) -> bool {
        self.server_head_sent || self.role == StreamRole::Request
    }

    pub fn additional_headers(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        headers: Object<'js>,
    ) -> Result<()> {
        if this.borrow().closed {
            return Err(stream_error(
                &ctx,
                "ERR_HTTP2_INVALID_STREAM",
                "The stream has been destroyed",
            ));
        }
        if this.borrow().headers_sent() {
            return Err(stream_error(
                &ctx,
                "ERR_HTTP2_HEADERS_AFTER_RESPOND",
                "Cannot specify additional headers after response initiated",
            ));
        }
        let status = headers
            .get::<_, Option<rquickjs::Coerced<i32>>>(":status")?
            .map_or(100, |v| v.0);
        if status == 101 {
            return Err(stream_error(
                &ctx,
                "ERR_HTTP2_STATUS_101",
                "HTTP status code 101 (Switching Protocols) is forbidden in HTTP/2",
            ));
        }
        if !(100..200).contains(&status) {
            return Err(lexe_utils::error::with_code(
                &ctx,
                Exception::throw_range(
                    &ctx,
                    &format!("Invalid informational status code: {status}"),
                ),
                "ERR_HTTP2_INVALID_INFO_STATUS",
            ));
        }
        let mut response = http::Response::new(());
        *response.status_mut() = http::StatusCode::from_u16(status as u16).unwrap();
        *response.headers_mut() = field_map(&ctx, &headers, true)?;
        let list = match this.get::<_, Option<Array>>("sentInfoHeaders")? {
            Some(list) => list,
            None => {
                let list = Array::new(ctx.clone())?;
                this.set("sentInfoHeaders", list.clone())?;
                list
            },
        };
        let snapshot = headers_to_js_object(&ctx, status as u16, response.headers())?;
        list.set(list.len(), snapshot)?;
        if let Some(tx) = &this.borrow().server_tx {
            let _ = tx.send(ServerStreamMsg::Informational(response));
        }
        Ok(())
    }

    pub fn respond(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        headers: Opt<Value<'js>>,
        options: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        this.borrow().activity();
        if this.borrow().role != StreamRole::Response {
            return Err(Exception::throw_type(
                &ctx,
                "respond is only valid on a server HTTP/2 stream",
            ));
        }
        if this.borrow().closed {
            return Err(stream_error(
                &ctx,
                "ERR_HTTP2_INVALID_STREAM",
                "The stream has been destroyed",
            ));
        }
        if this.borrow().headers_sent() {
            return Err(stream_error(
                &ctx,
                "ERR_HTTP2_HEADERS_SENT",
                "Response has already been initiated",
            ));
        }
        let option = |name: &str, default| -> Result<bool> {
            let Some(opts) = options.0.as_ref().and_then(Value::as_object) else {
                return Ok(default);
            };
            Ok(opts.get::<_, Option<bool>>(name)?.unwrap_or(default))
        };
        let wait = option("waitForTrailers", false)?;
        let end_stream = option("endStream", false)?;
        let send_date = option("sendDate", true)?;

        let mut stream = this.borrow_mut();
        let resp_headers = Object::new(ctx.clone())?;
        resp_headers.set_prototype(None)?;
        if let Some(hdrs) = headers.0 {
            if let Some(obj) = hdrs.as_object() {
                if let Ok(Some(status)) = obj.get::<_, Option<i32>>(":status") {
                    stream.status_code = status as u16;
                }
            }
            apply_header_value(&ctx, &resp_headers, hdrs)?;
        }
        let end_stream =
            end_stream || matches!(stream.status_code, 204 | 205 | 304) || stream.method == "HEAD";
        if wait && !end_stream {
            stream.wait_for_trailers();
        }
        stream.server_response_headers = Some(resp_headers);
        stream.send_server_head(end_stream, send_date)?;
        drop(stream);
        Self::announce_headers(&this, &ctx)?;
        if end_stream {
            Self::finish(&this, &ctx);
        }
        Ok(this.0)
    }

    #[qjs(get, enumerable)]
    fn writable_high_water_mark(&self) -> usize {
        HIGH_WATER_MARK
    }

    #[qjs(get, enumerable)]
    fn writable_length(&self) -> usize {
        self.pending.bytes.load(Ordering::Acquire)
    }

    #[qjs(get, enumerable)]
    fn writable_need_drain(&self) -> bool {
        self.need_drain
    }

    #[qjs(get, enumerable)]
    pub(crate) fn writable_ended(&self) -> bool {
        self.writable_ended
    }

    #[qjs(get, enumerable)]
    fn writable_finished(&self) -> bool {
        self.writable_finished
    }

    #[qjs(get, enumerable)]
    fn writable(&self) -> bool {
        !self.closed() && !self.destroyed && !self.writable_ended && !self.writable_disabled
    }

    #[qjs(set, rename = "writable")]
    fn set_writable(&mut self, writable: bool) {
        self.writable_disabled = !writable;
    }

    #[qjs(get, enumerable)]
    fn writable_corked(&self) -> usize {
        self.corked
    }

    pub fn cork(&mut self) {
        if self.corked == 0 {
            self.flush_write();
        }
        self.corked += 1;
    }

    pub fn uncork(&mut self) {
        if self.corked != 0 {
            self.corked -= 1;
            if self.corked == 0 {
                self.flush_write();
            }
        }
    }

    pub fn write(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        chunk: Value<'js>,
        encoding_or_cb: Opt<Value<'js>>,
        cb: Opt<Function<'js>>,
    ) -> Result<bool> {
        this.borrow().activity();
        let encoding = encoding_or_cb.0.as_ref().filter(|v| v.is_string());
        let callback = cb.0.or_else(|| {
            encoding_or_cb
                .0
                .as_ref()
                .and_then(Value::as_function)
                .cloned()
        });
        if !this.borrow().writable() {
            if this.borrow().writable_ended {
                let err = lexe_utils::error::system_error(&ctx, "write after end")?;
                err.set("code", "ERR_STREAM_WRITE_AFTER_END")?;
                let err = err.into_value();
                if let Some(cb) = callback {
                    next_tick(&ctx, cb.into_value(), (err.clone(),))?;
                }
                // Preserve the response queued by end(), but replace its
                // END_STREAM with an error reset after the last DATA frame.
                let (tx, data) = {
                    let mut state = this.borrow_mut();
                    (state.server_tx.take(), state.server_end.take())
                };
                if let Some(tx) = tx {
                    let _ = tx.send(ServerStreamMsg::ResetAfterWrite(
                        data.map(WriteChunk::into_bytes).unwrap_or_default(),
                        h2::Reason::INTERNAL_ERROR.into(),
                        this.borrow().pending.clone(),
                    ));
                }
                Self::terminate(
                    &this,
                    &ctx,
                    h2::Reason::INTERNAL_ERROR.into(),
                    Some(err),
                    false,
                    true,
                )?;
            }
            return Ok(false);
        }
        let bytes = value_to_bytes(&ctx, chunk, encoding)?;
        if !bytes.is_empty() {
            // Coalesce writes from one JS turn. An immediate end() can
            // attach END_STREAM to the last non-empty DATA frame.
            const FRAME_SIZE: usize = 16 * 1024;
            // Keep the write that crosses the backpressure boundary separate.
            let crosses_limit = !this.borrow().need_drain
                && this.borrow().pending.bytes.load(Ordering::Acquire) + bytes.len()
                    >= Self::high_water_mark(&this);
            let flush = this.borrow().corked == 0 && (bytes.len() >= FRAME_SIZE || crosses_limit);
            if flush && !this.borrow_mut().flush_write() {
                return Ok(false);
            }
            let buffered = this.borrow_mut().buffered_write.take();
            let mut data = if let Some(mut queued) = buffered {
                Self::track_write(&this, &ctx, bytes.len());
                queued.bytes.extend_from_slice(&bytes);
                queued
            } else {
                Self::enqueue(&this, &ctx, bytes)
            };
            if let Some(cb) = callback {
                let (done, result) = oneshot::channel();
                data.callbacks.push(done);
                this.borrow_mut()
                    .callbacks
                    .get_or_insert_default()
                    .writes
                    .push_back(cb);
                let target = this.0.clone();
                let context = ctx.clone();
                ctx.spawn_exit_simple(async move {
                    if result.await.is_ok() {
                        let cb = {
                            let mut state = target.borrow_mut();
                            if state.closed {
                                return Ok(());
                            }
                            state.callbacks.as_mut().and_then(|c| c.writes.pop_front())
                        };
                        if let Some(cb) = cb {
                            let _scope = Self::enter(&target, &context)?;
                            cb.call::<_, ()>(())?;
                        }
                    }
                    Ok(())
                });
            }
            let mut stream = this.borrow_mut();
            if stream.role == StreamRole::Response {
                stream.send_server_head(false, true)?;
            }
            let full = data.len() >= FRAME_SIZE;
            stream.buffered_write = Some(data);
            if full && stream.corked == 0 && !stream.flush_write() {
                return Ok(false);
            }
            if stream.corked == 0 && !stream.flush_scheduled {
                stream.flush_scheduled = true;
                let stream = this.0.clone();
                ctx.spawn_exit_simple(async move {
                    let mut state = stream.borrow_mut();
                    state.flush_scheduled = false;
                    if state.corked == 0 {
                        state.flush_write();
                    }
                    Ok(())
                });
            }
            drop(stream);
            Self::announce_headers(&this, &ctx)?;
        } else if let Some(cb) = callback {
            cb.defer(())?;
        }
        Ok(!this.borrow().need_drain)
    }

    pub fn write_head(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        status: Value<'js>,
        headers: Opt<Value<'js>>,
        send_date: Opt<bool>,
    ) -> Result<()> {
        if this.borrow().role != StreamRole::Response {
            return Err(Exception::throw_type(
                &ctx,
                "writeHead on non-response stream",
            ));
        }
        let mut stream = this.borrow_mut();
        let code = status.as_int().unwrap_or(stream.status_code as i32) as u16;
        stream.status_code = code;
        let resp_headers = Object::new(ctx.clone())?;
        resp_headers.set_prototype(None)?;
        if let Some(extra) = headers.0 {
            apply_header_value(&ctx, &resp_headers, extra)?;
        }
        stream.server_response_headers = Some(resp_headers);
        let end = stream.method == "HEAD" || matches!(stream.status_code, 204 | 205 | 304);
        stream.send_server_head(end, send_date.0.unwrap_or(true))?;
        drop(stream);
        if end {
            Self::finish(&this, &ctx);
        }
        Self::announce_headers(&this, &ctx)
    }

    pub fn add_trailers(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        headers: Value<'js>,
    ) -> Result<()> {
        if this.borrow().role != StreamRole::Response {
            return Ok(());
        }
        if let Some(obj) = headers.as_object() {
            let fields = field_map(&ctx, obj, false)?;
            this.borrow_mut().server_trailers.extend(fields);
        }
        Ok(())
    }

    pub fn send_trailers(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        headers: Value<'js>,
    ) -> Result<()> {
        if this.borrow().closed {
            return Err(stream_error(
                &ctx,
                "ERR_HTTP2_INVALID_STREAM",
                "The stream has been destroyed",
            ));
        }
        match this.borrow().trailer_state {
            TrailerState::Sent => {
                return Err(stream_error(
                    &ctx,
                    "ERR_HTTP2_TRAILERS_ALREADY_SENT",
                    "Trailing headers have already been sent",
                ))
            },
            TrailerState::Ready => {},
            _ => {
                return Err(stream_error(
                    &ctx,
                    "ERR_HTTP2_TRAILERS_NOT_READY",
                    "Trailing headers are not ready",
                ))
            },
        }
        let obj = headers.as_object().ok_or_else(|| {
            lexe_utils::error::invalid_arg(&ctx, "headers", "object", Some(&headers))
        })?;
        let fields = field_map(&ctx, obj, false)?;
        if crate::headers::block_bound(fields.len(), crate::headers::list_bytes(&fields))
            > this.borrow().block_limit
        {
            return Self::header_error(&this, &ctx, h2::Reason::FRAME_SIZE_ERROR);
        }
        this.set(
            "sentTrailers",
            headers_to_js_object_no_status(&ctx, &fields)?,
        )?;
        let mut state = this.borrow_mut();
        state.trailer_state = TrailerState::Sent;
        if let Some(tx) = state.server_tx.take() {
            let _ = tx.send(ServerStreamMsg::End {
                body: None,
                trailers: fields,
            });
        } else if let Some(tx) = &state.write_tx {
            let _ = tx.send(ClientStreamMsg::Trailers(fields));
        }
        let complete = state.close_after_finish;
        drop(state);
        if complete {
            return Self::complete(&this, &ctx);
        }
        Ok(())
    }

    pub fn end(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        this.borrow().activity();
        let data_val = args
            .0
            .first()
            .filter(|v| !v.is_function() && !v.is_undefined() && !v.is_null());
        let encoding = args.0.get(1).filter(|v| v.is_string());
        let callback = args.0.iter().find_map(Value::as_function).cloned();
        if this.borrow().closed() || this.borrow().writable_ended {
            if let Some(cb) = callback {
                cb.defer(())?;
            }
            return Ok(this.0);
        }
        if let Some(cb) = callback {
            this.borrow_mut().callbacks.get_or_insert_default().end = Some(cb);
        }
        if this.borrow().trailer_state == TrailerState::Waiting {
            // Keep the write side open after the last DATA frame. The finish
            // task waits for queued bytes before publishing wantTrailers.
            if let Some(value) = data_val {
                Self::write(
                    This(this.0.clone()),
                    ctx.clone(),
                    value.clone(),
                    Opt(encoding.cloned()),
                    Opt(None),
                )?;
            }
            Self::finish(&this, &ctx);
            return Ok(this.0);
        }
        this.borrow_mut().corked = 0;
        if data_val.is_some() {
            this.borrow_mut().flush_write();
        }
        let body = data_val
            .map(|v| value_to_bytes(&ctx, v.clone(), encoding))
            .transpose()?
            .filter(|bytes| !bytes.is_empty())
            .map(|bytes| Self::enqueue(&this, &ctx, bytes))
            .or_else(|| this.borrow_mut().buffered_write.take());
        Self::finish(&this, &ctx);

        if this.borrow().role == StreamRole::Response {
            this.borrow_mut().send_server_head(false, true)?;
            Self::announce_headers(&this, &ctx)?;
            // Queue END_STREAM after any PUSH_PROMISE frames submitted in
            // this turn. Once END_STREAM reaches h2 no more pushes are legal.
            this.borrow_mut().server_end = body;
            let stream = this.0.clone();
            ctx.spawn_exit_simple(async move {
                let mut state = stream.borrow_mut();
                let body = state.server_end.take();
                if let Some(tx) = state.server_tx.take() {
                    let trailers = std::mem::take(&mut state.server_trailers);
                    let _ = tx.send(ServerStreamMsg::End { body, trailers });
                }
                Ok(())
            });
        } else if let Some(tx) = this.borrow().write_tx.as_ref() {
            // RST_STREAM is still valid while waiting for response data.
            let _ = tx.send(ClientStreamMsg::End(body));
        }
        Ok(this.0)
    }

    pub fn push_stream(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        headers: Object<'js>,
        options_or_cb: Opt<Value<'js>>,
        cb: Opt<Function<'js>>,
    ) -> Result<()> {
        let callback =
            cb.0.or_else(|| options_or_cb.0.and_then(|v| v.into_function()))
                .ok_or_else(|| {
                    let err = Exception::from_message(
                        ctx.clone(),
                        "The \"callback\" argument must be of type function",
                    )
                    .unwrap();
                    let _ = err.as_object().set("code", "ERR_INVALID_ARG_TYPE");
                    ctx.throw(err.into_value())
                })?;

        let (server_tx, scheme_default, authority_default, invalid) = {
            let borrow = this.borrow();
            (
                borrow.server_tx.clone(),
                borrow.scheme.clone(),
                borrow.authority.clone(),
                borrow.closed || borrow.destroyed || borrow.role != StreamRole::Response,
            )
        };

        if invalid || server_tx.is_none() {
            let err = Exception::from_message(ctx.clone(), "HTTP/2 push stream unavailable")?;
            let _ = err.as_object().set("code", "ERR_HTTP2_PUSH_DISABLED");
            let _ = callback.call::<_, ()>((err.into_value(),));
            return Ok(());
        }
        let server_tx = server_tx.unwrap();

        let mut method = "GET".to_string();
        let mut path = "/".to_string();
        let mut scheme = scheme_default;
        let mut authority = authority_default;
        let mut header_pairs = Vec::new();
        for entry in headers.props::<String, Value>() {
            let (key, val) = entry?;
            let lower = key.to_ascii_lowercase();
            match lower.as_str() {
                ":method" => method = value_to_string(&ctx, val)?,
                ":path" => path = value_to_string(&ctx, val)?,
                ":scheme" => scheme = value_to_string(&ctx, val)?,
                ":authority" => authority = value_to_string(&ctx, val)?,
                _ => {
                    if let Some(arr) = val.as_array() {
                        for item in arr.iter::<Value>() {
                            header_pairs.push((lower.clone(), value_to_string(&ctx, item?)?));
                        }
                    } else if !val.is_undefined() {
                        header_pairs.push((lower, value_to_string(&ctx, val)?));
                    }
                },
            }
        }

        let uri: Uri = format!("{scheme}://{authority}{path}")
            .parse()
            .unwrap_or_else(|_| Uri::from_static("/"));
        let mut req_builder = Request::builder().uri(uri).method(method.as_str());
        let mut header_map = HeaderMap::new();
        for (k, v) in &header_pairs {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                header_map.append(name.clone(), val.clone());
                req_builder = req_builder.header(name, val);
            }
        }
        let Ok(request) = req_builder.body(()) else {
            let err = Exception::from_message(ctx.clone(), "Invalid push promise request headers")?;
            let _ = err.as_object().set("code", "ERR_HTTP2_ERROR");
            let _ = callback.call::<_, ()>((err.into_value(),));
            return Ok(());
        };

        let (reply_tx, reply_rx) = oneshot::channel();
        if server_tx
            .send(ServerStreamMsg::PushPromise {
                request,
                header_pairs: header_pairs.clone(),
                reply_tx,
            })
            .is_err()
        {
            let err = Exception::from_message(ctx.clone(), "HTTP/2 push disabled")?;
            let _ = err.as_object().set("code", "ERR_HTTP2_PUSH_DISABLED");
            let _ = callback.call::<_, ()>((err.into_value(),));
            return Ok(());
        }

        let session_idle = this.borrow().session_idle.clone();
        let session = this.get::<_, Object>("session")?;
        let ctx2 = ctx.clone();
        ctx.spawn_exit_simple(async move {
            match reply_rx.await {
                Ok(Ok((push_tx, done_rx, id))) => {
                    let headers = headers_to_js_object_no_status(&ctx2, &header_map)?;
                    headers.set(":path", path.as_str())?;
                    headers.set(":method", method.as_str())?;
                    headers.set(":scheme", scheme.as_str())?;
                    headers.set(":authority", authority.as_str())?;
                    let push_stream = Http2Stream::new_server_stream(
                        &ctx2, method, path, scheme, authority, headers, push_tx,
                    )?;
                    push_stream.borrow_mut().session_idle = session_idle;
                    Self::initialize(&push_stream, &ctx2, session, Some(id), None)?;
                    let hdr_obj = push_stream.borrow().headers.clone();
                    let _ = callback.call::<_, ()>((
                        Null.into_js(&ctx2)?,
                        push_stream.clone(),
                        hdr_obj,
                    ));
                    let ctx_done = ctx2.clone();
                    let p_stream_done = push_stream;
                    ctx2.spawn_exit_simple(async move {
                        if let Some(code) = done_rx.await.unwrap_or(Some(2)) {
                            Self::reset_by_peer(&p_stream_done, &ctx_done, code)?;
                        } else {
                            Self::complete(&p_stream_done, &ctx_done)?;
                        }
                        Ok(())
                    });
                },
                Ok(Err(msg)) => {
                    let err = Exception::from_message(ctx2.clone(), &msg)?;
                    let _ = err.as_object().set("code", "ERR_HTTP2_PUSH_DISABLED");
                    let _ = callback.call::<_, ()>((err.into_value(),));
                },
                Err(_) => {
                    let err = Exception::from_message(ctx2.clone(), "HTTP/2 push aborted")?;
                    let _ = err.as_object().set("code", "ERR_HTTP2_PUSH_DISABLED");
                    let _ = callback.call::<_, ()>((err.into_value(),));
                },
            }
            Ok(())
        });

        Ok(())
    }

    pub fn close(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        code_or_cb: Opt<Value<'js>>,
        cb: Opt<Function<'js>>,
    ) -> Result<()> {
        let mut code = 0u32;
        let mut callback = cb.0;
        if let Some(first) = code_or_cb.0 {
            if first.is_function() {
                callback = first.into_function();
            } else if let Some(n) = first.as_number() {
                code = n as u32;
            }
        }
        if let Some(cb) = callback {
            if this.borrow().closed {
                cb.defer(())?;
            } else {
                Self::add_event_listener_str(this.0.clone(), &ctx, "close", cb, false, true)?;
            }
        }
        if this.borrow().closed() {
            return Ok(());
        }
        if code == 0
            && this.borrow().role == StreamRole::Request
            && this.borrow().writable_ended
            && this.borrow().writable_length() > 0
        {
            // A NO_ERROR close following end() must not discard the upload.
            let stream = this.0.clone();
            ctx.clone().spawn_exit_simple(async move {
                Self::wait_for_finish(&stream).await;
                if !stream.borrow().closed {
                    Self::end_readable(&stream, &ctx)?;
                    Self::terminate(&stream, &ctx, 0, None, false, true)?;
                }
                Ok(())
            });
            return Ok(());
        }
        if this.borrow().role == StreamRole::Request && this.get::<_, bool>("pending")? {
            // RST_STREAM is not legal on an idle stream. Keep the opener
            // until HEADERS is on the wire, then close the readable side.
            this.borrow_mut().pending_close = Some(code);
            return Ok(());
        }
        // end() schedules END_STREAM after this JS turn. A NO_ERROR reset
        // here would discard queued DATA and the deferred last chunk. The
        // server pump owns normal completion and waits for both directions.
        if code == 0
            && this.borrow().role == StreamRole::Response
            && this.borrow().writable_ended
            && !matches!(
                this.borrow().trailer_state,
                TrailerState::Waiting | TrailerState::Ready
            )
        {
            return Ok(());
        }
        let error = reset_error(&ctx, code)?;
        let aborted = !this.borrow().writable_ended;
        Self::terminate(&this, &ctx, code, error, aborted, true)
    }

    pub fn destroy(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        err: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let error = err.0.filter(|e| !e.is_null() && !e.is_undefined());
        let code = match error.as_ref() {
            None => h2::Reason::NO_ERROR,
            Some(e)
                if e.as_object().is_some_and(|o| {
                    o.get::<_, String>("code").is_ok_and(|s| s == "ABORT_ERR")
                }) =>
            {
                h2::Reason::CANCEL
            },
            Some(_) => h2::Reason::INTERNAL_ERROR,
        };
        if !this.borrow().closed && code == h2::Reason::INTERNAL_ERROR {
            this.borrow_mut().user_destroy_error = true;
        }
        let aborted = !this.borrow().writable_ended;
        Self::terminate(&this, &ctx, code.into(), error, aborted, true)?;
        Ok(this.0)
    }
}

fn apply_header_value<'js>(ctx: &Ctx<'js>, target: &Object<'js>, value: Value<'js>) -> Result<()> {
    if let Some(obj) = value.as_object() {
        crate::headers::copy_sensitivity(obj, target)?;
        for entry in obj.props::<String, Value>() {
            let (key, val) = entry?;
            set_header_field(ctx, target, key, val)?;
        }
    } else if let Some(arr) = value.as_array() {
        for item in arr.iter::<Value>() {
            let item = item?;
            if let Some(pair) = item.as_array() {
                let mut iter = pair.iter::<Value>();
                let name = iter
                    .next()
                    .transpose()?
                    .and_then(|v| v.as_string().map(|s| s.to_string()))
                    .transpose()?
                    .unwrap_or_default();
                let val = iter
                    .next()
                    .transpose()?
                    .unwrap_or(Undefined.into_value(ctx.clone()));
                set_header_field(ctx, target, name, val)?;
            }
        }
    }
    Ok(())
}

fn set_header_field<'js>(
    ctx: &Ctx<'js>,
    target: &Object<'js>,
    name: String,
    value: Value<'js>,
) -> Result<()> {
    if name.eq_ignore_ascii_case(":status") {
        return Ok(());
    }
    if value.is_array() {
        let arr = value.as_array().unwrap();
        let js_arr = Array::new(ctx.clone())?;
        for (i, item) in arr.iter::<Value>().enumerate() {
            js_arr.set(i, value_to_string(ctx, item?)?)?;
        }
        let _ = target.set(name, js_arr);
    } else {
        let _ = target.set(name, value_to_string(ctx, value)?);
    }
    Ok(())
}

fn value_to_string<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<String> {
    if let Some(s) = value.as_string() {
        return s.to_string();
    }
    if let Some(n) = value.as_number() {
        return Ok(n.to_string());
    }
    let s: String = ctx.eval::<Function, _>("String")?.call((value,))?;
    Ok(s)
}

fn value_to_bytes<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
    encoding: Option<&Value<'js>>,
) -> Result<Vec<u8>> {
    if let Some(text) = value.as_string() {
        let label = encoding
            .and_then(Value::as_string)
            .map(|s| s.to_string())
            .transpose()?;
        return lexe_buffer::encode_string(text, label.as_deref());
    }
    ObjectBytes::from(ctx, &value)?.into_bytes(ctx)
}
