// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use crate::rights::{self, Handle};
use std::cell::{Cell, RefCell};
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex, OnceLock,
};

use lexe_context::CtxExtension;
use lexe_events::{Emitter, EventEmitter};
use lexe_utils::{
    clone_wire::{deserialize, serialize, CloneWirePayload},
    event_loop::{wait_until_io_unref, EventLoopRef},
    fork_ipc::{self, FRAME_MESSAGE},
};
use rquickjs::{
    function::{Opt, Rest, This},
    Array, CatchResultExt, Class, Ctx, Exception, Function, Null, Object, Result, Symbol, Value,
};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::{
    unix::{OwnedReadHalf, OwnedWriteHalf},
    UnixStream,
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use crate::options::{throw_coded, SerializationMode};
use crate::ChildProcess;

#[derive(Debug)]
pub enum IpcPacket {
    Clone(CloneWirePayload),
    Json(String),
}

#[derive(Debug)]
struct Envelope {
    packet: IpcPacket,
    handle: Option<Handle>,
}

struct WriteRequest {
    bytes: Vec<u8>,
    start: usize,
    handle: Option<Handle>,
    completion: Option<tokio::sync::oneshot::Sender<bool>>,
    queued: Arc<AtomicUsize>,
}

#[derive(Default)]
struct Backpressure {
    pending: AtomicUsize,
    handles: AtomicUsize,
}

#[derive(Clone)]
pub struct IpcWriter {
    stream: Arc<OwnedWriteHalf>,
    tx: UnboundedSender<WriteRequest>,
    queued: Arc<AtomicUsize>,
    pressure: Arc<Backpressure>,
    sequence: Arc<AtomicUsize>,
}

impl IpcWriter {
    fn channel(stream: Arc<OwnedWriteHalf>) -> (Self, UnboundedReceiver<WriteRequest>) {
        let (tx, rx) = unbounded_channel();
        (
            Self {
                stream,
                tx,
                queued: Default::default(),
                pressure: Default::default(),
                sequence: Default::default(),
            },
            rx,
        )
    }
}
static CHILD_IPC_TX: OnceLock<Mutex<Option<IpcWriter>>> = OnceLock::new();
static CHILD_SERIALIZATION: OnceLock<SerializationMode> = OnceLock::new();
static CHILD_CONNECTED: AtomicBool = AtomicBool::new(false);

fn current_child_serialization() -> SerializationMode {
    *CHILD_SERIALIZATION.get_or_init(|| {
        match std::env::var("LEXE_FORK_SERIALIZATION").ok().as_deref() {
            Some("json") => SerializationMode::Json,
            _ => SerializationMode::Advanced,
        }
    })
}

async fn read_packets(
    reader: OwnedReadHalf,
    mode: SerializationMode,
    mut dispatch: impl FnMut(Envelope) -> Result<()>,
) -> Result<()> {
    let mut reader = BufReader::new(rights::Reader::new(reader));
    match mode {
        SerializationMode::Advanced => {
            while let Ok((kind, wire)) = fork_ipc::read_frame_async(&mut reader).await {
                let handle = match kind {
                    FRAME_MESSAGE => None,
                    fork_ipc::FRAME_EXIT => break,
                    rights::SOCKET..=rights::LEASE => Some(reader.get_mut().take_handle(kind)?),
                    _ => continue,
                };
                dispatch(Envelope {
                    packet: IpcPacket::Clone(wire),
                    handle,
                })?;
            }
        },
        SerializationMode::Json => {
            let mut line = String::new();
            while let Ok(n) = reader.read_line(&mut line).await {
                if n == 0 {
                    break;
                }
                if line.ends_with('\n') {
                    line.pop();
                }
                if line.is_empty() {
                    continue;
                }
                let handle = if line.as_bytes()[0] == rights::JSON_MARKER {
                    let Some(kind @ rights::SOCKET..=rights::LEASE) =
                        line.as_bytes().get(1).and_then(|b| b.checked_sub(b'A'))
                    else {
                        break;
                    };
                    line.drain(..2);
                    Some(reader.get_mut().take_handle(kind)?)
                } else {
                    None
                };
                dispatch(Envelope {
                    packet: IpcPacket::Json(std::mem::take(&mut line)),
                    handle,
                })?;
            }
        },
    }
    Ok(())
}

fn frame(envelope: Envelope) -> std::io::Result<(Vec<u8>, Option<Handle>)> {
    let kind = envelope.handle.as_ref().map_or(FRAME_MESSAGE, |h| h.kind);
    let mut buf = Vec::new();
    match envelope.packet {
        IpcPacket::Clone(wire) => fork_ipc::write_frame_sync(&mut buf, kind, &wire)?,
        IpcPacket::Json(line) => {
            if envelope.handle.is_some() {
                buf.extend([rights::JSON_MARKER, b'A' + kind]);
                buf.extend_from_slice(line.as_bytes());
            } else {
                buf = line.into_bytes();
            }
            buf.push(b'\n');
        },
    }
    Ok((buf, envelope.handle))
}

async fn write_packets(writer: Arc<OwnedWriteHalf>, mut packets: UnboundedReceiver<WriteRequest>) {
    while let Some(req) = packets.recv().await {
        let result = rights::write(&writer, &req.bytes[req.start..], req.handle).await;
        req.queued
            .fetch_sub(req.bytes.len() - req.start, Ordering::SeqCst);
        if let Some(done) = req.completion {
            let _ = done.send(result.is_ok());
        }
        if result.is_err() {
            break;
        }
    }
}

#[derive(rquickjs::JsLifetime)]
struct ChannelDeprecation;

fn warn_channel(ctx: &Ctx<'_>) -> Result<()> {
    if ctx.userdata::<ChannelDeprecation>().is_none() {
        ctx.store_userdata(ChannelDeprecation)?;
        let process: Object = ctx.globals().get("process")?;
        let emit: Function = process.get("emitWarning")?;
        emit.call::<_, ()>((
            This(process),
            "_channel is deprecated. Use ChildProcess.channel instead.",
            "DeprecationWarning",
            "DEP0129",
        ))?;
    }
    Ok(())
}

fn install_channel<'js>(target: &Object<'js>, channel: Object<'js>) -> Result<()> {
    target.set("channel", channel)?;
    target.prop(
        "_channel",
        rquickjs::object::Accessor::new(
            |this: This<Object<'js>>| -> Result<Value<'js>> {
                warn_channel(this.ctx())?;
                this.get("channel")
            },
            |this: This<Object<'js>>, value: Value<'js>| {
                warn_channel(this.ctx())?;
                this.set("channel", value)
            },
        )
        .configurable(),
    )
}

