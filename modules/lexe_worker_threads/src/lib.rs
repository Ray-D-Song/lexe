// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

mod broadcast_channel;
mod messages;
mod port_hub;
mod thread_state;

pub use broadcast_channel::BroadcastChannel;
pub use messages::{MainToWorker, WorkerEnvMode, WorkerResourceLimits, WorkerToMain};
pub use thread_state::set_worker_thread_id;

use std::cell::RefCell;
use std::collections::HashMap;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread,
};

use lexe_utils::{
    bytes::ObjectBytes,
    clone_wire::{deserialize, serialize, CloneWirePayload},
    event_loop::{self, wait_until_io_unref, EventLoopRef},
    module::{export_default, ModuleInfo},
    result::ResultExt,
};
use rquickjs::{
    function::Opt,
    module::{Declarations, Exports, ModuleDef},
    prelude::{Func, This},
    CatchResultExt, Class, Coerced, Ctx, Exception, Function, Object, Promise, Result, TypedArray,
    Undefined, Value,
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::{oneshot, watch};

thread_local! {
    static PARENT_TO_MAIN: RefCell<Option<UnboundedSender<WorkerToMain>>> = const { RefCell::new(None) };
}

static NEXT_THREAD_ID: AtomicU64 = AtomicU64::new(1);

pub fn start_internal_thread() -> u64 {
    let id = NEXT_THREAD_ID.fetch_add(1, Ordering::Relaxed);
    set_worker_thread_id(id);
    id
}

use thread_state::{worker_is_main_thread, worker_thread_id};

pub struct WorkerIsolateStart {
    pub thread_id: u64,
    pub performance: Arc<OnceLock<lexe_utils::perf::WorkerPerformance>>,
    pub script: String,
    pub argv: Vec<String>,
    pub exec_argv: Vec<String>,
    pub env_flags: Vec<String>,
    /// When set, `script` is source code to evaluate instead of a file path.
    pub eval: bool,
    pub worker_data: CloneWirePayload,
    pub env_snapshot: CloneWirePayload,
    pub env_mode: WorkerEnvMode,
    pub piped_stdin: bool,
    pub track_unmanaged_fds: bool,
    pub resource_limits: WorkerResourceLimits,
    pub to_main: UnboundedSender<WorkerToMain>,
    pub from_main: UnboundedReceiver<MainToWorker>,
    pub thread_inbox: UnboundedReceiver<ThreadInboxItem>,
    pub terminate: watch::Receiver<bool>,
}

pub struct ThreadInboxItem {
    source_id: u64,
    wire: CloneWirePayload,
    ack: oneshot::Sender<Delivery>,
}

enum Delivery {
    Received,
    NoListener,
    Threw,
}
type ThreadInboxRxSlot = Arc<Mutex<Option<UnboundedReceiver<ThreadInboxItem>>>>;

#[derive(Clone)]
struct ThreadHubEntry {
    tx: UnboundedSender<ThreadInboxItem>,
    rx: ThreadInboxRxSlot,
    pumping: Arc<AtomicBool>,
}

type ThreadHubMap = HashMap<u64, ThreadHubEntry>;

static THREAD_HUB: OnceLock<Mutex<ThreadHubMap>> = OnceLock::new();

fn thread_hub() -> &'static Mutex<ThreadHubMap> {
    THREAD_HUB.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn unregister_thread_inbox(thread_id: u64) {
    thread_hub().lock().unwrap().remove(&thread_id);
}

pub fn attach_thread_inbox(thread_id: u64, rx: UnboundedReceiver<ThreadInboxItem>) {
    if let Some(entry) = thread_hub().lock().unwrap().get(&thread_id) {
        *entry.rx.lock().unwrap() = Some(rx);
    }
}

pub fn start_thread_inbox_pump(ctx: &Ctx<'_>) {
    let thread_id = worker_thread_id();
    let Some(entry) = thread_hub().lock().unwrap().get(&thread_id).cloned() else {
        return;
    };
    if entry.pumping.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(mut rx) = entry.rx.lock().unwrap().take() else {
        entry.pumping.store(false, Ordering::Release);
        return;
    };

    let rt_ptr = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    let loop_ref = EventLoopRef::new_unreferenced(event_loop::rt_key_from_ptr(rt_ptr as *mut _));
    let ctx_clone = ctx.clone();

    ctx.spawn(async move {
        let mut channel_closed = false;
        while !loop_ref.is_stopping() {
            tokio::select! {
                maybe = rx.recv() => {
                    let Some(item) = maybe else {
                        channel_closed = true;
                        break;
                    };
                    dispatch_thread_message(&ctx_clone, item);
                }
                _ = wait_until_io_unref(Arc::clone(&loop_ref)) => {
                    while !loop_ref.is_stopping() {
                        let Ok(item) = rx.try_recv() else { break };
                        dispatch_thread_message(&ctx_clone, item);
                    }
                    break;
                }
            }
        }
        if !channel_closed {
            *entry.rx.lock().unwrap() = Some(rx);
        }
        entry.pumping.store(false, Ordering::Release);
    });
}

fn dispatch_thread_message(ctx: &Ctx<'_>, item: ThreadInboxItem) {
    let result = (|| -> Result<bool> {
        let val = deserialize(ctx, &item.wire)?;
        let process: Object = ctx.globals().get("process")?;
        let emit: Function = process.get("emit")?;
        emit.call((This(process), "workerMessage", val, item.source_id as f64))
    })();
    let _ = item.ack.send(match result {
        Ok(true) => Delivery::Received,
        Ok(false) => Delivery::NoListener,
        Err(err) => {
            if err.is_exception() {
                let _ = ctx.catch();
            }
            Delivery::Threw
        },
    });
}

pub type WorkerIsolateRunner = fn(WorkerIsolateStart);

static WORKER_ISOLATE_RUNNER: OnceLock<WorkerIsolateRunner> = OnceLock::new();

pub fn set_worker_isolate_runner(runner: WorkerIsolateRunner) {
    let _ = WORKER_ISOLATE_RUNNER.set(runner);
}

struct WorkerState {
    to_worker: UnboundedSender<MainToWorker>,
    terminate: watch::Sender<bool>,
    parent_id: u64,
    id: u64,
}

impl WorkerState {
    fn stop(&self) {
        self.terminate.send_replace(true);
        // Waking a blocked Atomics.wait uses only the numeric worker id.
        unsafe { rquickjs::qjs::JS_WakeWorker(self.id) };
    }
}

struct RunningWorker {
    state: Arc<WorkerState>,
    thread: thread::JoinHandle<()>,
}

type WorkerRegistry = Mutex<HashMap<u64, RunningWorker>>;

fn registry() -> &'static WorkerRegistry {
    static WORKERS: OnceLock<WorkerRegistry> = OnceLock::new();
    WORKERS.get_or_init(Mutex::default)
}

