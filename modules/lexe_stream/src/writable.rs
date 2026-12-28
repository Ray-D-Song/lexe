// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, RwLock,
};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use lexe_context::CtxExtension;
use lexe_events::{EmitError, Emitter, EventEmitter, EventList};
use lexe_utils::{
    bytes::ObjectBytes,
    event_loop::{self, EventLoopRef},
    result::ResultExt,
};
use rquickjs::{
    class::{Trace, Tracer},
    prelude::{Func, Opt, This},
    Class, Ctx, Error, Exception, Function, IntoJs, JsLifetime, Result, Value,
};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt, BufWriter},
    sync::{
        broadcast::{self, Sender},
        mpsc::{self, UnboundedReceiver, UnboundedSender},
        oneshot::{self, Receiver},
    },
};

use super::{impl_stream_events, set_destroyed_and_error, SteamEvents};

pub type WriteHalf = Box<dyn AsyncWrite + Send + Unpin>;

// Transfer the original close policy with the writer. In particular a
// dropped TCP writer must not implicitly send FIN ahead of a pending reset.
struct TransferredWriter<T> {
    inner: Option<T>,
    release: fn(T),
}

impl<T> Drop for TransferredWriter<T> {
    fn drop(&mut self) {
        if let Some(writer) = self.inner.take() {
            (self.release)(writer);
        }
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for TransferredWriter<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(self.inner.as_mut().unwrap()).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(self.inner.as_mut().unwrap()).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(self.inner.as_mut().unwrap()).poll_shutdown(cx)
    }
}

pub const DEFAULT_HIGH_WATER_MARK: usize = if cfg!(windows) { 16 * 1024 } else { 64 * 1024 };

pub struct WritableStreamInner<'js> {
    pub write_resource: Option<lexe_async_hooks::NativeAsyncResource>,
    emitter: EventEmitter<'js>,
    command_tx: UnboundedSender<WriteCommand<'js>>,
    command_rx: Option<UnboundedReceiver<WriteCommand<'js>>>,
    is_finished: bool,
    finish_emitted: bool,
    pending_bytes: usize,
    need_drain: bool,
    is_closed: bool,
    #[allow(dead_code)]
    errored: bool,
    emit_close: bool,
    is_destroyed: bool,
    destroy_tx: Sender<Option<Value<'js>>>,
}

impl<'js> Trace<'js> for WritableStreamInner<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        self.emitter.trace(tracer);
    }
}

impl<'js> WritableStreamInner<'js> {
    pub fn new(emitter: EventEmitter<'js>, emit_close: bool) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();

        let (destroy_tx, _) = broadcast::channel::<Option<Value<'js>>>(1);

        Self {
            write_resource: None,
            command_tx: tx,
            command_rx: Some(rx),
            emitter,
            is_finished: false,
            finish_emitted: false,
            pending_bytes: 0,
            need_drain: false,
            is_closed: false,
            is_destroyed: false,
            destroy_tx,
            emit_close,
            errored: false,
        }
    }

    /// Whether the writable side has stopped accepting writes.
    #[inline]
    pub fn write_queue_size(&self) -> usize {
        self.pending_bytes
    }

    pub fn is_finished(&self) -> bool {
        self.is_finished
    }

    /// Whether the writable side has been destroyed.
    #[inline]
    pub fn is_destroyed(&self) -> bool {
        self.is_destroyed
    }

    /// Whether the writable side has closed.
    #[inline]
    pub fn is_closed(&self) -> bool {
        self.is_closed
    }

    // Return the callback to the caller if there is no longer a writer to
    // notify it. JS callbacks must run outside the native handle borrow.
    pub fn queue_end(&mut self, callback: Option<Function<'js>>) -> Option<Function<'js>> {
        if self.is_finished {
            return callback;
        }
        self.is_finished = true;
        match self.command_tx.send(WriteCommand::End(callback)) {
            Err(mpsc::error::SendError(WriteCommand::End(callback))) => callback,
            _ => None,
        }
    }
}

pub enum WriteCommand<'js> {
    End(Option<Function<'js>>),
    Write(Vec<u8>, Option<Function<'js>>, bool),
    Flush,
    FlushBarrier(oneshot::Sender<()>),
    Handoff(oneshot::Sender<WriteHalf>),
}

#[rquickjs::class]
#[derive(rquickjs::class::Trace)]
pub struct DefaultWritableStream<'js> {
    inner: WritableStreamInner<'js>,
}

unsafe impl<'js> JsLifetime<'js> for DefaultWritableStream<'js> {
    type Changed<'to> = DefaultWritableStream<'to>;
}