fn channel_object<'js>(ctx: &Ctx<'js>, fd: i32, channel: Arc<EventLoopRef>) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("fd", fd)?;
    let ref_handle = channel.clone();
    obj.set(
        "ref",
        Function::new(ctx.clone(), move || ref_handle.reference())?,
    )?;
    let unref_handle = channel.clone();
    obj.set(
        "unref",
        Function::new(ctx.clone(), move || unref_handle.unreference())?,
    )?;
    obj.set(
        "hasRef",
        Function::new(ctx.clone(), move || channel.is_referenced())?,
    )?;
    Ok(obj)
}

pub struct ChildIpc(tokio::task::JoinHandle<()>);

impl ChildIpc {
    pub async fn finish(self) -> std::result::Result<(), tokio::task::JoinError> {
        if let Some(slot) = CHILD_IPC_TX.get() {
            slot.lock().unwrap().take();
        }
        self.0.await
    }
}

pub fn install_child_process_ipc(ctx: &Ctx<'_>, stream: UnixStream) -> Result<ChildIpc> {
    let process: Class<EventEmitter> = ctx.globals().get("process")?;
    let mode = current_child_serialization();
    let fd = stream.as_raw_fd();
    let (reader, writer) = stream.into_split();
    let writer = Arc::new(writer);
    let (writer_tx, writer_rx) = IpcWriter::channel(writer.clone());
    let tx_slot = CHILD_IPC_TX.get_or_init(|| Mutex::new(None));
    *tx_slot.lock().unwrap() = Some(writer_tx);
    CHILD_CONNECTED.store(true, Ordering::SeqCst);

    // Keep framing outside the JS task. An idle VM may stop polling messages,
    // then acquire a listener after an asynchronous file read. Restarting the
    // dispatcher must not discard a partial frame or an already queued message.
    let (closed, writer_closed) = tokio::sync::oneshot::channel();
    let (tx, rx) = unbounded_channel();
    tokio::spawn(async move {
        tokio::select! {
            _ = read_packets(reader, mode, |packet| {
                let _ = tx.send(packet);
                Ok(())
            }) => {},
            _ = writer_closed => {},
        }
    });

    let rt = lexe_utils::perf::rt_key_for_ctx(ctx);
    let channel = EventLoopRef::new_unreferenced_named(rt, "PipeWrap");
    install_channel(&process, channel_object(ctx, fd, channel.clone())?)?;
    let listeners = Cell::new(0u8);
    let inbox = Rc::new(RefCell::new(Some(rx)));
    process
        .borrow_mut()
        .observe_event_names(ctx, move |ctx, name, added| {
            let bit = match name {
                "message" => 1,
                "disconnect" => 2,
                "internalMessage"=>4,
                _ => return,
            };
            let mask = listeners.get();
            listeners.set(if added { mask | bit } else { mask & !bit });
            if listeners.get() == 0 || !CHILD_CONNECTED.load(Ordering::SeqCst) {
                channel.unreference();
                return;
            }
            channel.reference();
            let Some(mut rx) = inbox.borrow_mut().take() else {
                return;
            };
            let inbox = inbox.clone();
            let channel = channel.clone();
            let ctx_read = ctx.clone();
            ctx.spawn_exit_simple(async move {
                while channel.is_referenced() {
                    tokio::select! {
                        packet = rx.recv() => match packet {
                            Some(pkt) => {
                                if let Err(err) = dispatch_process_message(&ctx_read, pkt).catch(&ctx_read) {
                                    lexe_context::report_callback_error(&ctx_read,err);
                                }
                            }
                            None => {
                                channel.unreference();
                                return child_process_disconnect(ctx_read);
                            }
                        },
                        _ = wait_until_io_unref(channel.clone()) => break,
                    }
                }
                *inbox.borrow_mut() = Some(rx);
                Ok(())
            });
        });
    // An unreferenced channel can still send from pending promise callbacks
    // or beforeExit. Keep the writer out of VM idle and join it at shutdown.
    let writer = tokio::spawn(async move {
        write_packets(writer, writer_rx).await;
        let _ = closed.send(());
    });

    process.set("connected", true)?;
    process.set(
        "send",
        Function::new(ctx.clone(), child_process_send)?.with_name("send")?,
    )?;
    process.set(
        "disconnect",
        Function::new(ctx.clone(), child_process_disconnect)?.with_name("disconnect")?,
    )?;
    Ok(ChildIpc(writer))
}