fn resolve_worker_filename(ctx: &Ctx<'_>, filename: String) -> Result<String> {
    if lexe_utils::string::is_data_url(&filename) {
        return Ok(filename);
    }
    if let Some(path) = filename.strip_prefix("file://") {
        return Ok(path.to_string());
    }
    let path = PathBuf::from(&filename);
    if path.is_absolute() {
        return Ok(filename);
    }
    let cwd = std::env::current_dir().or_throw(ctx)?;
    Ok(cwd.join(path).to_string_lossy().into_owned())
}

fn transfer_options<'js>(transfer: Opt<Value<'js>>) -> Opt<Object<'js>> {
    match transfer.0 {
        None => Opt(None),
        Some(v) if v.is_null() || v.is_undefined() => Opt(None),
        Some(v) => {
            if let Some(obj) = v.as_object() {
                Opt(Some(obj.clone()))
            } else {
                Opt(None)
            }
        },
    }
}

fn spawn_worker<'js>(
    ctx: Ctx<'js>,
    filename: String,
    options: Object<'js>,
    on_event: Function<'js>,
) -> Result<Object<'js>> {
    lexe_utils::permissions::ensure_worker(&ctx)?;
    let trace_name = if lexe_utils::trace_events::active() {
        Some(
            options
                .get::<_, Option<String>>("name")?
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "WorkerThread".into()),
        )
    } else {
        None
    };
    let runner = WORKER_ISOLATE_RUNNER.get().ok_or_else(|| {
        Exception::throw_type(&ctx, "worker_threads.Worker is unavailable in this build")
    })?;

    // `new Worker(code, { eval: true })` runs the string as the worker script
    // instead of resolving it as a file path.
    let is_eval = options
        .get::<_, Value>("eval")
        .map(|v| v.as_bool().unwrap_or(false))
        .unwrap_or(false);
    let script = if is_eval {
        filename
    } else {
        resolve_worker_filename(&ctx, filename)?
    };
    let mut argv = options
        .get::<_, Option<Vec<String>>>("argv")?
        .unwrap_or_default();
    // Data URL entries have no script path in process.argv.
    if is_eval {
        argv.insert(0, "[worker eval]".into());
    } else if !lexe_utils::string::is_data_url(&script) {
        argv.insert(0, script.clone());
    }
    let exec_argv = options
        .get::<_, Option<Vec<String>>>("execArgv")?
        .unwrap_or_default();
    let env_flags = options
        .get::<_, Option<Vec<String>>>("envFlags")?
        .unwrap_or_else(lexe_process::inherited_env_flags);
    let worker_data: Value = options
        .get("workerData")
        .unwrap_or(Undefined.into_value(ctx.clone()));
    let env_snapshot: Value = match options.get::<_, Value>("lexeEnvironmentSnapshot") {
        Ok(v) => v,
        Err(_) => Object::new(ctx.clone())?.into_value(),
    };
    let worker_transfer = options.get::<_, Object>("lexeWorkerDataTransfer").ok();

    let env_mode = if options.get::<_, bool>("lexeEnvShare").unwrap_or(false) {
        WorkerEnvMode::Shared(lexe_utils::env_store::current_env_map(&ctx))
    } else if let Ok(env_obj) = options.get::<_, Object>("lexeEnvMap") {
        let mut map = HashMap::new();
        for key in env_obj.keys::<String>().flatten() {
            if let Ok(val) = env_obj.get::<&str, Coerced<String>>(key.as_str()) {
                map.insert(key, val.0);
            }
        }
        WorkerEnvMode::Snapshot(map)
    } else {
        WorkerEnvMode::Snapshot(lexe_utils::env_store::snapshot_env_map(&ctx))
    };

    let track_unmanaged_fds = options
        .get::<_, Option<bool>>("trackUnmanagedFds")?
        .unwrap_or(true);
    let piped_stdin = options.get::<_, bool>("stdin").unwrap_or(false);

    let resource_limits = if let Ok(rl_obj) = options.get::<_, Object>("lexeResourceLimits") {
        WorkerResourceLimits {
            max_young_generation_size_mb: rl_obj
                .get::<_, Option<f64>>("maxYoungGenerationSizeMb")
                .ok()
                .flatten(),
            max_old_generation_size_mb: rl_obj
                .get::<_, Option<f64>>("maxOldGenerationSizeMb")
                .ok()
                .flatten(),
            code_range_size_mb: rl_obj
                .get::<_, Option<f64>>("codeRangeSizeMb")
                .ok()
                .flatten(),
            stack_size_mb: rl_obj.get::<_, Option<f64>>("stackSizeMb").ok().flatten(),
        }
    } else {
        WorkerResourceLimits::default()
    };

    let stack_size = resource_limits
        .thread_stack_bytes()
        .ok_or_else(|| lexe_utils::error::out_of_range(&ctx, "worker stackSizeMb is too large"))?;
    let env_wire = serialize(&ctx, env_snapshot, Opt(None))?;
    // Serializing workerData commits transfers, so do all other fallible
    // option conversions first.
    let worker_wire = serialize(&ctx, worker_data, Opt(worker_transfer))?;

    let thread_id = NEXT_THREAD_ID.fetch_add(1, Ordering::Relaxed);
    let (to_main_tx, to_main_rx) = unbounded_channel::<WorkerToMain>();
    let (to_worker_tx, to_worker_rx) = unbounded_channel::<MainToWorker>();
    let (thread_inbox_tx, thread_inbox_rx) = unbounded_channel::<ThreadInboxItem>();
    thread_hub().lock().unwrap().insert(
        thread_id,
        ThreadHubEntry {
            tx: thread_inbox_tx,
            rx: Arc::new(Mutex::new(None)),
            pumping: Arc::new(AtomicBool::new(false)),
        },
    );

    let loop_ref = EventLoopRef::new_referenced(event_loop::rt_key_from_ptr(unsafe {
        rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr())
    }
        as *mut std::ffi::c_void));
    start_thread_inbox_pump(&ctx);
    let (terminate_tx, terminate) = watch::channel(false);
    let state = Arc::new(WorkerState {
        to_worker: to_worker_tx,
        terminate: terminate_tx,
        parent_id: worker_thread_id(),
        id: thread_id,
    });

    let performance = Arc::new(OnceLock::<lexe_utils::perf::WorkerPerformance>::new());
    let reader = performance.clone();
    let thread = thread::Builder::new()
        .name(format!("lexe-worker-{thread_id}"))
        .stack_size(stack_size)
        .spawn({
            let script = script.clone();
            move || {
                if let Some(name) = trace_name {
                    lexe_utils::trace_events::metadata(
                        "thread_name",
                        &format!("[worker {thread_id}] {name}"),
                    );
                }
                runner(WorkerIsolateStart {
                    thread_id,
                    performance,
                    script,
                    eval: is_eval,
                    argv,
                    exec_argv,
                    env_flags,
                    worker_data: worker_wire,
                    env_snapshot: env_wire,
                    env_mode,
                    piped_stdin,
                    track_unmanaged_fds,
                    resource_limits,
                    to_main: to_main_tx,
                    from_main: to_worker_rx,
                    thread_inbox: thread_inbox_rx,
                    terminate,
                });
            }
        })
        .map_err(|error| {
            unregister_thread_inbox(thread_id);
            loop_ref.unreference();
            messaging_error(&ctx, "ERR_WORKER_INIT_FAILED", &error.to_string())
        })?;
    registry().lock().unwrap().insert(
        thread_id,
        RunningWorker {
            state: state.clone(),
            thread,
        },
    );

    let out = Object::new(ctx.clone())?;
    out.set("threadId", thread_id)?;
    out.set(
        "eventLoopStats",
        Func::from(move |ctx: Ctx<'js>| -> Result<_> {
            let (idle, active) = reader
                .get()
                .map(|metrics| metrics.snapshot())
                .unwrap_or_default();
            let sample = Object::new(ctx)?;
            sample.set("idle", idle)?;
            sample.set("active", active)?;
            Ok(sample)
        }),
    )?;

    // A JS Worker can outlive its thread. The mailbox stores the receiver's
    // last waker, which in turn owns the worker's I/O driver. Only the
    // registry and event pump should keep the mailbox alive.
    let handle = Arc::downgrade(&state);
    let state_post = handle.clone();
    out.set(
        "postMessage",
        Func::from(
            move |ctx: Ctx<'js>, data: Value<'js>, transfer: Opt<Value<'js>>| {
                let wire = serialize(&ctx, data, transfer_options(transfer))?;
                if let Some(state) = state_post.upgrade() {
                    let _ = state.to_worker.send(MainToWorker::Message(wire));
                }
                Ok::<(), rquickjs::Error>(())
            },
        ),
    )?;

    let state_stats = handle.clone();
    out.set(
        "getHeapStatistics",
        Func::from(rquickjs::prelude::Async(move |ctx: Ctx<'js>| {
            let worker = state_stats.clone();
            async move {
                let not_running = || {
                    lexe_utils::error::with_code(
                        &ctx,
                        rquickjs::Exception::throw_message(&ctx, "Worker instance not running"),
                        "ERR_WORKER_NOT_RUNNING",
                    )
                };
                let (response, receiver) = tokio::sync::oneshot::channel();
                worker
                    .upgrade()
                    .and_then(|state| {
                        state
                            .to_worker
                            .send(MainToWorker::HeapStatistics { response })
                            .ok()
                    })
                    .ok_or_else(not_running)?;
                let stats = receiver
                    .await
                    .map_err(|_| not_running())?
                    .map_err(|message| rquickjs::Exception::throw_message(&ctx, &message))?;
                let object = Object::new(ctx.clone())?;
                for (name, value) in stats {
                    if name == "does_zap_garbage" {
                        object.set(name, value != 0.0)?;
                    } else {
                        object.set(name, value)?;
                    }
                }
                Ok::<_, rquickjs::Error>(object)
            }
        })),
    )?;

    let state_snapshot = handle.clone();
    out.set(
        "getHeapSnapshot",
        Func::from(rquickjs::prelude::Async(
            move |ctx: Ctx<'js>, filename: String| {
                let worker = state_snapshot.clone();
                async move {
                    let (response, receiver) = tokio::sync::oneshot::channel();
                    let request = MainToWorker::HeapSnapshot { filename, response };
                    worker
                        .upgrade()
                        .and_then(|state| state.to_worker.send(request).ok())
                        .ok_or_else(|| {
                            rquickjs::Exception::throw_message(&ctx, "worker is not running")
                        })?;
                    receiver
                        .await
                        .map_err(|_| {
                            rquickjs::Exception::throw_message(
                                &ctx,
                                "worker exited during heap snapshot",
                            )
                        })?
                        .map_err(|message| rquickjs::Exception::throw_message(&ctx, &message))
                }
            },
        )),
    )?;

    let state_term = handle.clone();
    out.set(
        "terminate",
        Func::from(move || {
            if let Some(state) = state_term.upgrade() {
                state.stop();
            }
        }),
    )?;

    let state_stdin = handle.clone();
    out.set(
        "writeStdin",
        Func::from(move |ctx: Ctx<'js>, chunk: Value<'js>| {
            let bytes = extract_chunk_bytes(&ctx, &chunk)?;
            if let Some(state) = state_stdin.upgrade() {
                let _ = state.to_worker.send(MainToWorker::StdinData(bytes));
            }
            Ok::<(), rquickjs::Error>(())
        }),
    )?;

    out.set(
        "endStdin",
        Func::from(move || {
            if let Some(state) = handle.upgrade() {
                let _ = state.to_worker.send(MainToWorker::StdinEnd);
            }
            Ok::<(), rquickjs::Error>(())
        }),
    )?;

    let usable = Arc::new(AtomicBool::new(true));
    let valid = usable.clone();
    let checked = loop_ref.clone();
    out.set(
        "hasRef",
        Func::from(move |ctx: Ctx<'js>| {
            Ok::<_, rquickjs::Error>(if valid.load(Ordering::Acquire) {
                Value::new_bool(ctx, checked.is_referenced())
            } else {
                Value::new_undefined(ctx)
            })
        }),
    )?;
    let loop_ref_ref = loop_ref.clone();
    out.set(
        "ref",
        Func::from(move |ctx: Ctx<'_>| {
            loop_ref_ref.reference();
            resume_workers(&ctx);
            Ok::<(), rquickjs::Error>(())
        }),
    )?;

    let loop_ref_unref = loop_ref.clone();
    out.set(
        "unref",
        Func::from(move |_ctx: Ctx<'_>| {
            loop_ref_unref.unreference();
            Ok::<(), rquickjs::Error>(())
        }),
    )?;

    let resource = lexe_async_hooks::NativeAsyncResource::new(&ctx, out.clone(), "WORKER")?;
    let pump = WorkerPump {
        receiver: to_main_rx,
        state,
        resource,
        handle: out.clone(),
        on_event,
        loop_ref,
        usable,
    };
    pump.start(ctx);
    Ok(out)
}

