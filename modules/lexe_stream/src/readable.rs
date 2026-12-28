// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex, RwLock,
};

use lexe_buffer::Buffer;
use lexe_context::CtxExtension;
use lexe_events::{EmitError, Emitter, EventEmitter, EventKey, EventList};
use lexe_utils::{
    bytearray_buffer::BytearrayBuffer,
    event_loop::{self, EventLoopRef},
    result::ResultExt,
};
use rquickjs::{
    class::{Trace, Tracer},
    prelude::{Func, Opt, This},
    Array, Class, Ctx, Error, Function, IntoJs, JsLifetime, Null, Object, Result, Value,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, BufReader},
    sync::{
        broadcast::{self, Sender},
        oneshot::{self, Receiver},
    },
};

use super::{impl_stream_events, set_destroyed_and_error, SteamEvents, DEFAULT_BUFFER_SIZE};

pub type ReadHalf = Box<dyn AsyncRead + Unpin + Send>;
type ReadHandoff = (ReadHalf, Vec<u8>);
type ReadWaiter = Arc<Mutex<Option<oneshot::Sender<ReadHandoff>>>>;

fn complete_readable_handoff<T: AsyncRead + Unpin + Send + 'static>(
    reader: &mut Option<BufReader<T>>,
    ba_buffer: &BytearrayBuffer,
    buffer: &mut Vec<u8>,
    handoff_waiter: &ReadWaiter,
) -> Result<bool> {
    let Some(tx) = handoff_waiter.lock().unwrap().take() else {
        return Ok(false);
    };
    if tx.is_closed() {
        return Ok(false);
    }
    let Some(reader) = reader.take() else {
        return Ok(true);
    };
    let mut prefix = ba_buffer.read(None).unwrap_or_default();
    prefix.append(buffer);
    prefix.extend_from_slice(reader.buffer());
    let _ = tx.send((Box::new(reader.into_inner()), prefix));
    Ok(true)
}

#[derive(PartialEq, Clone, Debug)]
pub enum ReadableState {
    Init,
    Flowing,
    Paused,
}

#[allow(dead_code)]
pub struct ReadableStreamInner<'js> {
    pub read_resource: Option<lexe_async_hooks::NativeAsyncResource>,
    emitter: EventEmitter<'js>,
    destroy_tx: Sender<Option<Value<'js>>>,
    is_ended: bool,
    is_destroyed: bool,
    is_closed: bool,
    errored: bool,
    buffer: BytearrayBuffer,
    decoder: lexe_string_decoder::StreamDecoder,
    emit_close: bool,
    state: ReadableState,
    high_water_mark: AtomicUsize,
    listener: Option<&'static str>,
    data_listener_attached_tx: Sender<()>,
    paused: Arc<AtomicBool>,
    handoff_waiter: ReadWaiter,
    handoff_notify: Sender<()>,
}

impl<'js> Trace<'js> for ReadableStreamInner<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        self.emitter.trace(tracer);
    }
}

impl<'js> ReadableStreamInner<'js> {
    pub fn on_event_changed(&mut self, event: EventKey<'js>, added: bool) -> Result<()> {
        if let EventKey::String(event) = event {
            match event.as_ref() {
                "data" => {
                    if added {
                        // The reader may be parked before the very first listener.
                        let _ = self.data_listener_attached_tx.send(());
                        if !self.paused.load(Ordering::Acquire) {
                            self.state = ReadableState::Flowing;
                        }
                        self.listener = Some("data");
                    } else {
                        self.listener = None;
                        if self.state == ReadableState::Flowing {
                            self.state = ReadableState::Paused;
                        }
                    }
                },
                "readable" => {
                    if added {
                        self.state = ReadableState::Paused;
                        self.listener = Some("readable");
                    } else {
                        self.listener = None;
                    }
                },
                _ => {},
            }
        }
        Ok(())
    }

    pub fn new(emitter: EventEmitter<'js>, emit_close: bool) -> Self {
        let (destroy_tx, _) = broadcast::channel::<Option<Value<'js>>>(1);
        let (listener_attached_tx, _) = broadcast::channel::<()>(1);
        let (handoff_notify, _) = broadcast::channel::<()>(1);
        Self {
            read_resource: None,
            emitter,
            destroy_tx,
            is_ended: false,
            data_listener_attached_tx: listener_attached_tx,
            buffer: BytearrayBuffer::new(DEFAULT_BUFFER_SIZE),
            decoder: Default::default(),
            state: ReadableState::Init,
            high_water_mark: DEFAULT_BUFFER_SIZE.into(),
            listener: None,
            is_destroyed: false,
            is_closed: false,
            emit_close,
            errored: false,
            paused: Arc::new(AtomicBool::new(false)),
            handoff_waiter: Arc::new(Mutex::new(None)),
            handoff_notify,
        }
    }

    /// Whether the readable side has reached EOF / end-of-stream.
    #[inline]
    pub fn is_ended(&self) -> bool {
        self.is_ended
    }

    /// Whether the readable side has been destroyed.
    #[inline]
    pub fn is_destroyed(&self) -> bool {
        self.is_destroyed
    }

    /// Whether JS is consuming this stream: a `data`/`readable` listener is
    /// attached, or the stream is in flowing mode.
    #[inline]
    pub fn has_consumer(&self) -> bool {
        self.listener.is_some() || self.state == ReadableState::Flowing
    }