fn emit_process_disconnect(ctx: &Ctx<'_>) -> Result<()> {
    if !CHILD_CONNECTED.swap(false, Ordering::SeqCst) {
        return Ok(());
    }
    if let Ok(process) = ctx.globals().get::<_, rquickjs::Object>("process") {
        process.set("connected", false)?;
        process.set("channel", Null)?;
        if let Ok(emit) = process.get::<_, Function>("emit") {
            let mut args = rquickjs::function::Args::new(ctx.clone(), 1);
            args.this(process)?;
            args.push_arg("disconnect")?;
            let _ = emit.call_arg::<()>(args);
        }
    }
    Ok(())
}

fn decode_envelope<'js>(
    ctx: &Ctx<'js>,
    peer: &Object<'js>,
    envelope: Envelope,
) -> Result<(&'static str, Vec<Value<'js>>)> {
    let mut value = decode_packet(ctx, envelope.packet)?;
    let mut seq = None;
    if envelope
        .handle
        .as_ref()
        .is_some_and(|h| h.kind == rights::TRANSFER)
    {
        let pair = value
            .as_array()
            .ok_or_else(|| Exception::throw_type(ctx, "Invalid IPC transfer"))?;
        seq = Some(pair.get::<usize>(0)?);
        value = pair.get(1)?;
    }
    let internal = value
        .as_object()
        .and_then(|obj| obj.get::<_, Value>("cmd").ok())
        .and_then(|cmd| cmd.as_string().and_then(|s| s.to_string().ok()))
        .is_some_and(|cmd| cmd.starts_with("NODE_") && cmd.len() > 5);
    let mut args = vec![value];
    if let Some(handle) = envelope.handle {
        if handle.kind == rights::LEASE {
            args.push(
                Class::instance(
                    ctx.clone(),
                    rights::Lease {
                        fd: Some(handle.fd),
                    },
                )?
                .into_inner()
                .into_value(),
            );
            return Ok((
                if internal {
                    "internalMessage"
                } else {
                    "message"
                },
                args,
            ));
        }
        // Each receiver duplicates the descriptor synchronously. The received
        // copy is released here even if the constructor or a listener fails.
        let revive:Function=ctx.eval(r#"(function(kind,fd) {
            if (kind==="socket") return new (require("node:net").Socket)({fd});
            if (kind==="server") return require("node:net").createServer().listen({fd,exclusive:true});
            return require("node:dgram").createSocket(kind).bind({fd,exclusive:true});
        })"#)?;
        let kind = match handle.kind {
            rights::SOCKET | rights::TRANSFER => "socket",
            rights::SERVER => "server",
            rights::UDP4 => "udp4",
            rights::UDP6 => "udp6",
            _ => return Err(Exception::throw_type(ctx, "Unsupported IPC handle")),
        };
        let receiver: Object = revive.call((kind, handle.fd.as_raw_fd()))?;
        if let Some(seq) = seq {
            let ack: Function = ctx.eval(
                r#"(socket,peer,seq)=>socket.once("close",()=>{
                if (peer.connected) peer.send({cmd:"NODE_SOCKET_CLOSED", seq});
            })"#,
            )?;
            ack.call::<_, ()>((receiver.clone(), peer.clone(), seq))?;
        }
        args.push(receiver.into_value());
    }
    Ok((
        if internal {
            "internalMessage"
        } else {
            "message"
        },
        args,
    ))
}