// Quiescence and shutdown are different states. Keep the receiver and its
// original event sink while beforeExit has a chance to ref the worker again.
#[derive(rquickjs::JsLifetime, Default)]
struct ParkedWorkers<'js>(std::cell::RefCell<Vec<WorkerPump<'js>>>);

#[derive(rquickjs::JsLifetime)]
struct WorkerPump<'js> {
    receiver: UnboundedReceiver<WorkerToMain>,
    state: Arc<WorkerState>,
    resource: lexe_async_hooks::NativeAsyncResource,
    handle: Object<'js>,
    on_event: Function<'js>,
    loop_ref: Arc<EventLoopRef>,
    usable: Arc<AtomicBool>,
}

pub fn resume_workers(ctx: &Ctx<'_>) {
    let Some(parked) = ctx.userdata::<ParkedWorkers>() else {
        return;
    };
    let tasks = std::mem::take(&mut *parked.0.borrow_mut());
    drop(parked);
    for task in tasks {
        task.start(ctx.clone());
    }
}

impl<'js> WorkerPump<'js> {
    fn start(self, ctx: Ctx<'js>) {
        ctx.spawn(self.run(ctx.clone()));
    }

    fn dispatch(&self, ctx: &Ctx<'js>, event: WorkerToMain) -> Result<()> {
        let _scope = self.resource.enter(ctx, self.handle.clone())?;
        match event {
            WorkerToMain::Exit { code, .. } => self.on_event.call(("exit", code)),
            event => dispatch_worker_event(ctx, &self.on_event, event),
        }
    }