    /// Park [`ReadableStream::process_callback_loop_duplex`] before reading more bytes.
    pub fn pause_reading(&self) {
        self.paused.store(true, Ordering::Release);
    }

    /// Wake a parked [`ReadableStream::process_callback_loop_duplex`] reader.
    ///
    /// On the duplex path the JS `Duplex` owns buffering and backpressure, so
    /// the native loop parks as soon as `push` returns `false` and only this
    /// signal (from `_read` / `resume`) lets it read again. Reuses the
    /// "consumer wants data" channel the classic loop already has; that loop
    /// reads it only to clear its byte array, so sending here cannot change its
    /// behaviour.
    pub fn resume_reading(&self) {
        self.paused.store(false, Ordering::Release);
        let _ = self.data_listener_attached_tx.send(());
    }
}

#[rquickjs::class]
#[derive(rquickjs::class::Trace)]
pub struct DefaultReadableStream<'js> {
    inner: ReadableStreamInner<'js>,
}

unsafe impl<'js> JsLifetime<'js> for DefaultReadableStream<'js> {
    type Changed<'to> = DefaultReadableStream<'to>;
}

impl<'js> DefaultReadableStream<'js> {
    fn with_emitter(ctx: Ctx<'js>, emitter: EventEmitter<'js>) -> Result<Class<'js, Self>> {
        Class::instance(
            ctx,
            Self {
                inner: ReadableStreamInner::new(emitter, true),
            },
        )
    }

    pub fn new(ctx: Ctx<'js>) -> Result<Class<'js, Self>> {
        Self::with_emitter(ctx, EventEmitter::new())
    }
}

impl_stream_events!(DefaultReadableStream);
impl<'js> Emitter<'js> for DefaultReadableStream<'js> {
    fn get_event_list(&self) -> Arc<RwLock<EventList<'js>>> {
        self.inner.emitter.get_event_list()
    }

    fn on_event_changed(&mut self, event: EventKey<'js>, added: bool) -> Result<()> {
        self.inner.on_event_changed(event, added)
    }
}
impl<'js> ReadableStream<'js> for DefaultReadableStream<'js> {
    fn inner_mut(&mut self) -> &mut ReadableStreamInner<'js> {
        &mut self.inner
    }

    fn inner(&self) -> &ReadableStreamInner<'js> {
        &self.inner
    }
}