fn dispatch_process_message(ctx: &Ctx<'_>, pkt: Envelope) -> Result<()> {
    let process: Object = ctx.globals().get("process")?;
    let (event, args) = decode_envelope(ctx, &process, pkt)?;
    let emit: Function = process.get("emit")?;
    emit.call::<_, ()>((This(process), event, Rest(args)))
}

fn prepare_handle<'js>(ctx: &Ctx<'js>, obj: &Value<'js>) -> Result<Option<Handle>> {
    let invalid = || {
        throw_coded(
            ctx,
            true,
            "ERR_INVALID_HANDLE_TYPE",
            "This handle type cannot be sent",
        )
    };
    let object = obj.as_object().ok_or_else(invalid)?;
    let key = Symbol::new_global(ctx.clone(), "lexe.ipc.handle")?;
    let info: Value = object.get(key)?;
    let info = info.as_function().ok_or_else(invalid)?;
    let pair: Array = info.call((This(object.clone()),))?;
    let kind = match pair.get::<String>(0)?.as_str() {
        "server" => rights::SERVER,
        "socket" => rights::SOCKET,
        "udp4" => rights::UDP4,
        "udp6" => rights::UDP6,
        "lease" => rights::LEASE,
        _ => return Err(invalid()),
    };
    let value: Value = pair.get(1)?;
    if kind == rights::SOCKET && value.is_undefined() {
        return Ok(None);
    }
    let fd = value.as_int().filter(|n| *n >= 0).ok_or_else(invalid)?;
    Ok(Some(Handle {
        kind,
        fd: lexe_utils::io::duplicate_fd(fd)?,
    }))
}