    async fn run(mut self, ctx: Ctx<'js>) {
        let thread_id = self.state.id;
        let code = loop {
            tokio::select! {
                biased;
                _ = wait_until_io_unref(self.loop_ref.clone()) => {
                    if !self.loop_ref.is_stopping() {
                        if let Some(parked) = ctx.userdata::<ParkedWorkers>() {
                            parked.0.borrow_mut().push(self);
                            return;
                        }
                    }
                    self.state.stop();
                    return;
                }
                event = self.receiver.recv() => match event {
                    Some(WorkerToMain::Exit { code, .. }) => break code,
                    None => break 1,
                    Some(event) => {
                        if let Err(err) = self.dispatch(&ctx, event).catch(&ctx) {
                            lexe_context::report_callback_error(&ctx, err);
                        }
                        while !self.loop_ref.is_stopping() && ctx.execute_pending_job() {}
                    }
                },
            }
        };
        unregister_thread_inbox(thread_id);
        registry().lock().unwrap().remove(&thread_id);
        if !self.loop_ref.is_stopping() {
            let event = WorkerToMain::Exit { code, signal: None };
            if let Err(err) = self.dispatch(&ctx, event).catch(&ctx) {
                lexe_context::report_callback_error(&ctx, err);
            }
        }
        self.usable.store(false, Ordering::Release);
        self.loop_ref.unreference();
        self.resource.destroy(&ctx);
    }
}

