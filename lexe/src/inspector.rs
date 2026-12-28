//! A loopback-only CDP endpoint for runtime metadata and memory statistics.
//! An explicit --inspect or inspector.open() binds the listener. There is no
//! remote evaluation, object access, breakpoint or execution control API.
use fastwebsockets::{upgrade, Frame, OpCode, Payload};
use http_body_util::Full;
use hyper::{
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
    Request, Response, StatusCode,
};
use hyper_util::rt::TokioIo;
use lexe_core::{
    modules::inspector::{self, Transport},
    vm::Vm,
};
use lexe_utils::event_loop::{wait_until_io_unref, EventLoopRef};
use rquickjs::Ctx;
use simd_json::prelude::*;
use std::{
    cell::{Cell, RefCell},
    net::Ipv4Addr,
    rc::Rc,
    sync::{mpsc as sync, Arc},
    thread::JoinHandle,
};
use tokio::{
    net::TcpListener,
    sync::{broadcast, mpsc, oneshot, Notify},
};

// AsyncRuntime::idle holds the VM lock across I/O waits. Dispatch to the
// owning JS thread both during normal turns and inside waitForDebugger().
enum Command {
    Resume,
    Heap {
        id: u64,
        usage: bool,
        reply: mpsc::OwnedPermit<String>,
    },
}

struct Inbox {
    commands: sync::Receiver<Command>,
    resumed: Cell<bool>,
}