fn send<'js>(
    ctx: Ctx<'js>,
    peer: Object<'js>,
    writer: Option<IpcWriter>,
    mode: SerializationMode,
    message: Opt<Value<'js>>,
    rest: Rest<Value<'js>>,
) -> Result<bool> {
    let mut args = rest.0;
    let cb = if args.last().is_some_and(Value::is_function) {
        args.pop().and_then(Value::into_function)
    } else {
        None
    };
    let keep_open = match args.get(1) {
        Some(v) if !v.is_undefined() => {
            let options = v.as_object().ok_or_else(|| {
                lexe_utils::error::invalid_arg(&ctx, "options", "object", Some(v))
            })?;
            options
                .get::<_, Value>("keepOpen")?
                .as_bool()
                .unwrap_or(false)
        },
        _ => false,
    };
    let Some(writer) = writer else {
        // A closed channel reports asynchronously even without a callback.
        // Use nextTick so the caller can still attach an error listener.
        let err = throw_coded(&ctx, false, "ERR_IPC_CHANNEL_CLOSED", "Channel closed");
        if !err.is_exception() {
            return Err(err);
        }
        let error = ctx.catch();
        let proc: Object = ctx
            .globals()
            .get(Symbol::new_global(ctx.clone(), "lexe.process")?)?;
        let tick: Function = proc.get("nextTick")?;
        if let Some(cb) = cb {
            tick.call::<_, ()>((cb, error))?;
        } else {
            let bind: Function = ctx.eval("(peer => peer.emit.bind(peer, 'error'))")?;
            let emit: Function = bind.call((peer,))?;
            tick.call::<_, ()>((emit, error))?;
        }
        return Ok(false);
    };
    // Validate the original message before packaging any native handle.
    let message = message
        .0
        .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    if message.is_undefined() {
        return Err(throw_coded(
            &ctx,
            true,
            "ERR_MISSING_ARGS",
            "The \"message\" argument must be specified",
        ));
    }
    if !(message.is_string()
        || message.is_number()
        || message.is_bool()
        || message.is_null()
        || (message.is_object() && !message.is_function()))
    {
        return Err(lexe_utils::error::invalid_arg_with_expectation(
            &ctx,
            "message",
            "one of type string, object, number, or boolean",
            Some(&message),
        ));
    }
    let source = args
        .first()
        .filter(|arg| !arg.is_null() && !arg.is_undefined());
    let mut handle = source
        .map(|obj| prepare_handle(&ctx, obj))
        .transpose()?
        .flatten();
    let release = handle.as_ref().is_some_and(|h| h.kind == rights::SOCKET) && !keep_open;
    let mut seq = None;
    let mut message = message;
    if release
        && source
            .and_then(Value::as_object)
            .is_some_and(|o| o.get::<_, Value>("server").is_ok_and(|s| s.is_object()))
    {
        let next = writer.sequence.fetch_add(1, Ordering::SeqCst);
        let pair = Array::new(ctx.clone())?;
        pair.set(0, next)?;
        pair.set(1, message)?;
        message = pair.into_value();
        seq = Some(next);
        handle.as_mut().unwrap().kind = rights::TRANSFER;
    }
    let packet = encode_packet(&ctx, mode, message)?;
    let (bytes, mut handle) = frame(Envelope { packet, handle })?;
    let control = handle.is_some();
    let pressure = writer.pressure.clone();
    // Try a nonblocking write before returning to JS, as libuv does. Once
    // a frame is queued all later writes follow it, including partial frames.
    let mut start = 0;
    let mut submitted = !writer.tx.is_closed();
    if submitted && writer.queued.load(Ordering::SeqCst) == 0 {
        match rights::try_write(&writer.stream, &bytes, handle.as_ref()) {
            Ok(n) if n > 0 => {
                start = n;
                handle = None;
            },
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) => {},
            _ => submitted = false,
        }
    }
    let blocked = pressure.handles.load(Ordering::SeqCst) != 0;
    let track = control || blocked;
    if control {
        pressure.handles.fetch_add(1, Ordering::SeqCst);
    }
    let ready = !track || pressure.pending.fetch_add(1, Ordering::SeqCst) < 2;
    let mut wait = None;
    let mut queued = writer.queued.load(Ordering::SeqCst);
    if submitted && start < bytes.len() {
        let completion = if cb.is_some() || track {
            let (tx, rx) = tokio::sync::oneshot::channel();
            wait = Some(rx);
            Some(tx)
        } else {
            None
        };
        let size = bytes.len() - start;
        queued = writer.queued.fetch_add(size, Ordering::SeqCst) + size;
        submitted = writer
            .tx
            .send(WriteRequest {
                bytes,
                start,
                handle,
                completion,
                queued: writer.queued.clone(),
            })
            .is_ok();
    }
    if submitted && release {
        if let Some(object) = source.and_then(Value::as_object) {
            let key = Symbol::new_global(ctx.clone(), "lexe.ipc.release")?;
            let detach: Function = object.get(key)?;
            detach.call::<_, ()>((This(object.clone()), peer, Opt(seq)))?;
        }
    }
    if cb.is_some() || track {
        ctx.clone().spawn_exit(async move {
            let ok = match wait {
                Some(wait) => wait.await.unwrap_or(false),
                None => submitted,
            };
            if track {
                pressure.pending.fetch_sub(1, Ordering::SeqCst);
            }
            if control {
                pressure.handles.fetch_sub(1, Ordering::SeqCst);
            }
            let Some(cb) = cb else { return Ok(()) };
            if ok {
                cb.call::<_, ()>((Null,))?;
            } else {
                let err = Exception::from_message(ctx.clone(), "Channel closed")?;
                err.as_object().set("code", "ERR_IPC_CHANNEL_CLOSED")?;
                cb.call::<_, ()>((err,))?;
            }
            Ok(())
        })?;
    }
    Ok(submitted && ready && queued < 128 * 1024)
}