fn dispatch_worker_event<'js>(
    ctx: &Ctx<'js>,
    sink: &Function<'js>,
    event: WorkerToMain,
) -> Result<()> {
    match event {
        WorkerToMain::Online => sink.call(("online",)),
        WorkerToMain::Message(wire) => sink.call(("message", deserialize(ctx, &wire)?)),
        WorkerToMain::Stdout(bytes) => {
            sink.call(("stdout", TypedArray::<u8>::new_copy(ctx.clone(), &bytes)?))
        },
        WorkerToMain::Stderr(bytes) => {
            sink.call(("stderr", TypedArray::<u8>::new_copy(ctx.clone(), &bytes)?))
        },
        WorkerToMain::Error(error) => sink.call(("error", error.into_exception(ctx)?)),
        WorkerToMain::Exit { .. } => unreachable!(),
    }
}

pub fn set_worker_parent_channel(tx: UnboundedSender<WorkerToMain>) {
    PARENT_TO_MAIN.with(|c| *c.borrow_mut() = Some(tx));
}

/// Stop direct children without polling any more JS callbacks. A worker
/// must finish its own children before reporting exit to its parent.
pub fn shutdown_workers() {
    let parent = worker_thread_id();
    let children: Vec<_> = registry()
        .lock()
        .unwrap()
        .extract_if(|_, child| child.state.parent_id == parent)
        .collect();
    for (_, child) in &children {
        child.state.stop();
    }
    // Never hold the registry lock while a descendant is tearing down.
    // The main process has its own bounded shutdown in the CLI.
    if !worker_is_main_thread() {
        for (id, child) in children {
            let _ = child.thread.join();
            unregister_thread_inbox(id);
        }
    }
}

