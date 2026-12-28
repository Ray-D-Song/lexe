// SPDX-License-Identifier: Apache-2.0
//! Process-wide Chrome Trace Event output. Producers hand owned events to
//! a bounded writer. No JS handles or context-local state cross threads.
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufWriter, Write},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, SyncSender},
        Mutex, OnceLock,
    },
    thread::{self, JoinHandle},
};

pub use serde_json::{json, Value as Json};

use crate::time;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static STATE: OnceLock<Mutex<Registry>> = OnceLock::new();
static SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct Registry {
    // CLI options and multiple Tracing objects can own the same category.
    categories: BTreeMap<String, usize>,
    writer: Option<Writer>,
}

struct Writer {
    send: SyncSender<Option<Json>>,
    thread: JoinHandle<io::Result<()>>,
}

fn state() -> &'static Mutex<Registry> {
    STATE.get_or_init(Default::default)
}

pub fn next_id() -> u64 {
    SEQUENCE.fetch_add(1, Ordering::Relaxed)
}

fn thread_id() -> u64 {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::syscall(libc::SYS_gettid) as u64
    }
    #[cfg(target_os = "macos")]
    unsafe {
        let mut tid = 0;
        libc::pthread_threadid_np(libc::pthread_self(), &mut tid);
        tid
    }
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::System::Threading::GetCurrentThreadId() as u64
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        thread_local! { static ID: u64 = next_id(); }
        ID.with(|id| *id)
    }
}

fn event(cat: &str, name: &str, phase: char, id: Option<u64>, args: Json) -> Json {
    let mut e = json!({
        "pid": std::process::id(),
        "tid": thread_id(),
        "ts": time::monotonic_elapsed_nanos() / 1000,
        "ph": phase,
        "cat": cat,
        "name": name,
        "args": args,
    });
    if let Some(id) = id {
        e["id"] = json!(format!("0x{id:x}"));
    }
    e
}

impl Writer {
    fn open(file: File) -> io::Result<Self> {
        let (send, receive) = mpsc::sync_channel::<Option<Json>>(1024);
        let thread = thread::Builder::new()
            .name("lexe-trace-writer".into())
            .spawn(move || {
                let mut out = BufWriter::with_capacity(64 * 1024, file);
                out.write_all(b"{\"traceEvents\":[")?;
                let worker = event(
                    "__metadata",
                    "thread_name",
                    'M',
                    None,
                    json!({"name":"PlatformWorkerThread", "role":"trace writer"}),
                );
                serde_json::to_writer(&mut out, &worker)?;
                while let Ok(Some(record)) = receive.recv() {
                    out.write_all(b",\n")?;
                    serde_json::to_writer(&mut out, &record)?;
                }
                out.write_all(b"]}\n")?;
                out.flush()
            })?;
        Ok(Self { send, thread })
    }
}

/// Open the sink lazily (also for programmatic tracing). The caller handles
/// permission checks before passing the file and builds metadata outside locks.
pub fn start(file: File, metadata: Json) -> io::Result<()> {
    let mut registry = state().lock().unwrap();
    if registry.writer.is_some() {
        return Ok(());
    }
    let writer = Writer::open(file)?;
    // A fatal exception and several CLI error paths terminate without
    // dropping the main guard. process::exit still runs atexit handlers.
    #[cfg(unix)]
    {
        extern "C" fn flush_at_exit() {
            finish();
        }
        static REGISTER: std::sync::Once = std::sync::Once::new();
        REGISTER.call_once(|| unsafe {
            libc::atexit(flush_at_exit);
        });
    }
    for (name, data) in [
        ("thread_name", json!({"name":"JavaScriptMainThread"})),
        ("process_name", json!({"name":metadata["title"]})),
        ("version", json!({"node":metadata["versions"]["node"]})),
        ("node", json!({"process":metadata})),
    ] {
        let _ = writer
            .send
            .send(Some(event("__metadata", name, 'M', None, data)));
    }
    registry.writer = Some(writer);
    Ok(())
}

pub fn started() -> bool {
    STATE
        .get()
        .is_some_and(|s| s.lock().unwrap().writer.is_some())
}