impl Inbox {
    fn handle(&self, ctx: &Ctx<'_>, command: Command) {
        match command {
            Command::Resume => self.resumed.set(true),
            Command::Heap { id, usage, reply } => {
                let body = if usage {
                    let (heap, buffers) = lexe_utils::sysinfo::heap_usage(ctx);
                    format!(
                        r#"{{"usedSize":{},"totalSize":{},"embedderHeapUsedSize":0,"backingStorageSize":{}}}"#,
                        heap.memory_used_size, heap.malloc_size, buffers
                    )
                } else {
                    ctx.run_gc();
                    "{}".to_string()
                };
                reply.send(format!(r#"{{"id":{id},"result":{body}}}"#));
            },
        }
    }

    fn attach(self: &Rc<Self>, ctx: &Ctx<'_>, wake: Arc<Notify>) {
        let event_loop = EventLoopRef::new_unreferenced(lexe_utils::perf::rt_key_for_ctx(ctx));
        let inbox = Rc::downgrade(self);
        let owner = ctx.clone();
        ctx.spawn(async move {
            loop {
                tokio::select! {
                    _ = wait_until_io_unref(event_loop.clone()) => break,
                    _ = wake.notified() => {
                        let Some(inbox) = inbox.upgrade() else { break; };
                        while let Ok(command) = inbox.commands.try_recv() {
                            inbox.handle(&owner, command);
                        }
                    }
                }
            }
        });
    }
}

#[derive(Clone)]
struct Event {
    runtime: bool,
    message: Arc<str>,
}

struct Target {
    commands: sync::SyncSender<Command>,
    wake: Arc<Notify>,
    id: String,
    address: String,
    url: String,
    notifications: broadcast::Sender<Event>,
}

type Error = Box<dyn std::error::Error + Send + Sync>;

struct Server {
    port: u16,
    target: Arc<Target>,
    inbox: Rc<Inbox>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.target.wake.notify_one();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

struct Controller {
    server: RefCell<Option<Server>>,
}

impl Transport for Controller {
    fn url(&self) -> Option<String> {
        self.server.borrow().as_ref().map(|s| s.target.url.clone())
    }

    fn open(&self, ctx: &Ctx<'_>, port: u16) -> Result<(), String> {
        let mut slot = self.server.borrow_mut();
        if slot.is_some() {
            return Err("Inspector is already activated".into());
        }
        let server = listen(port).map_err(|err| {
            match err.downcast_ref::<std::io::Error>().map(|e| e.kind()) {
                Some(std::io::ErrorKind::AddrInUse) => "address already in use".to_owned(),
                _ => err.to_string(),
            }
        })?;
        server.inbox.attach(ctx, server.target.wake.clone());
        eprintln!("Debugger listening on {}", server.target.url);
        let port = server.port;
        *slot = Some(server);
        drop(slot);
        // With port zero the OS chooses the actual endpoint. Do not hold
        // the controller borrow across a potentially reentrant JS setter.
        ctx.globals()
            .get::<_, rquickjs::Object>("process")
            .and_then(|process| process.set("debugPort", port))
            .map_err(|err| err.to_string())
    }

    fn close(&self) {
        self.server.borrow_mut().take();
    }

    fn wait_for_debugger(&self, ctx: &Ctx<'_>) -> bool {
        let Some(inbox) = self.server.borrow().as_ref().map(|s| s.inbox.clone()) else {
            return false;
        };
        while !inbox.resumed.replace(false) {
            let Ok(command) = inbox.commands.recv() else {
                return false;
            };
            inbox.handle(ctx, command);
        }
        true
    }

    fn publish(&self, runtime: bool, event: String) {
        if let Some(server) = self.server.borrow().as_ref() {
            let _ = server.target.notifications.send(Event {
                runtime,
                message: event.into(),
            });
        }
    }
}

pub async fn install(vm: &Vm, enabled: bool, port: Option<u16>) -> Result<(), Error> {
    vm.ctx
        .with(|ctx| {
            let controller = Controller {
                server: RefCell::new(None),
            };
            if let Some(port) = port {
                ctx.globals()
                    .get::<_, rquickjs::Object>("process")?
                    .set("debugPort", port)?;
            }
            if enabled {
                let port = port.unwrap_or(9229);
                if let Err(err) = controller.open(&ctx, port) {
                    eprintln!("Starting inspector on 127.0.0.1:{port} failed: {err}");
                }
            }
            if controller.url().is_some() {
                let process: rquickjs::Object = ctx.globals().get("process")?;
                process
                    .get::<_, rquickjs::Object>("features")?
                    .set("inspector", true)?;
            }
            inspector::install(&ctx, controller)?;
            #[cfg(unix)]
            {
                use lexe_core::modules::events::EventEmitter;
                use rquickjs::{Class, Function};
                let process = Class::<EventEmitter>::from_value(&ctx.globals().get("process")?)?;
                process
                    .borrow_mut()
                    .observe_event_names(&ctx, |ctx, name, added| {
                        if added && name == "SIGPROF" && inspector::url(ctx.clone()).is_some() {
                            // The event emitter is borrowed until registration returns.
                            // Schedule the warning outside of that borrow.
                            if let Ok(emit) = ctx
                                .globals()
                                .get::<_, rquickjs::Object>("process")
                                .and_then(|p| p.get::<_, Function>("emitWarning"))
                            {
                                let _ = emit
                                    .defer(("process.on(SIGPROF) is reserved while debugging",));
                            }
                        }
                    });
            }
            Ok::<(), rquickjs::Error>(())
        })
        .await?;
    Ok(())
}

fn listen(port: u16) -> Result<Server, Error> {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    listener.set_nonblocking(true)?;
    let bound = listener.local_addr()?;
    let address = bound.to_string();
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let id = format!("{:032x}", u128::from_le_bytes(random));
    let (commands, receiver) = sync::sync_channel(64);
    let target = Arc::new(Target {
        commands,
        wake: Arc::new(Notify::new()),
        url: format!("ws://{address}/{id}"),
        id,
        address,
        notifications: broadcast::channel(64).0,
    });
    let endpoint = target.clone();
    // JS may synchronously wait while holding its VM lock (including on a
    // single-threaded Worker). Run the listener and its sessions independently.
    let (stop, shutdown) = oneshot::channel();
    let (started, ready) = std::sync::mpsc::sync_channel(1);
    let thread = std::thread::Builder::new()
        .name("lexe-inspector".into())
        .spawn(move || {
            let driver = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(driver) => driver,
                Err(err) => {
                    let _ = started.send(Err(err));
                    return;
                },
            };
            driver.block_on(async move {
                let listener = match TcpListener::from_std(listener) {
                    Ok(listener) => listener,
                    Err(err) => {
                        let _ = started.send(Err(err));
                        return;
                    },
                };
                let _ = started.send(Ok(()));
                tokio::select! {
                    _ = shutdown => {},
                    _ = serve(listener, endpoint) => {},
                }
            });
        })?;
    let server = Server {
        port: bound.port(),
        target,
        inbox: Rc::new(Inbox {
            commands: receiver,
            resumed: Cell::new(false),
        }),
        stop: Some(stop),
        thread: Some(thread),
    };
    ready.recv()??;
    Ok(server)
}

async fn serve(listener: TcpListener, target: Arc<Target>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let target = target.clone();
                tokio::spawn(async move {
                    let _ = http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(move |request| http(request, target.clone())),
                        )
                        .with_upgrades()
                        .await;
                });
            },
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
        }
    }
}