pub fn worker_parent_post_message_hook<'js>(
    ctx: Ctx<'js>,
    data: Value<'js>,
    transfer: Opt<Value<'js>>,
) -> Result<()> {
    worker_parent_post_message(ctx, data, transfer)
}

fn extract_chunk_bytes<'js>(ctx: &Ctx<'js>, val: &Value<'js>) -> Result<Vec<u8>> {
    if let Some(s) = val.as_string() {
        return Ok(s.to_string()?.into_bytes());
    }
    if let Some(obj) = val.as_object() {
        if let Some(ob) = ObjectBytes::from_array_buffer(obj)? {
            return Ok(ob.as_bytes(ctx)?.to_vec());
        }
    }
    Ok(val.get::<Coerced<String>>()?.0.into_bytes())
}

pub fn worker_write_stdout_hook<'js>(ctx: Ctx<'js>, chunk: Value<'js>) -> Result<()> {
    let bytes = extract_chunk_bytes(&ctx, &chunk)?;
    if let Some(tx) = PARENT_TO_MAIN.with(|c| c.borrow().clone()) {
        let _ = tx.send(WorkerToMain::Stdout(bytes));
    }
    Ok(())
}

pub fn worker_write_stderr_hook<'js>(ctx: Ctx<'js>, chunk: Value<'js>) -> Result<()> {
    let bytes = extract_chunk_bytes(&ctx, &chunk)?;
    if let Some(tx) = PARENT_TO_MAIN.with(|c| c.borrow().clone()) {
        let _ = tx.send(WorkerToMain::Stderr(bytes));
    }
    Ok(())
}

fn messaging_error(ctx: &Ctx<'_>, code: &str, message: &str) -> rquickjs::Error {
    let Ok(err) = Exception::from_message(ctx.clone(), message) else {
        return Exception::throw_message(ctx, message);
    };
    let _ = err.as_object().set("code", code);
    err.throw()
}