impl<'js> DefaultWritableStream<'js> {
    fn with_emitter(ctx: Ctx<'js>, emitter: EventEmitter<'js>) -> Result<Class<'js, Self>> {
        Class::instance(
            ctx,
            Self {
                inner: WritableStreamInner::new(emitter, true),
            },
        )
    }

    pub fn new(ctx: Ctx<'js>) -> Result<Class<'js, Self>> {
        Self::with_emitter(ctx, EventEmitter::new())
    }
}

impl_stream_events!(DefaultWritableStream);
impl<'js> Emitter<'js> for DefaultWritableStream<'js> {
    fn get_event_list(&self) -> Arc<RwLock<EventList<'js>>> {
        self.inner.emitter.get_event_list()
    }
}

impl<'js> WritableStream<'js> for DefaultWritableStream<'js> {
    fn inner_mut(&mut self) -> &mut WritableStreamInner<'js> {
        &mut self.inner
    }

    fn inner(&self) -> &WritableStreamInner<'js> {
        &self.inner
    }
}

pub trait WritableStream<'js>
where
    Self: Emitter<'js> + SteamEvents<'js>,
{
    fn inner_mut(&mut self) -> &mut WritableStreamInner<'js>;

    fn inner(&self) -> &WritableStreamInner<'js>;

    fn shutdown_complete(&self, error: &std::io::Error) -> bool {
        // macOS/BSD can report ENOTCONN after the peer has already closed.
        error.kind() == std::io::ErrorKind::NotConnected
    }

    fn add_writable_stream_prototype(ctx: &Ctx<'js>) -> Result<()> {
        let proto = Class::<Self>::prototype(ctx)?
            .or_throw_msg(ctx, &["Prototype for ", Self::NAME, " not found"].concat())?;

        proto.set("write", Func::from(Self::js_write))?;

        proto.set("end", Func::from(Self::js_end))?;

        proto.set("destroy", Func::from(Self::destroy))?;

        let state_fn = Function::new(ctx.clone(), Self::get_writable_flags)?;
        let install: Function = ctx.eval(
            r#"(function (proto, stateFn) {
  Object.defineProperties(proto, {
    writable: { get() { const s = stateFn.call(this); return !s[0] && !s[1]; }, enumerable: true, configurable: true },
    writableEnded: { get() { return stateFn.call(this)[0]; }, enumerable: true, configurable: true },
    writableFinished: { get() { return stateFn.call(this)[6]; }, enumerable: true, configurable: true },
    writableLength: { get() { return stateFn.call(this)[3]; }, enumerable: true, configurable: true },
    writableNeedDrain: { get() { return stateFn.call(this)[4]; }, enumerable: true, configurable: true },
    writableHighWaterMark: { get() { return stateFn.call(this)[5]; }, enumerable: true, configurable: true },
    destroyed: { get() { return stateFn.call(this)[1]; }, enumerable: true, configurable: true },
    closed: { get() { return stateFn.call(this)[2]; }, enumerable: true, configurable: true },
  });
  if (typeof proto.cork !== "function") proto.cork = function () {};
  if (typeof proto.uncork !== "function") proto.uncork = function () {};
  if (typeof proto.setDefaultEncoding !== "function") {
    proto.setDefaultEncoding = function (_encoding) { return this; };
  }
})"#,
        )?;
        install.call::<_, ()>((proto, state_fn))?;

        Ok(())
    }

    fn get_writable_flags(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let borrow = this.borrow();
        let inner = borrow.inner();
        let arr = rquickjs::Array::new(ctx.clone())?;
        arr.set(0, inner.is_finished)?;
        arr.set(1, inner.is_destroyed)?;
        arr.set(2, inner.is_closed)?;
        arr.set(3, inner.pending_bytes)?;
        arr.set(
            4,
            inner.need_drain && !inner.is_finished && !inner.is_destroyed,
        )?;
        arr.set(5, DEFAULT_HIGH_WATER_MARK)?;
        arr.set(6, inner.finish_emitted)?;
        arr.into_js(&ctx)
    }

    fn destroy(this: This<Class<'js, Self>>, error: Opt<Value<'js>>) -> Class<'js, Self> {
        if !this.borrow().inner().is_destroyed {
            let mut borrow = this.borrow_mut();
            let inner = borrow.inner_mut();
            inner.is_finished = true;
            inner.is_destroyed = true;
            let tx = inner.destroy_tx.clone();
            drop(borrow);
            //it doesn't matter if channel is closed because then writable is already closed
            let _ = tx.send(error.0);
        }
        this.0
    }

    fn end(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        this.borrow_mut().inner_mut().queue_end(None);
        this.0
    }

    fn js_end(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        chunk: Opt<Value<'js>>,
        encoding_or_cb: Opt<Value<'js>>,
        cb: Opt<Option<Function<'js>>>,
    ) -> Result<Class<'js, Self>> {
        let explicit_cb = cb.0.flatten();
        let (data_chunk, callback) = match chunk.0 {
            Some(v) if v.is_function() => (None, Some(Function::from_value(v)?)),
            Some(v) if v.is_undefined() || v.is_null() => {
                let callback = explicit_cb.or_else(|| {
                    encoding_or_cb
                        .0
                        .as_ref()
                        .and_then(|ev| ev.as_function().cloned())
                });
                (None, callback)
            },
            Some(v) => {
                let callback = explicit_cb.or_else(|| {
                    encoding_or_cb
                        .0
                        .as_ref()
                        .and_then(|ev| ev.as_function().cloned())
                });
                (Some((v, encoding_or_cb.0)), callback)
            },
            None => (None, explicit_cb),
        };

        if let Some((chunk_val, enc_opt)) = data_chunk {
            let enc_val = enc_opt.unwrap_or_else(|| Value::new_undefined(ctx.clone()));
            let _ = Self::do_write_encoded(
                This(this.0.clone()),
                ctx.clone(),
                chunk_val,
                Some(enc_val),
                None,
                false,
            )?;
        }

        let finish_event_pending = {
            let borrow = this.borrow();
            !borrow.inner().finish_emitted && !borrow.inner().is_destroyed
        };
        if let Some(cb_fn) = callback {
            if finish_event_pending {
                if let Ok(once_fn) = this.0.get::<_, Function>("once") {
                    let _ = once_fn.call::<_, Value>((This(this.0.clone()), "finish", cb_fn));
                }
            } else {
                ctx.clone().spawn_exit(async move {
                    let _ = cb_fn.call::<_, ()>(());
                    Ok(())
                })?;
            }
        }

        Ok(Self::end(this))
    }

    #[allow(dead_code)]
    fn flush(this: Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        let _ = this
            .borrow()
            .inner()
            .command_tx
            .send(WriteCommand::Flush)
            .or_throw(ctx);
        Ok(())
    }

    fn js_write_flushed(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        value: Value<'js>,
        encoding_or_cb: Opt<Value<'js>>,
        cb: Opt<Option<Function<'js>>>,
    ) -> Result<bool> {
        Self::do_write_encoded(this, ctx, value, encoding_or_cb.0, cb.0.flatten(), true)
    }

    fn js_write(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        value: Value<'js>,
        encoding_or_cb: Opt<Value<'js>>,
        cb: Opt<Option<Function<'js>>>,
    ) -> Result<bool> {
        Self::do_write_encoded(this, ctx, value, encoding_or_cb.0, cb.0.flatten(), false)
    }

    fn write_flushed(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        value: Value<'js>,
        cb: Opt<Function<'js>>,
    ) -> Result<()> {
        let _ = Self::do_write(this, ctx, value, Opt(Some(cb.0)), true)?;
        Ok(())
    }

    #[allow(dead_code)]
    fn write(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        value: Value<'js>,
        cb: Opt<Function<'js>>,
    ) -> Result<()> {
        let _ = Self::do_write(this, ctx, value, Opt(Some(cb.0)), false)?;
        Ok(())
    }

    fn do_write_encoded(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        value: Value<'js>,
        encoding_or_cb: Option<Value<'js>>,
        cb: Option<Function<'js>>,
        flush: bool,
    ) -> Result<bool> {
        let encoding = encoding_or_cb
            .as_ref()
            .and_then(Value::as_string)
            .map(|label| label.to_string())
            .transpose()?;
        let callback = cb.or_else(|| encoding_or_cb.and_then(Value::into_function));
        Self::queue_write(this, ctx, value, encoding.as_deref(), callback, flush)
    }

    fn do_write(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        value: Value<'js>,
        cb: Opt<Option<Function<'js>>>,
        flush: bool,
    ) -> Result<bool> {
        Self::queue_write(this, ctx, value, None, cb.0.flatten(), flush)
    }

    fn queue_write(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        value: Value<'js>,
        encoding: Option<&str>,
        callback: Option<Function<'js>>,
        flush: bool,
    ) -> Result<bool> {
        let already_ended = {
            let borrow = this.borrow();
            let inner = borrow.inner();
            inner.is_finished || inner.is_destroyed
        };
        if already_ended {
            if let Some(cb_fn) = callback {
                let err = Exception::from_message(ctx.clone(), "write after end")?.into_value();
                ctx.clone().spawn_exit(async move {
                    let _ = cb_fn.call::<_, ()>((err,));
                    Ok(())
                })?;
            }
            return Ok(false);
        }

        // Own the encoded bytes across await. A JS view can be detached while
        // the pipe is full. Count the in-flight write until it completes too.
        let bytes = if let Some(text) = value.as_string() {
            lexe_buffer::encode_string(text, encoding)?
        } else {
            ObjectBytes::from(&ctx, &value)?.into_bytes(&ctx)?
        };
        let size = bytes.len();
        let mut borrow = this.borrow_mut();
        let inner = borrow.inner_mut();
        if let Err(mpsc::error::SendError(WriteCommand::Write(_, callback, _))) = inner
            .command_tx
            .send(WriteCommand::Write(bytes, callback, flush))
        {
            drop(borrow);
            if let Some(cb_fn) = callback {
                let err = Exception::from_message(ctx.clone(), "write after end")?.into_value();
                ctx.clone().spawn_exit(async move {
                    let _ = cb_fn.call::<_, ()>((err,));
                    Ok(())
                })?;
            }
            return Ok(false);
        }

        inner.pending_bytes += size;
        let writable = inner.pending_bytes < DEFAULT_HIGH_WATER_MARK;
        inner.need_drain |= !writable;
        Ok(writable)
    }

    fn request_flush_barrier(this: Class<'js, Self>, ctx: &Ctx<'js>) -> Result<Receiver<()>> {
        let (tx, rx) = oneshot::channel();
        this.borrow()
            .inner()
            .command_tx
            .send(WriteCommand::FlushBarrier(tx))
            .or_throw(ctx)?;
        Ok(rx)
    }

    fn request_handoff(this: Class<'js, Self>, ctx: &Ctx<'js>) -> Result<Receiver<WriteHalf>> {
        let (tx, rx) = oneshot::channel();
        this.borrow()
            .inner()
            .command_tx
            .send(WriteCommand::Handoff(tx))
            .or_throw(ctx)?;
        Ok(rx)
    }

    fn process<T: AsyncWrite + Send + 'static + 'js + Unpin>(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        writable: T,
    ) -> Result<Receiver<bool>> {
        Self::process_loop(this, ctx, writable, None)
    }

    fn process_loop<T: AsyncWrite + Send + 'static + 'js + Unpin>(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        writable: T,
        io_loop_ref: Option<Arc<EventLoopRef>>,
    ) -> Result<Receiver<bool>> {
        Self::process_loop_with_release(this, ctx, writable, io_loop_ref, drop)
    }

    fn process_loop_with_release<T: AsyncWrite + Send + 'static + 'js + Unpin>(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        writable: T,
        io_loop_ref: Option<Arc<EventLoopRef>>,
        release: fn(T),
    ) -> Result<Receiver<bool>> {
        let mut borrow = this.borrow_mut();
        let inner = borrow.inner_mut();
        let mut is_destroyed = inner.is_destroyed;
        let emit_close = inner.emit_close;
        let mut command_rx = inner
            .command_rx
            .take()
            .expect("rx from writable process already taken!");
        let mut destroy_rx = inner.destroy_tx.subscribe();
        let mut error_value = None;

        drop(borrow);
        let ctx2 = ctx.clone();
        let handoff_completed = Arc::new(AtomicBool::new(false));
        let handoff_completed2 = handoff_completed.clone();
        let io_loop_ref = io_loop_ref;

        ctx.spawn_exit(async move {
            let ctx3 = ctx2.clone();
            let this2 = this.clone();
            let write_function = async move {
                let mut writer = BufWriter::new(writable);
                let io_loop_ref = io_loop_ref;

                // `end()` may be called before a transport is attached (for
                // example immediately from a HTTP upgrade handler).  In that
                // case queued writes must still be flushed before the End
                // command shuts the transport down.
                if !is_destroyed {
                    loop {
                        if let Some(ref lr) = io_loop_ref {
                            if !event_loop::keeps_event_loop_alive(lr) {
                                break;
                            }
                        }

                        // Writable submits the next _write before running the
                        // previous user's callback. If that callback destroys
                        // the socket, give the submitted write its first poll.
                        tokio::select! {
                            biased;
                            _ = async {
                                if let Some(lr) = io_loop_ref.clone() {
                                    event_loop::wait_until_io_unref(lr).await;
                                }
                            }, if io_loop_ref.is_some() => {
                                break;
                            }
                            command = command_rx.recv() => {
                                 match command {
                                    Some(WriteCommand::Write(data, cb, flush)) => {
                                        let flush = flush || {
                                            let borrow = this2.borrow();
                                            let inner = borrow.inner();
                                            // Interactive child processes can wait for a short
                                            // command before reading the next one or seeing EOF.
                                            inner.pending_bytes == data.len() && !inner.is_finished
                                        };
                                        let result = tokio::select! {
                                            biased;
                                            result = async {
                                                // Socket timeout checks need progress within a large
                                                // write, even before its completion callback fires.
                                                let mut remaining = data.as_slice();
                                                while !remaining.is_empty() {
                                                    let sent = writer.write(remaining).await?;
                                                    if sent == 0 {
                                                        return Err(std::io::ErrorKind::WriteZero.into());
                                                    }
                                                    this2.borrow_mut().inner_mut().pending_bytes -= sent;
                                                    remaining = &remaining[sent..];
                                                }
                                                if flush {
                                                    writer.flush().await?;
                                                }
                                                Ok::<_, std::io::Error>(())
                                            } => result,
                                            // Never wait on a backpressured peer after destroy.
                                            error = destroy_rx.recv() => {
                                                set_destroyed_and_error(&mut is_destroyed, &mut error_value, error);
                                                break;
                                            }
                                        };

                                        match result {
                                            Ok(_) => {
                                                let drain = {
                                                    let mut borrow = this2.borrow_mut();
                                                    let inner = borrow.inner_mut();
                                                    inner.pending_bytes == 0
                                                        && std::mem::take(&mut inner.need_drain)
                                                        && !inner.is_finished && !inner.is_destroyed
                                                };
                                                // JS Duplex sockets own their drain event. Native
                                                // child pipes have no second writable queue.
                                                if drain && this2.borrow().js_owner(&ctx3).is_none() {
                                                    Self::emit_str(this2.clone(), &ctx3, "drain", vec![], false)?;
                                                }
                                                if let Some(cb) = cb {
                                                    () = cb.call(())?;
                                                }
                                            },
                                            Err(_) if this2.borrow().inner().is_destroyed => {
                                                // destroy() can close the transport just before a
                                                // queued write gets its first poll. Preserve the
                                                // caller's reason, including a clean shutdown.
                                                set_destroyed_and_error(
                                                    &mut is_destroyed, &mut error_value, destroy_rx.recv().await,
                                                );
                                                break;
                                            }
                                            Err(err) => {
                                                // Keep one error object. Throwing before calling
                                                // JS would let a callback consume the exception.
                                                let error = Exception::from_message(ctx3.clone(), &err.to_string())?;
                                                if let Some(cb) = cb {
                                                    let owned = this2.borrow().js_owner(&ctx3).is_some();
                                                    cb.call::<_, ()>((error.clone(),))?;
                                                    if owned {
                                                        // The Duplex's _write callback reports it.
                                                        return Ok(());
                                                    }
                                                }
                                                return Err(error.throw());
                                            }
                                        }
                                    },
                                    Some(WriteCommand::End(callback)) => {
                                        // Only the transport shutdown can report an already
                                        // closed peer. Always propagate failed data flushes.
                                        let result = tokio::select! {
                                            biased;
                                            // Native end() may still be flushing buffered
                                            // stdin when the child exits and destroys it.
                                            error = destroy_rx.recv(), if callback.is_none() => {
                                                set_destroyed_and_error(&mut is_destroyed, &mut error_value, error);
                                                break;
                                            }
                                            result = async {
                                                writer.flush().await?;
                                                match writer.shutdown().await {
                                                    Err(e) if this2.borrow().shutdown_complete(&e) => Ok(()),
                                                    result => result,
                                                }
                                            } => result,
                                        };
                                        if let Some(callback) = callback {
                                            match result {
                                                Ok(()) => callback.call::<_, ()>(())?,
                                                Err(err) => {
                                                    let error = Exception::from_message(ctx3.clone(), &err.to_string())?;
                                                    callback.call::<_, ()>((error,))?;
                                                }
                                            }
                                            // The JS Duplex owns finish and error for this command.
                                            return Ok(());
                                        }
                                        result.or_throw(&ctx3)?;
                                        break;
                                    },
                                    Some(WriteCommand::Flush) => writer.flush().await.or_throw(&ctx3)?,
                                    Some(WriteCommand::FlushBarrier(ack)) => {
                                        writer.flush().await.or_throw(&ctx3)?;
                                        let _ = ack.send(());
                                    },
                                    Some(WriteCommand::Handoff(tx)) => {
                                        if tx.is_closed() {
                                            continue;
                                        }
                                        writer.flush().await.or_throw(&ctx3)?;
                                        let _ = tx.send(Box::new(TransferredWriter {
                                            inner: Some(writer.into_inner()),
                                            release,
                                        }));
                                        handoff_completed2.store(true, Ordering::SeqCst);
                                        return Ok(());
                                    },
                                    None => break,
                                }
                            },
                            error = destroy_rx.recv() => {
                                set_destroyed_and_error(&mut is_destroyed,  &mut error_value, error);
                                break;
                            }
                        }
                    }
                }

                release(writer.into_inner());

                // A JS Duplex owner already emits finish from _final. A
                // native finish here would notify the same listeners twice.
                if !is_destroyed && this2.borrow().js_owner(&ctx3).is_none() {
                    this2.borrow_mut().inner_mut().finish_emitted = true;
                    Self::emit_str(this2, &ctx3, "finish", vec![], false)?;
                }

                if let Some(error_value) = error_value{
                    return Err(ctx3.throw(error_value));
                }

                Ok::<_, Error>(())
            }
            .await;

            {
                let mut borrow = this.borrow_mut();
                let inner = borrow.inner_mut();
                inner.pending_bytes = 0;
                inner.need_drain = false;
            }
            let had_error = write_function.emit_error("writable", &ctx2, this.clone())?;

            if emit_close && !handoff_completed.load(Ordering::SeqCst) {
                this.borrow_mut().inner_mut().is_closed = true;
                let resource = this.borrow_mut().inner_mut().write_resource.take();
                let _scope = resource.map(|r| r.enter(&ctx2, (*this).clone())).transpose()?;
                Self::emit_close(this,&ctx2,had_error)?;
            }

            Ok::<_, Error>(had_error)
        })
    }
}