pub trait ReadableStream<'js>
where
    Self: Emitter<'js> + SteamEvents<'js>,
{
    fn inner_mut(&mut self) -> &mut ReadableStreamInner<'js>;

    fn inner(&self) -> &ReadableStreamInner<'js>;

    /// Deliver transport events produced by this read before user callbacks
    /// can consume the corresponding bytes.
    fn before_read(_this: &Class<'js, Self>, _ctx: &Ctx<'js>) -> Result<()> {
        Ok(())
    }

    fn read_error(ctx: &Ctx<'js>, err: std::io::Error) -> Error {
        match err.kind() {
            std::io::ErrorKind::ConnectionReset => {
                match lexe_utils::error::read_connection_reset(ctx, err.raw_os_error()) {
                    Ok(error) => error.throw(),
                    Err(error) => error,
                }
            },
            _ => rquickjs::Exception::throw_message(ctx, &err.to_string()),
        }
    }

    fn add_readable_stream_prototype(ctx: &Ctx<'js>) -> Result<()> {
        let proto = Class::<Self>::prototype(ctx)?
            .or_throw_msg(ctx, &["Prototype for ", Self::NAME, " not found"].concat())?;

        proto.set("read", Func::from(Self::js_read))?;
        proto.set("setEncoding", Func::from(Self::set_encoding))?;

        proto.set("destroy", Func::from(Self::destroy))?;

        proto.set("pause", Func::from(Self::pause))?;

        proto.set("resume", Func::from(Self::resume))?;

        proto.set("isPaused", Func::from(Self::is_paused))?;

        let state_fn = Function::new(ctx.clone(), Self::get_readable_flags)?;
        let drain_fn = Function::new(ctx.clone(), Self::drain_for_js)?;
        let install: Function = ctx.eval(
            r#"(function (proto, stateFn, drainFn) {
  if (proto.__lexeReadableHooked) return;
  Object.defineProperty(proto, "__lexeReadableHooked", { value: true });

  const kPipes = Symbol("lexe.readable.pipes");
  Object.defineProperties(proto, {
    readable: { get() { const s = stateFn.call(this); return !s[0] && !s[1]; }, enumerable: true, configurable: true },
    readableEnded: { get() { return stateFn.call(this)[0]; }, enumerable: true, configurable: true },
    destroyed: { get() { return stateFn.call(this)[1]; }, enumerable: true, configurable: true },
    closed: { get() { return stateFn.call(this)[2]; }, enumerable: true, configurable: true },
    readableFlowing: { get() { return stateFn.call(this)[3]; }, enumerable: true, configurable: true },
    readableObjectMode: { value: false, enumerable: true, configurable: true },
    readableEncoding: { get() { return stateFn.call(this)[4] ?? null; }, configurable: true },
    readableLength: { get() { return stateFn.call(this)[5]; }, configurable: true },
    readableHighWaterMark: { get() { return stateFn.call(this)[6]; }, configurable: true },
  });

  proto.pipe = function (dest, options) {
    const src = this;
    if (!dest || typeof dest.write !== "function") {
      throw new TypeError("dest must be a writable stream");
    }
    // Stdio is shared. Ending it on the first EOF would detach any other
    // source still writing to it and leave that child's close pending.
    const endDest = (!options || options.end !== false) &&
      dest !== globalThis.process?.stdout && dest !== globalThis.process?.stderr;
    let list = src[kPipes];
    if (!list) {
      list = [];
      src[kPipes] = list;
    }

    let cleaned = false;
    let pausedByPipe = false;

    const cleanup = () => {
      if (cleaned) return;
      cleaned = true;
      src.off("data", onData);
      src.off("end", onEnd);
      src.off("close", onClose);
      if (typeof dest.off === "function") {
        dest.off("drain", onDrain);
        dest.off("close", cleanup);
        dest.off("finish", cleanup);
      }
      const arr = src[kPipes];
      if (arr) {
        const idx = arr.findIndex((p) => p.dest === dest);
        if (idx !== -1) arr.splice(idx, 1);
      }
    };

    const onDrain = () => {
      if (pausedByPipe) {
        pausedByPipe = false;
        src.resume();
      }
    };

    const onData = (chunk) => {
      const ok = dest.write(chunk);
      if (ok === false && !cleaned) {
        pausedByPipe = true;
        src.pause();
      }
    };

    const onEnd = () => {
      cleanup();
      if (endDest && typeof dest.end === "function") {
        dest.end();
      }
    };

    const onClose = () => {
      cleanup();
    };

    list.push({ dest, cleanup });
    if (typeof dest.on === "function") {
      dest.on("drain", onDrain);
      dest.once("close", cleanup);
      dest.once("finish", cleanup);
    }
    if (typeof dest.emit === "function") {
      dest.emit("pipe", src);
    }
    src.on("data", onData);
    src.once("end", onEnd);
    src.once("close", onClose);
    if (src.readableEnded) {
      queueMicrotask(onEnd);
    }
    return dest;
  };

  proto.unpipe = function (dest) {
    const arr = this[kPipes];
    if (!arr || arr.length === 0) return this;
    if (dest === undefined) {
      for (const item of arr.slice()) {
        item.cleanup();
        if (typeof item.dest.emit === "function") {
          item.dest.emit("unpipe", this);
        }
      }
      return this;
    }
    for (let i = arr.length - 1; i >= 0; i--) {
      if (arr[i].dest === dest) {
        const item = arr[i];
        item.cleanup();
        if (typeof dest.emit === "function") {
          dest.emit("unpipe", this);
        }
      }
    }
    return this;
  };

  const origResume = proto.resume;
  if (typeof origResume === "function") {
    proto.resume = function () {
      const ret = origResume.call(this);
      queueMicrotask(() => {
        try { drainFn.call(this); } catch {}
      });
      return ret;
    };
  }

  for (const m of ["on", "once", "addListener", "prependListener", "prependOnceListener"]) {
    const orig = proto[m];
    if (typeof orig !== "function") continue;
    proto[m] = function (ev, listener) {
      if ((ev === "data" || ev === "readable") && typeof listener === "function") {
        const ret = orig.call(this, ev, listener);
        queueMicrotask(() => {
          try {
            if (ev === "readable" || !this.isPaused()) drainFn.call(this);
          } catch {}
        });
        return ret;
      }
      return orig.call(this, ev, listener);
    };
  }

  Object.defineProperty(proto, "toArray", {
    configurable: true, writable: true,
    value: function toArray(options) {
      return require("node:stream").Readable.prototype.toArray.call(this, options);
    }
  });
  proto[Symbol.asyncIterator] = async function* () {
    const queue = [];
    let ended = Boolean(this.readableEnded);
    let err = null;
    let notify = null;
    const wake = () => {
      if (notify) {
        const fn = notify;
        notify = null;
        fn();
      }
    };
    const onData = (chunk) => { queue.push(chunk); wake(); };
    const onEnd = () => { ended = true; wake(); };
    const onClose = () => { ended = true; wake(); };
    const onError = (e) => { err = e; ended = true; wake(); };
    this.on("data", onData);
    this.once("end", onEnd);
    this.once("close", onClose);
    this.once("error", onError);
    try {
      while (true) {
        while (queue.length > 0) {
          yield queue.shift();
        }
        if (err !== null) throw err;
        if (ended) return;
        await new Promise((resolve) => { notify = resolve; });
      }
    } finally {
      this.off("data", onData);
      this.off("end", onEnd);
      this.off("close", onClose);
      this.off("error", onError);
    }
  };
})"#,
        )?;
        install.call::<_, ()>((proto, state_fn, drain_fn))?;

        Ok(())
    }

    fn get_readable_flags(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<Value<'js>> {
        let borrow = this.borrow();
        let inner = borrow.inner();
        let arr = Array::new(ctx.clone())?;
        arr.set(0, inner.is_ended)?;
        arr.set(1, inner.is_destroyed)?;
        arr.set(2, inner.is_closed)?;
        let flowing: Value<'js> = match inner.state {
            ReadableState::Init => Null.into_value(ctx.clone()),
            ReadableState::Flowing => true.into_js(&ctx)?,
            ReadableState::Paused => false.into_js(&ctx)?,
        };
        arr.set(3, flowing)?;
        arr.set(4, inner.decoder.encoding())?;
        arr.set(5, inner.buffer.len() + inner.decoder.buffered_units())?;
        arr.set(6, inner.high_water_mark.load(Ordering::Relaxed))?;
        arr.into_js(&ctx)
    }

    fn drain_for_js(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<()> {
        Self::drain(this.0, &ctx)
    }

    fn pause(this: This<Class<'js, Self>>) -> Class<'js, Self> {
        {
            let mut borrow = this.borrow_mut();
            let inner = borrow.inner_mut();
            inner.state = ReadableState::Paused;
            inner.paused.store(true, Ordering::Release);
        }
        this.0
    }

    fn resume(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<Class<'js, Self>> {
        {
            let mut borrow = this.borrow_mut();
            let inner = borrow.inner_mut();
            if inner.state != ReadableState::Flowing {
                inner.state = ReadableState::Flowing;
                let _ = inner.data_listener_attached_tx.send(());
            }
            inner.paused.store(false, Ordering::Release);
        }
        let _ = Self::drain(this.0.clone(), &ctx);
        Ok(this.0)
    }

    fn is_paused(this: This<Class<'js, Self>>) -> bool {
        let borrow = this.borrow();
        let inner = borrow.inner();
        matches!(inner.state, ReadableState::Paused) || inner.paused.load(Ordering::Acquire)
    }

    fn destroy(this: This<Class<'js, Self>>, error: Opt<Value<'js>>) -> Class<'js, Self> {
        let mut borrow = this.borrow_mut();
        let inner = borrow.inner_mut();
        inner.is_destroyed = true;
        let _ = inner.destroy_tx.send(error.0);
        drop(borrow);
        this.0
    }

    fn js_read(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        size: Opt<Option<usize>>,
    ) -> Result<Value<'js>> {
        Self::read(this, ctx, Opt(size.0.flatten()))
    }

    fn set_encoding(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        label: Opt<Option<rquickjs::CString<'js>>>,
    ) -> Result<Class<'js, Self>> {
        this.borrow_mut().inner_mut().decoder.set(ctx, label)?;
        Ok(this.0)
    }

    fn read(this: This<Class<'js, Self>>, ctx: Ctx<'js>, size: Opt<usize>) -> Result<Value<'js>> {
        let mut stream = this.borrow_mut();
        let inner = stream.inner_mut();
        let size = size.0;
        lexe_string_decoder::StreamDecoder::check_size(&ctx, size)?;
        if let Some(n) = size {
            inner
                .high_water_mark
                .fetch_max(n.next_power_of_two(), Ordering::Relaxed);
        }
        if size == Some(0) {
            return Ok(Null.into_value(ctx));
        }
        let bytes = if inner.decoder.encoding().is_some() {
            if size.is_some_and(|n| n <= inner.decoder.buffered_units()) {
                Vec::new()
            } else {
                inner.buffer.read(None).unwrap_or_default()
            }
        } else {
            inner.buffer.read(size).unwrap_or_default()
        };
        let eof = inner.buffer.is_closed() && inner.buffer.is_empty();
        let value = inner.decoder.read(&ctx, bytes, eof, size)?;
        // A consumer can drain buffered data or increase its requested size
        // while the producer is parked at the previous high water mark.
        if inner.data_listener_attached_tx.is_empty() {
            let _ = inner.data_listener_attached_tx.send(());
        }
        Ok(value)
    }

    fn emit_data(this: Class<'js, Self>, ctx: &Ctx<'js>, bytes: Vec<u8>, eof: bool) -> Result<()> {
        let resource = this.borrow().inner().read_resource;
        let _scope = resource
            .map(|r| r.enter(ctx, (*this).clone()))
            .transpose()?;
        let chunk = this
            .borrow_mut()
            .inner_mut()
            .decoder
            .read(ctx, bytes, eof, None)?;
        if !chunk.is_null() {
            Self::emit_str(this, ctx, "data", vec![chunk], false)?;
        }
        Ok(())
    }

    // After exit, an untouched pipe still has to reach EOF before the child
    // emits close. Never override a consumer's pause or readable listener.
    fn finish_unconsumed(this: Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        let unconsumed = {
            let borrow = this.borrow();
            let inner = borrow.inner();
            !inner.is_destroyed && !inner.is_ended && !inner.has_consumer()
        };
        if unconsumed {
            Self::resume(This(this), ctx.clone())?;
        }
        Ok(())
    }

    fn drain(this: Class<'js, Self>, ctx: &Ctx<'js>) -> Result<()> {
        let this2 = this.clone();
        let borrow = this2.borrow();
        let inner = borrow.inner();
        let listener = inner.listener;

        if let Some(listener) = listener {
            let ba_buffer = inner.buffer.clone();
            if !ba_buffer.is_empty() || inner.decoder.buffered_units() > 0 {
                drop(borrow);
                if listener == "data" {
                    Self::emit_data(this, ctx, ba_buffer.read(None).unwrap_or_default(), false)?;
                } else {
                    Self::emit_str(this, ctx, listener, vec![], false)?;
                }
            }
        }
        Ok(())
    }

    fn process<T: AsyncRead + Send + 'static + 'js + Unpin>(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        readable: T,
    ) -> Result<Receiver<bool>> {
        Self::do_process(this, ctx, readable, || {}, None)
    }

    fn process_callback<T: AsyncRead + Send + 'static + 'js + Unpin, C: FnOnce() + Sized + 'js>(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        readable: T,
        on_end: C,
    ) -> Result<Receiver<bool>> {
        Self::do_process(this, ctx, readable, on_end, None)
    }

    fn process_callback_loop<
        T: AsyncRead + Send + 'static + 'js + Unpin,
        C: FnOnce() + Sized + 'js,
    >(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        readable: T,
        on_end: C,
        io_loop_ref: Arc<EventLoopRef>,
    ) -> Result<Receiver<bool>> {
        Self::do_process(this, ctx, readable, on_end, Some(io_loop_ref))
    }

    /// Push-driven read loop for objects whose JS owner is a `Duplex`.
    ///
    /// [`ReadableStream::process_callback_loop`] stays the authority for plain
    /// streams and is deliberately left untouched. A JS `Duplex` (see
    /// `net.Socket`) already implements flowing/paused and high-water-mark
    /// backpressure, so running that state machine alongside it gives two
    /// disagreeing owners of "should we keep reading". This loop instead hands
    /// every chunk to `owner.push()`: the return value is the consumer's
    /// backpressure signal, and `false` parks the reader until
    /// [`ReadableStreamInner::resume_reading`] fires from `_read`/`resume`.
    fn process_callback_loop_duplex<
        T: AsyncRead + Send + 'static + 'js + Unpin,
        C: FnOnce() + Sized + 'js,
    >(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        readable: T,
        on_end: C,
        owner: Object<'js>,
        io_loop_ref: Arc<EventLoopRef>,
    ) -> Result<Receiver<bool>> {
        let ctx2 = ctx.clone();
        let handoff_completed = Arc::new(AtomicBool::new(false));
        let handoff_completed2 = handoff_completed.clone();

        ctx.spawn_exit(async move {
            let this2 = this.clone();
            let ctx3 = ctx2.clone();

            let borrow = this2.borrow();
            let inner = borrow.inner();
            let mut destroy_rx = inner.destroy_tx.subscribe();
            let is_ended = inner.is_ended;
            let mut is_destroyed = inner.is_destroyed;
            let mut resume_rx = inner.data_listener_attached_tx.subscribe();
            let paused = inner.paused.clone();
            let ba_buffer = inner.buffer.clone();
            let handoff_waiter = inner.handoff_waiter.clone();
            let mut handoff_rx = inner.handoff_notify.subscribe();
            drop(borrow);

            let read_function = async move {
                let read_size: Option<Function> = owner.get("_nextReadSize")?;
                let mut reader = Some(BufReader::new(readable));
                let mut buffer = Vec::<u8>::with_capacity(DEFAULT_BUFFER_SIZE);
                let mut error_value = None;
                let io_loop_ref = io_loop_ref;
                let mut reached_eof = false;

                if !is_ended && !is_destroyed {
                    if complete_readable_handoff(
                        &mut reader,
                        &ba_buffer,
                        &mut buffer,
                        &handoff_waiter,
                    )? {
                        handoff_completed2.store(true, Ordering::SeqCst);
                        return Ok(());
                    }

                    let mut delivered = false;
                    'read: loop {
                        if !event_loop::keeps_event_loop_alive(&io_loop_ref) {
                            break;
                        }

                        while paused.load(Ordering::Acquire) {
                            tokio::select! {
                                _ = event_loop::wait_until_io_unref(io_loop_ref.clone()) => break 'read,
                                error = destroy_rx.recv() => {
                                    set_destroyed_and_error(&mut is_destroyed, &mut error_value, error);
                                    break 'read;
                                }
                                _ = resume_rx.recv() => {},
                                _ = handoff_rx.recv() => {
                                    if complete_readable_handoff(
                                        &mut reader,
                                        &ba_buffer,
                                        &mut buffer,
                                        &handoff_waiter,
                                    )? {
                                        handoff_completed2.store(true, Ordering::SeqCst);
                                        return Ok(());
                                    }
                                }
                            }
                        }

                        // net.Socket's optional onread view can be smaller than
                        // our read buffer. Keep unread bytes in the BufReader.
                        let size = match &read_size {
                            Some(get) => get.call::<_, u32>(())? as u64,
                            None => u64::MAX,
                        };
                        let mut limited = reader.as_mut().expect("reader").take(size);
                        tokio::select! {
                            // A local destroy shuts the socket down before the read task
                            // runs again. Do not turn that shutdown into a peer reset
                            // or deliver buffered data after cancellation.
                            biased;
                            _ = event_loop::wait_until_io_unref(io_loop_ref.clone()) => break 'read,
                            error = destroy_rx.recv() => {
                                set_destroyed_and_error(&mut is_destroyed, &mut error_value, error);
                                break;
                            }
                            _ = handoff_rx.recv() => {
                                if complete_readable_handoff(
                                    &mut reader,
                                    &ba_buffer,
                                    &mut buffer,
                                    &handoff_waiter,
                                )? {
                                    handoff_completed2.store(true, Ordering::SeqCst);
                                    return Ok(());
                                }
                            }
                            result = async {
                                use std::future::{poll_fn, Future};
                                let mut read = std::pin::pin!(limited.read_buf(&mut buffer));
                                poll_fn(|cx| {
                                    let result = read.as_mut().poll(cx);
                                    if result.is_pending() {
                                        delivered = false;
                                    }
                                    result
                                }).await
                            } => {
                                let bytes_read = result.map_err(|err| Self::read_error(&ctx3, err))?;
                                Self::before_read(&this2, &ctx3)?;
                                if bytes_read == 0 {
                                    // Flush a piped write before a FIN from the same turn.
                                    // If the reader already suspended, delaying the FIN again
                                    // can allow a response to finish after its peer has gone.
                                    if delivered {
                                        tokio::task::yield_now().await;
                                    }
                                    reached_eof = true;
                                    break;
                                }

                                delivered = true;
                                // Hand the chunk over. `false` means the Duplex
                                // buffered it and is at its high-water mark:
                                // accepted, but read no further until the
                                // consumer asks for more.
                                match duplex_push(&owner, &ctx3, &buffer)? {
                                    Some(true) => {},
                                    Some(false) => {
                                        // The JS readable queue owns the chunk even on
                                        // backpressure. Never include this copy in a handoff.
                                        buffer.clear();
                                        // Buffered, but the consumer is at its
                                        // high-water mark. Park until
                                        // `_read`/`resume` says otherwise.
                                        tokio::select! {
                                            _ = event_loop::wait_until_io_unref(io_loop_ref.clone()) => break 'read,
                                            error = destroy_rx.recv() => {
                                                set_destroyed_and_error(&mut is_destroyed, &mut error_value, error);
                                                break 'read;
                                            }
                                            _ = resume_rx.recv() => {},
                                            _ = handoff_rx.recv() => {
                                                if complete_readable_handoff(
                                                    &mut reader,
                                                    &ba_buffer,
                                                    &mut buffer,
                                                    &handoff_waiter,
                                                )? {
                                                    handoff_completed2.store(true, Ordering::SeqCst);
                                                    return Ok(());
                                                }
                                            }
                                        }
                                    }
                                    None => {
                                        // No `push` on the owner after all;
                                        // fall back to the classic signal.
                                        Self::emit_data(this2.clone(), &ctx3, buffer.clone(), false)?;
                                    }
                                }
                                // Grow only busy sockets to the platform's default stream
                                // high-water mark, keeping small and idle connections lean.
                                let full = buffer.len() == buffer.capacity();
                                buffer.clear();
                                if full && buffer.capacity() < crate::writable::DEFAULT_HIGH_WATER_MARK {
                                    buffer.reserve_exact(crate::writable::DEFAULT_HIGH_WATER_MARK);
                                }
                                // Each read is a separate JS callback. A following FIN
                                // must not run ahead of end/finish, nextTick or promises
                                // scheduled while dispatching this chunk.
                                while ctx3.execute_pending_job() {}

                                if complete_readable_handoff(
                                    &mut reader,
                                    &ba_buffer,
                                    &mut buffer,
                                    &handoff_waiter,
                                )? {
                                    handoff_completed2.store(true, Ordering::SeqCst);
                                    return Ok(());
                                }
                            }
                        }
                    }
                }

                if handoff_completed2.load(Ordering::SeqCst) {
                    return Ok(());
                }

                {
                    let mut borrow = this2.borrow_mut();
                    let inner = borrow.inner_mut();
                    if is_destroyed {
                        inner.is_destroyed = true;
                    } else {
                        inner.is_ended = true;
                    }
                }

                if !is_destroyed {
                    // EOF: `push(null)` is what ends the JS readable side; the
                    // Duplex emits `end` when the consumer reaches it.
                    if reached_eof {
                        let _ = duplex_end(&owner, &ctx3);
                        on_end();
                    } else {
                        let _ = duplex_end(&owner, &ctx3);
                    }
                }

                if let Some(error_value) = error_value {
                    return Err(ctx3.throw(error_value));
                }

                Ok::<_, Error>(())
            }
            .await;

            // A read failure or EOF can race the request. Drop any sender
            // still waiting so the receiver observes the close immediately.
            this.borrow().inner().handoff_waiter.lock().unwrap().take();
            let had_error = read_function.emit_error("readable", &ctx2, this.clone())?;

            Ok::<_, Error>(had_error)
        })
    }

    fn request_handoff(this: Class<'js, Self>, ctx: &Ctx<'js>) -> Result<Receiver<ReadHandoff>> {
        let (tx, rx) = oneshot::channel();
        let mut borrow = this.borrow_mut();
        let inner = borrow.inner_mut();
        if inner.is_ended || inner.is_closed || inner.is_destroyed {
            return Err(rquickjs::Exception::throw_message(
                ctx,
                "Readable stream is closed",
            ));
        }
        let mut slot = inner.handoff_waiter.lock().unwrap();
        if slot.as_ref().is_some_and(|tx| !tx.is_closed()) {
            return Err(rquickjs::Exception::throw_message(
                ctx,
                "Readable handoff already pending",
            ));
        }
        *slot = Some(tx);
        drop(slot);
        let _ = inner.handoff_notify.send(());
        Ok(rx)
    }

    fn process_handoff<T: AsyncRead + Send + 'static + 'js + Unpin>(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        readable: T,
    ) -> Result<(Receiver<bool>, Receiver<ReadHandoff>)> {
        let (handoff_tx, handoff_rx) = oneshot::channel();
        {
            let mut borrow = this.borrow_mut();
            let inner = borrow.inner_mut();
            *inner.handoff_waiter.lock().unwrap() = Some(handoff_tx);
        }
        let completion_rx = Self::do_process(this, ctx, readable, || {}, None)?;
        Ok((completion_rx, handoff_rx))
    }

    fn do_process<T: AsyncRead + Send + 'static + 'js + Unpin, C: FnOnce() + Sized + 'js>(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        readable: T,
        on_end: C,
        io_loop_ref: Option<Arc<EventLoopRef>>,
    ) -> Result<Receiver<bool>> {
        let ctx2 = ctx.clone();
        let handoff_completed = Arc::new(AtomicBool::new(false));
        let handoff_completed2 = handoff_completed.clone();
        let io_loop_ref = io_loop_ref;

        ctx.spawn_exit(async move {
            let this2 = this.clone();
            let ctx3 = ctx2.clone();

            let borrow = this2.borrow();
            let inner = borrow.inner();
            let mut destroy_rx = inner.destroy_tx.subscribe();
            let is_ended = inner.is_ended;
            let mut is_destroyed = inner.is_destroyed;
            let emit_close = inner.emit_close;

            let mut listener_attached_tx = inner.data_listener_attached_tx.subscribe();
            let ba_buffer = inner.buffer.clone();
            let handoff_waiter = inner.handoff_waiter.clone();
            let mut handoff_rx = inner.handoff_notify.subscribe();
            drop(borrow);

            let read_function = async move {
                let mut reader = Some(BufReader::new(readable));
                let mut buffer = Vec::<u8>::with_capacity(DEFAULT_BUFFER_SIZE);
                let mut error_value = None;
                let io_loop_ref = io_loop_ref;

                if !is_ended && !is_destroyed {
                    loop {
                        if io_loop_ref.as_ref().is_some_and(|lr| !event_loop::keeps_event_loop_alive(lr)) {
                            break;
                        }
                        if complete_readable_handoff(
                            &mut reader, &ba_buffer, &mut buffer, &handoff_waiter,
                        )? {
                            handoff_completed2.store(true, Ordering::SeqCst);
                            return Ok(());
                        }

                        let (flowing, buffered, pending, high_water_mark) = {
                            let borrow = this2.borrow();
                            let inner = borrow.inner();
                            (inner.state == ReadableState::Flowing,
                             ba_buffer.len() + inner.decoder.buffered_units(),
                             inner.decoder.has_pending(),
                             inner.high_water_mark.load(Ordering::Relaxed))
                        };
                        let eof = ba_buffer.is_closed();
                        if flowing && (buffered != 0 || (eof && pending)) {
                            let queued = ba_buffer.read(None).unwrap_or_default();
                            Self::emit_data(this2.clone(), &ctx3, queued, eof)?;
                            continue;
                        }
                        if eof && buffered == 0 && !pending {
                            break;
                        }

                        // A paused stream keeps at most one read beyond its high
                        // water mark. Park the producer instead of dropping output.
                        // A handoff can always take the queued prefix in order.
                        tokio::select! {
                            _ = async {
                                if let Some(lr) = io_loop_ref.clone() {
                                    event_loop::wait_until_io_unref(lr).await;
                                }
                            }, if io_loop_ref.is_some() => break,
                            _ = listener_attached_tx.recv() => continue,
                            _ = handoff_rx.recv() => continue,
                            error = destroy_rx.recv() => {
                                set_destroyed_and_error(&mut is_destroyed, &mut error_value, error);
                                break;
                            },
                            result = reader.as_mut().expect("reader").read_buf(&mut buffer),
                                if !eof && (flowing || buffered < high_water_mark) => {
                                let count = result.or_throw(&ctx3)?;
                                if count == 0 {
                                    ba_buffer.close().await;
                                } else if this2.borrow().inner().state == ReadableState::Flowing {
                                    Self::emit_data(this2.clone(), &ctx3, buffer.clone(), false)?;
                                    buffer.clear();
                                    continue;
                                } else {
                                    // Make the entire chunk visible before 'readable' fires.
                                    ba_buffer.write_forced(&buffer);
                                    buffer.clear();
                                }
                                if this2.borrow().inner().listener == Some("readable") {
                                    Self::emit_str(this2.clone(), &ctx3, "readable", vec![], false)?;
                                }
                            }
                        }
                    }
                }

                if !ba_buffer.is_closed() {
                    ba_buffer.close().await;
                }
                if is_destroyed {
                    this2.borrow_mut().inner_mut().is_destroyed = true;
                } else {
                    this2.borrow_mut().inner_mut().is_ended = true;
                    let resource = this2.borrow().inner().read_resource;
                    let _scope = resource.map(|r| r.enter(&ctx3, (*this2).clone())).transpose()?;
                    on_end();
                    Self::emit_str(this2.clone(), &ctx3, "end", vec![], false)?;
                }

                if let Some(error_value) = error_value{
                    return Err(ctx3.throw(error_value));
                }

                Ok::<_, Error>(())
            }
            .await;

            // A read failure or EOF can race the request. Drop any sender
            // still waiting so the receiver observes the close immediately.
            this.borrow().inner().handoff_waiter.lock().unwrap().take();
            let had_error = read_function.emit_error("readable",&ctx2, this.clone())?;

            if emit_close && !handoff_completed.load(Ordering::SeqCst) {
                this.borrow_mut().inner_mut().is_closed = true;
                let resource = this.borrow_mut().inner_mut().read_resource.take();
                let _scope = resource.map(|r| r.enter(&ctx2, (*this).clone())).transpose()?;
                Self::emit_close(this,&ctx2,had_error)?;
            }

            Ok::<_, Error>(had_error)
        })
    }
}