fn post_message_to_thread_js<'js>(
    ctx: Ctx<'js>,
    target_id_f: f64,
    value: Value<'js>,
    transfer: Opt<Value<'js>>,
    timeout: Opt<Option<f64>>,
) -> Result<Promise<'js>> {
    let target_id = target_id_f as u64;
    let source_id = worker_thread_id();
    let failed = |ctx: &Ctx<'_>| {
        messaging_error(
            ctx,
            "ERR_WORKER_MESSAGING_FAILED",
            "Target thread could not be reached",
        )
    };
    if target_id == source_id {
        return Err(messaging_error(
            &ctx,
            "ERR_WORKER_MESSAGING_SAME_THREAD",
            "Cannot send a message to the same thread",
        ));
    }
    let entry = thread_hub()
        .lock()
        .unwrap()
        .get(&target_id)
        .cloned()
        .ok_or_else(|| failed(&ctx))?;
    let wire = serialize(&ctx, value, transfer_options(transfer))?;
    let (ack, reply) = oneshot::channel();
    entry
        .tx
        .send(ThreadInboxItem {
            source_id,
            wire,
            ack,
        })
        .map_err(|_| failed(&ctx))?;

    let rt = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    let pending = EventLoopRef::new_referenced(event_loop::rt_key_from_ptr(rt.cast()));
    Promise::wrap_future(&ctx.clone(), async move {
        let delivery = async {
            if let Some(ms) = timeout.0.flatten().filter(|ms| ms.is_finite()) {
                tokio::time::timeout(std::time::Duration::from_millis(ms as u64), reply)
                    .await
                    .map_err(|_| {
                        messaging_error(
                            &ctx,
                            "ERR_WORKER_MESSAGING_TIMEOUT",
                            "Sending a message to another thread timed out",
                        )
                    })
            } else {
                Ok(reply.await)
            }
        };
        tokio::select! {
            result = delivery => match result? {
                Ok(Delivery::Received) => Ok(()),
                Ok(Delivery::Threw) => Err(messaging_error(&ctx, "ERR_WORKER_MESSAGING_ERRORED",
                    "The receiving thread threw an error")),
                _ => Err(failed(&ctx)),
            },
            _ = wait_until_io_unref(pending.clone()) => Err(failed(&ctx)),
        }
    })
}

fn worker_parent_post_message<'js>(
    ctx: Ctx<'js>,
    data: Value<'js>,
    transfer: Opt<Value<'js>>,
) -> Result<()> {
    let tx = PARENT_TO_MAIN
        .with(|c| c.borrow().clone())
        .ok_or_else(|| Exception::throw_type(&ctx, "worker parent IPC is unavailable"))?;
    let wire = serialize(&ctx, data, transfer_options(transfer))?;
    let _ = tx.send(WorkerToMain::Message(wire));
    Ok(())
}

fn worker_broadcast_env<'js>(ctx: Ctx<'js>, key: Value<'js>, value: Value<'js>) -> Result<()> {
    let key_wire = serialize(&ctx, key, Opt(None))?;
    let value_wire = serialize(&ctx, value, Opt(None))?;
    for worker in registry().lock().unwrap().values() {
        let _ = worker.state.to_worker.send(MainToWorker::EnvPatch {
            key: key_wire.clone(),
            value: value_wire.clone(),
        });
    }
    Ok(())
}

pub fn worker_is_main_thread_ctx(_ctx: Ctx<'_>) -> bool {
    worker_is_main_thread()
}

pub fn worker_thread_id_ctx(_ctx: Ctx<'_>) -> u64 {
    worker_thread_id()
}

fn is_untransferable<'js>(ctx: Ctx<'js>, value: Value<'js>) -> Result<bool> {
    lexe_utils::clone::is_marked(&ctx, &value, true)
}