fn encode_packet<'js>(
    ctx: &Ctx<'js>,
    mode: SerializationMode,
    message: Value<'js>,
) -> Result<IpcPacket> {
    match mode {
        SerializationMode::Advanced => {
            let wire = serialize(ctx, message, Opt(None))?;
            if !wire.handles.is_empty() {
                return Err(Exception::throw_message(
                    ctx,
                    "SharedArrayBuffer or native handle cannot be sent across processes",
                ));
            }
            Ok(IpcPacket::Clone(wire))
        },
        SerializationMode::Json => {
            let Some(json_str) = ctx.json_stringify(message)? else {
                return Err(throw_coded(
                    ctx,
                    true,
                    "ERR_INVALID_ARG_TYPE",
                    "Message cannot be serialized to JSON",
                ));
            };
            Ok(IpcPacket::Json(json_str.to_string()?))
        },
    }
}

fn decode_packet<'js>(ctx: &Ctx<'js>, pkt: IpcPacket) -> Result<Value<'js>> {
    match pkt {
        IpcPacket::Clone(wire) => deserialize(ctx, &wire),
        IpcPacket::Json(text) => ctx.json_parse(text.as_str()),
    }
}

fn child_process_send<'js>(
    ctx: Ctx<'js>,
    message: Opt<Value<'js>>,
    rest: Rest<Value<'js>>,
) -> Result<bool> {
    let writer = CHILD_IPC_TX.get().and_then(|m| m.lock().unwrap().clone());
    let peer = ctx.globals().get("process")?;
    send(
        ctx,
        peer,
        writer,
        current_child_serialization(),
        message,
        rest,
    )
}