async fn http(
    mut request: Request<Incoming>,
    target: Arc<Target>,
) -> Result<Response<Full<Bytes>>, Error> {
    let headers = request.headers();
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let origin = headers.get("origin").map(|v| v.as_bytes());
    if request.method() != hyper::Method::GET
        || (host != target.address && host != target.address.replace("127.0.0.1", "localhost"))
        || !matches!(origin, None | Some(b"devtools://devtools"))
    {
        return Ok(Response::builder()
            .status(StatusCode::FORBIDDEN)
            .body(Full::default())?);
    }
    let path = request.uri().path();
    if path.strip_prefix('/') == Some(target.id.as_str()) && upgrade::is_upgrade_request(&request) {
        let (reply, socket) = upgrade::upgrade(&mut request)?;
        tokio::spawn(async move {
            let _ = session(socket, target).await;
        });
        return Ok(reply.map(|_| Full::default()));
    }
    let body = match path {
        "/json" | "/json/list" => format!(
            r#"[{{"id":"{}","title":"Lexe","type":"node","webSocketDebuggerUrl":"{}"}}]"#,
            target.id, target.url
        ),
        "/json/version" => format!(
            r#"{{"Browser":"Lexe/{}","Protocol-Version":"1.3"}}"#,
            env!("CARGO_PKG_VERSION")
        ),
        _ => {
            return Ok(Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Full::default())?)
        },
    };
    Ok(Response::builder()
        .header("content-type", "application/json")
        .header("cache-control", "no-store")
        .body(Full::new(Bytes::from(body)))?)
}

async fn session(socket: upgrade::UpgradeFut, target: Arc<Target>) -> Result<(), Error> {
    let mut ws = socket.await?;
    ws.set_max_message_size(64 * 1024);
    ws.set_auto_close(false);
    ws.set_auto_pong(false);
    let (mut reader, mut writer) = ws.split(tokio::io::split);
    let mut notifications = target.notifications.subscribe();
    let (responses, mut results) = mpsc::channel::<String>(16);
    let mut runtime_events = false;
    let mut network_events = false;
    loop {
        // Keep a partial read alive across outgoing notifications.
        let mut no_auto_reply = |_| std::future::ready(Ok::<_, std::io::Error>(()));
        let incoming = reader.read_frame(&mut no_auto_reply);
        tokio::pin!(incoming);
        let frame = loop {
            tokio::select! {
                frame = &mut incoming => break frame?,
                Some(body) = results.recv() => {
                    writer.write_frame(Frame::text(Payload::Owned(body.into_bytes()))).await?;
                }
                message = notifications.recv() => {
                    let Ok(event) = message else { continue };
                    if (event.runtime && runtime_events) || (!event.runtime && network_events) {
                        writer.write_frame(Frame::text(Payload::Borrowed(event.message.as_bytes()))).await?;
                    }
                }
            }
        };
        match frame.opcode {
            OpCode::Close => {
                writer.write_frame(Frame::close_raw(frame.payload)).await?;
                return Ok(());
            },
            OpCode::Ping => {
                writer.write_frame(Frame::pong(frame.payload)).await?;
                continue;
            },
            OpCode::Text if frame.fin => (),
            _ => continue,
        }
        let mut payload = frame.payload.to_vec();
        let Ok(request) = simd_json::to_borrowed_value(&mut payload) else {
            continue;
        };
        let Some(id) = request.get("id").and_then(|v| v.as_u64()) else {
            continue;
        };
        let method = request
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let result = match method {
            "Runtime.enable" => {
                if !runtime_events {
                    let event = r#"{"method":"Runtime.executionContextCreated","params":{"context":{"id":1,"name":"Lexe","origin":""}}}"#;
                    writer.write_frame(Frame::text(Payload::Borrowed(event.as_bytes()))).await?;
                }
                runtime_events = true;
                Some("{}".into())
            }
            "Runtime.disable" => { runtime_events = false; Some("{}".into()) }
            "Network.enable" => { network_events = true; Some("{}".into()) }
            "Network.disable" => { network_events = false; Some("{}".into()) }
            "Runtime.runIfWaitingForDebugger" => Some("{}".into()),
            "Runtime.getIsolateId" => Some(format!(r#"{{"id":"{}"}}"#,target.id)),
            "Runtime.getHeapUsage" | "HeapProfiler.collectGarbage" => {
                let reply = responses.clone().try_reserve_owned().map_err(|_| "Too many inspector requests")?;
                target.commands.try_send(Command::Heap {
                    id, usage: method == "Runtime.getHeapUsage", reply,
                }).map_err(|_| "Inspector queue full")?;
                target.wake.notify_one();
                continue;
            }
            "HeapProfiler.enable" | "HeapProfiler.disable" => Some("{}".into()),
            "Schema.getDomains" => Some(r#"{"domains":[{"name":"Runtime","version":"1.3"},{"name":"HeapProfiler","version":"1.3"},{"name":"Network","version":"1.3"}]}"#.into()),
            _ => None,
        };
        let reply = match result {
            Some(body) => format!(r#"{{"id":{id},"result":{body}}}"#),
            None => {
                format!(r#"{{"id":{id},"error":{{"code":-32601,"message":"Unsupported method"}}}}"#)
            },
        };
        writer
            .write_frame(Frame::text(Payload::Owned(reply.into_bytes())))
            .await?;
        if method == "Runtime.runIfWaitingForDebugger" {
            target
                .commands
                .try_send(Command::Resume)
                .map_err(|_| "Inspector queue full")?;
            target.wake.notify_one();
        }
    }
}