pub fn init(ctx: &Ctx<'_>) -> Result<()> {
    lexe_events::init(ctx)?;
    lexe_exceptions::init(ctx)?;
    port_hub::register_codecs();
    if ctx.userdata::<ParkedWorkers>().is_none() {
        ctx.store_userdata(ParkedWorkers::default())
            .map_err(|_| Exception::throw_message(ctx, "Cannot initialize worker event queue"))?;
    }
    <port_hub::PortSlot as lexe_utils::primordials::Primordial>::init(ctx)?;
    lexe_utils::clone::init_clone_marks(ctx)?;

    let globals = ctx.globals();
    if !globals.contains_key("BroadcastChannel")? {
        Class::<BroadcastChannel>::define(&globals)?;
        BroadcastChannel::install_prototype(ctx, &globals)?;
    }

    globals.set("__lexeMarkObject", Func::from(lexe_utils::clone::mark))?;
    globals.set("__lexeIsUntransferable", Func::from(is_untransferable))?;
    globals.set(
        "__lexeInstallPortCodec",
        Func::from(port_hub::install_codec),
    )?;
    globals.set("__lexePortCreatePair", Func::from(port_hub::create_pair))?;
    globals.set(
        "__lexeReceiveBroadcast",
        Func::from(BroadcastChannel::receive),
    )?;
    globals.set("__lexePortReceive", Func::from(port_hub::receive_message))?;
    globals.set(
        "__lexePortClose",
        Func::from(|id: f64| port_hub::close_port(id as u64)),
    )?;
    globals.set("__lexePortSend", Func::from(port_hub::send_to_peer_js))?;
    globals.set("__lexePortAttach", Func::from(port_hub::attach_port_js))?;
    globals.set("__lexePortDetachSink", Func::from(port_hub::detach_sink_js))?;
    globals.set(
        "__lexeWorkerPostToThread",
        Func::from(post_message_to_thread_js),
    )?;
    if !worker_is_main_thread() && !globals.contains_key("__lexeWorkerStartThreadInbox")? {
        globals.set(
            "__lexeWorkerStartThreadInbox",
            Func::from(|ctx: Ctx<'_>| start_thread_inbox_pump(&ctx)),
        )?;
        // A worker may install a receiver and await its first message during
        // module evaluation. A process listener by itself is unreferenced.
        ctx.eval::<(), _>(
            r#"
            process.on("newListener", name => {
                if (name === "workerMessage") __lexeWorkerStartThreadInbox();
            });
        "#,
        )?;
    }
    if worker_is_main_thread() && !globals.contains_key("__lexeWorkerMainInboxInstalled")? {
        globals.set("__lexeWorkerMainInboxInstalled", true)?;
        let (tx, rx) = unbounded_channel::<ThreadInboxItem>();
        thread_hub().lock().unwrap().insert(
            0,
            ThreadHubEntry {
                tx,
                rx: Arc::new(Mutex::new(Some(rx))),
                pumping: Arc::new(AtomicBool::new(false)),
            },
        );
    }

    globals.set(
        "__lexeWorkerIsMainThread",
        Func::from(worker_is_main_thread_ctx),
    )?;
    globals.set("__lexeWorkerThreadId", Func::from(worker_thread_id_ctx))?;
    globals.set(
        "__lexeParseWorkerOptions",
        Func::from(|text: String| shlex::split(&text)),
    )?;
    globals.set("__lexeWorkerSpawn", Func::from(spawn_worker))?;
    globals.set("__lexeWorkerBroadcastEnv", Func::from(worker_broadcast_env))?;
    // Expose global MessagePort / MessageChannel lazily from node:worker_threads so
    // `globalThis.MessagePort === import("node:worker_threads").MessagePort` while keeping init ordering safe.
    ctx.eval::<(), _>(
        r#"(function() {
  for (const name of ["MessagePort", "MessageChannel"]) {
    if (name in globalThis) continue;
    Object.defineProperty(globalThis, name, {
      configurable: true,
      enumerable: false,
      get() {
        let wt;
        if (typeof process !== "undefined" && typeof process.getBuiltinModule === "function") {
          wt = process.getBuiltinModule("node:worker_threads");
        } else if (typeof require === "function") {
          wt = require("node:worker_threads");
        }
        const val = wt && wt[name];
        if (val !== undefined) {
          Object.defineProperty(globalThis, name, {
            value: val,
            writable: true,
            configurable: true,
            enumerable: false,
          });
        }
        return val;
      },
      set(v) {
        Object.defineProperty(globalThis, name, {
          value: v,
          writable: true,
          configurable: true,
          enumerable: false,
        });
      },
    });
  }
})();"#,
    )?;
    Ok(())
}

pub struct WorkerThreadsModule;

impl ModuleDef for WorkerThreadsModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        export_default(ctx, exports, |_default| Ok(()))?;
        Ok(())
    }
}

impl From<WorkerThreadsModule> for ModuleInfo<WorkerThreadsModule> {
    fn from(val: WorkerThreadsModule) -> Self {
        ModuleInfo {
            name: "lexe:worker_threads",
            module: val,
        }
    }
}