/// Let the socket account for transport reads before calling the user's `push`.
///
/// `Some(true)` — accepted and the consumer wants more.
/// `Some(false)` — accepted, but the Duplex is at its high-water mark.
/// `None` — the owner has no usable `push`; caller falls back to emitting.
fn duplex_push<'js>(owner: &Object<'js>, ctx: &Ctx<'js>, chunk: &[u8]) -> Result<Option<bool>> {
    let push = match owner.get::<_, Option<Function>>("_onSocketData")? {
        Some(receive) => receive,
        None => match owner.get::<_, Value>("push")?.into_function() {
            Some(push) => push,
            None => return Ok(None),
        },
    };
    let payload = Buffer(chunk.to_vec()).into_js(ctx)?;
    Ok(Some(push.call((This(owner.clone()), payload))?))
}

/// Signal end-of-stream to the JS `Duplex` readable side.
///
/// Prefers the owner's `_onEof` hook, which also resumes a stream that has no
/// consumer reading (so `end` still fires for a socket that only listens for
/// it). Falls back to `push(null)` for objects without the hook.
fn duplex_end<'js>(owner: &Object<'js>, ctx: &Ctx<'js>) -> Result<()> {
    if let Some(hook) = owner.get::<_, Value>("_onEof")?.as_function().cloned() {
        hook.call::<_, ()>((This(owner.clone()),))?;
        return Ok(());
    }
    if let Some(push) = owner.get::<_, Value>("push")?.as_function().cloned() {
        push.call::<_, bool>((This(owner.clone()), Null))?;
    }
    let _ = ctx;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{io::Cursor, sync::Arc};

    use lexe_events::{EventEmitter, EventKey};
    use tokio::io::AsyncBufReadExt;
    use tokio::sync::{broadcast, oneshot};

    use super::*;

    #[test]
    fn data_listener_removed_returns_to_paused() {
        let emitter = EventEmitter::new();
        let mut inner = ReadableStreamInner::new(emitter, true);
        inner.state = ReadableState::Flowing;
        inner.listener = Some("data");

        let key = EventKey::String(std::rc::Rc::from("data"));
        inner.on_event_changed(key, false).unwrap();

        assert_eq!(inner.state, ReadableState::Paused);
        assert_eq!(inner.listener, None);
    }

    #[tokio::test]
    async fn cancelled_handoff_does_not_consume_reader_or_prefix() {
        let mut reader = Some(BufReader::new(Cursor::new(b"reader".to_vec())));
        let mut local = b"prefix".to_vec();
        let (tx, rx) = oneshot::channel();
        drop(rx);
        let waiter = Arc::new(Mutex::new(Some(tx)));
        assert!(!complete_readable_handoff(
            &mut reader,
            &BytearrayBuffer::new(8),
            &mut local,
            &waiter
        )
        .unwrap());
        assert_eq!(local, b"prefix");
        assert!(reader.is_some());
        assert!(waiter.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn handoff_prefix_preserves_buffer_order() {
        let ba_buffer = BytearrayBuffer::new(8);
        ba_buffer.write_forced(b"ba");

        let mut local = b"lo".to_vec();
        let mut reader = Some(BufReader::new(Cursor::new(b"reader".to_vec())));
        reader.as_mut().unwrap().fill_buf().await.unwrap();

        let (tx, mut rx) = oneshot::channel();
        let handoff_waiter = Arc::new(Mutex::new(Some(tx)));

        assert!(complete_readable_handoff::<Cursor<Vec<u8>>>(
            &mut reader,
            &ba_buffer,
            &mut local,
            &handoff_waiter,
        )
        .unwrap());
        assert!(reader.is_none());

        let (_inner, prefix) = rx.try_recv().unwrap();
        assert_eq!(prefix, b"baloreader");
    }

    #[tokio::test]
    async fn handoff_waiter_available_without_broadcast_subscriber() {
        let (notify_tx, _) = broadcast::channel(1);
        let (tx, mut rx) = oneshot::channel();
        let handoff_waiter = Arc::new(Mutex::new(Some(tx)));

        assert!(notify_tx.send(()).is_err());

        let mut reader = Some(BufReader::new(Cursor::new(b"payload".to_vec())));
        reader.as_mut().unwrap().fill_buf().await.unwrap();
        let mut local = Vec::new();
        let ba_buffer = BytearrayBuffer::new(16);

        assert!(complete_readable_handoff::<Cursor<Vec<u8>>>(
            &mut reader,
            &ba_buffer,
            &mut local,
            &handoff_waiter,
        )
        .unwrap());

        let (_, prefix) = rx.try_recv().unwrap();
        assert_eq!(prefix, b"payload");
    }

    #[tokio::test]
    async fn handoff_prefix_no_duplicate_after_cancelled_partial_write() {
        let ba_buffer = BytearrayBuffer::new(4);
        ba_buffer.write_forced(&[1, 2, 3]);

        let mut local = vec![4u8, 5, 6, 7];
        let (tx, mut rx) = oneshot::channel();
        let handoff_waiter = Arc::new(Mutex::new(Some(tx)));

        {
            let write = ba_buffer.write_consuming(&mut local);
            tokio::pin!(write);
            tokio::select! {
                _ = &mut write => {},
                _ = tokio::time::sleep(std::time::Duration::from_millis(5)) => {},
            }
        }

        let mut reader = Some(BufReader::new(Cursor::new(Vec::new())));
        assert!(complete_readable_handoff::<Cursor<Vec<u8>>>(
            &mut reader,
            &ba_buffer,
            &mut local,
            &handoff_waiter,
        )
        .unwrap());

        let (_, prefix) = rx.try_recv().unwrap();
        assert_eq!(prefix, vec![1, 2, 3, 4, 5, 6, 7]);
    }
}