fn child_process_disconnect<'js>(ctx: Ctx<'js>) -> Result<()> {
    if let Some(slot) = CHILD_IPC_TX.get() {
        slot.lock().unwrap().take();
    }
    emit_process_disconnect(&ctx)
}

pub fn attach_ipc_to_child<'js>(
    ctx: &Ctx<'js>,
    instance: Class<'js, ChildProcess<'js>>,
    stream: UnixStream,
    ipc_loop_ref: Arc<lexe_utils::event_loop::EventLoopRef>,
    serialization: SerializationMode,
) -> Result<()> {
    install_channel(
        &instance,
        channel_object(ctx, stream.as_raw_fd(), ipc_loop_ref.clone())?,
    )?;
    let (read_half, write_half) = stream.into_split();
    let write_half = Arc::new(write_half);
    let (outbound, outbound_rx) = IpcWriter::channel(write_half.clone());

    {
        let mut borrow = instance.borrow_mut();
        borrow.connected = true;
        borrow.serialization = serialization;
        borrow.ipc_outbound = Some(outbound);
        borrow.ipc_loop_ref = Some(ipc_loop_ref.clone());
    }

    let ctx2 = ctx.clone();
    let inst = instance.clone();
    // Node adds IPC methods only to children with a channel.
    instance.set("send", rquickjs::prelude::Func::from(child_send))?;
    instance.set(
        "disconnect",
        rquickjs::prelude::Func::from(child_disconnect),
    )?;
    instance.set("connected", true)?;
    ctx.spawn_exit_simple(async move {
        let result = read_packets(read_half, serialization, |pkt| {
            emit_ipc_message(inst.clone(), &ctx2, pkt)
        })
        .await;
        ipc_loop_ref.unreference();
        let was_connected = {
            let mut b = inst.borrow_mut();
            let prev = b.connected;
            b.connected = false;
            b.ipc_outbound = None;
            prev
        };
        inst.set("channel", Null)?;
        inst.set("connected", false)?;
        if was_connected {
            let _ = ChildProcess::emit_str(inst, &ctx2, "disconnect", vec![], false);
        }
        result
    });

    ctx.spawn_exit_simple(async move {
        write_packets(write_half, outbound_rx).await;
        Ok(())
    });

    Ok(())
}

fn emit_ipc_message<'js>(
    instance: Class<'js, ChildProcess<'js>>,
    ctx: &Ctx<'js>,
    pkt: Envelope,
) -> Result<()> {
    let (event, args) = decode_envelope(ctx, &instance, pkt)?;
    ChildProcess::emit_str(instance, ctx, event, args, false)
}

pub fn child_send<'js>(
    this: This<Class<'js, ChildProcess<'js>>>,
    ctx: Ctx<'js>,
    message: Opt<Value<'js>>,
    rest: Rest<Value<'js>>,
) -> Result<bool> {
    let (outbound, mode) = {
        let borrow = this.borrow();
        (borrow.ipc_outbound.clone(), borrow.serialization)
    };
    send(ctx, this.0.into_inner(), outbound, mode, message, rest)
}

pub fn child_disconnect<'js>(
    this: This<Class<'js, ChildProcess<'js>>>,
    ctx: Ctx<'js>,
) -> Result<()> {
    let was_connected = {
        let mut borrow = this.borrow_mut();
        let prev = borrow.connected;
        borrow.connected = false;
        borrow.ipc_outbound = None;
        if let Some(ipc_ref) = &borrow.ipc_loop_ref {
            ipc_ref.unreference();
        }
        prev
    };
    if !was_connected {
        return Err(throw_coded(
            &ctx,
            false,
            "ERR_IPC_DISCONNECTED",
            "IPC channel is already disconnected",
        ));
    }
    this.set("channel", Null)?;
    this.set("connected", false)?;
    if was_connected {
        ChildProcess::emit_str(this.0, &ctx, "disconnect", vec![], false)?;
    }
    Ok(())
}