pub fn set_categories(categories: &[String], enable: bool) {
    let mut registry = state().lock().unwrap();
    for cat in categories {
        if enable {
            *registry.categories.entry(cat.clone()).or_default() += 1;
        } else if let Some(count) = registry.categories.get_mut(cat) {
            *count -= 1;
            if *count == 0 {
                registry.categories.remove(cat);
            }
        }
    }
    ACTIVE.store(!registry.categories.is_empty(), Ordering::Release);
}

pub fn categories() -> Option<String> {
    if !active() {
        return None;
    }
    Some(
        state()
            .lock()
            .unwrap()
            .categories
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(","),
    )
}

#[inline]
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

fn matches(registry: &Registry, group: &str) -> bool {
    group == "__metadata"
        || group
            .split(',')
            .any(|cat| registry.categories.contains_key(cat))
}

#[inline]
pub fn enabled(group: &str) -> bool {
    active() && matches(&state().lock().unwrap(), group)
}

// Do not build diagnostic objects while the registry lock is held.
#[inline]
pub fn emit(group: &str, name: &str, phase: char, id: Option<u64>, args: impl FnOnce() -> Json) {
    record(group, || event(group, name, phase, id, args()));
}

pub fn milestone(name: &str, ms: f64) {
    let group = "node,node.bootstrap";
    record(group, || {
        let mut mark = event(group, name, 'R', None, json!({"engine":"QuickJS"}));
        mark["ts"] = json!((ms * 1000.0) as u64);
        mark
    });
}

#[inline]
fn record(group: &str, build: impl FnOnce() -> Json) {
    if !active() {
        return;
    }
    let send = {
        let registry = state().lock().unwrap();
        if !matches(&registry, group) {
            return;
        }
        let Some(writer) = &registry.writer else {
            return;
        };
        writer.send.clone()
    };
    let _ = send.send(Some(build()));
}

pub fn metadata(kind: &str, name: &str) {
    emit("__metadata", kind, 'M', None, || json!({"name":name}));
}

#[must_use]
pub struct Span {
    group: &'static str,
    name: String,
    id: u64,
}

impl Span {
    pub fn begin(
        group: &'static str,
        name: impl Into<String>,
        data: impl FnOnce() -> Json,
    ) -> Option<Self> {
        if !enabled(group) {
            return None;
        }
        let id = next_id();
        let name = name.into();
        emit(group, &name, 'b', Some(id), data);
        Some(Self { group, name, id })
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        emit(self.group, &self.name, 'e', Some(self.id), || json!({}));
    }
}

/// Lifetime of the environment or a phase of its actual event loop.
#[inline]
pub fn environment(name: &'static str) -> Option<Span> {
    Span::begin("node,node.environment", name, || json!({}))
}

/// Chrome's existing script event vocabulary, with the actual engine
/// recorded explicitly. Never include script contents in the trace.
pub fn script(name: &'static str, file: &str, bytes: usize) -> Option<Span> {
    Span::begin(
        "v8",
        name,
        || json!({"engine":"QuickJS","file":file,"bytes":bytes}),
    )
}

/// Keep the request duration (queue + execution) separate from CPU work
/// on the blocking thread. The spans include only the subsystem, never data.
pub fn spawn_blocking<T: Send + 'static>(
    subsystem: &'static str,
    work: impl FnOnce() -> T + Send + 'static,
) -> impl std::future::Future<Output = Result<T, tokio::task::JoinError>> {
    let request = Span::begin(
        "node,node.threadpoolwork,node.threadpoolwork.async",
        subsystem,
        || json!({}),
    );
    let task = tokio::task::spawn_blocking(move || {
        let _work = Span::begin(
            "node,node.threadpoolwork,node.threadpoolwork.sync",
            subsystem,
            || json!({}),
        );
        work()
    });
    async move {
        let result = task.await;
        drop(request);
        result
    }
}

pub fn finish() {
    let Some(registry) = STATE.get() else { return };
    let writer = {
        let mut registry = registry.lock().unwrap();
        ACTIVE.store(false, Ordering::Release);
        registry.categories.clear();
        registry.writer.take()
    };
    if let Some(writer) = writer {
        let _ = writer.send.send(None);
        match writer.thread.join() {
            Ok(Ok(())) => (),
            Ok(Err(err)) => eprintln!("Unable to write trace events: {err}"),
            Err(_) => eprintln!("Trace event writer stopped unexpectedly"),
        }
    }
}
