// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Per-`JSRuntime` reference counting for Node-compatible `ref()` / `unref()` handles.
//!
//! When the count reaches zero, registered quiescence notifiers wake so background
//! tasks (sockets, timer loop) can stop blocking `AsyncRuntime::idle()`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use tokio::sync::Notify;

type RtKey = usize;

pub type RuntimeLoopKey = RtKey;

static NEXT_HANDLE_ID: AtomicU64 = AtomicU64::new(1);

/// Installed only on worker contexts. Native jobs must release JS handles
/// before a worker runtime can be destroyed, even with I/O still in flight.
#[derive(Clone, rquickjs::JsLifetime)]
pub struct WorkerTasks {
    rt: RtKey,
    stop: tokio::sync::watch::Sender<bool>,
}

impl WorkerTasks {
    pub fn new(rt: RtKey) -> Self {
        Self {
            rt,
            stop: tokio::sync::watch::Sender::new(false),
        }
    }

    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<bool> {
        self.stop.subscribe()
    }

    pub fn stopped(&self) -> bool {
        *self.stop.borrow()
    }

    pub fn stop(&self) {
        if !self.stopped() {
            stop_runtime(self.rt);
            self.stop.send_replace(true);
        }
    }
}

#[derive(Debug)]
struct RuntimeLoopState {
    stopping: AtomicBool,
    refs: AtomicUsize,
    /// In-flight HTTP request handlers (keeps timer loop polling unref timers).
    http_inflight: AtomicUsize,
    /// Fired whenever `refs` transitions to zero.
    quiescent: Arc<Notify>,
    /// Active referenced handle kinds for `process.getActiveResourcesInfo()`.
    active: Mutex<HashMap<u64, &'static str>>,
}

impl RuntimeLoopState {
    fn alive(&self) -> bool {
        !self.stopping.load(Ordering::Acquire) && self.refs.load(Ordering::Acquire) != 0
    }

    fn new() -> Self {
        Self {
            stopping: AtomicBool::new(false),
            refs: AtomicUsize::new(0),
            http_inflight: AtomicUsize::new(0),
            quiescent: Arc::new(Notify::new()),
            active: Mutex::new(HashMap::new()),
        }
    }
}

static RUNTIMES: LazyLock<Mutex<HashMap<RtKey, Arc<RuntimeLoopState>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn state_for(rt: RtKey) -> Arc<RuntimeLoopState> {
    let mut guard = RUNTIMES.lock().unwrap();
    guard
        .entry(rt)
        .or_insert_with(|| Arc::new(RuntimeLoopState::new()))
        .clone()
}

pub fn unregister_runtime(rt: RtKey) {
    RUNTIMES.lock().unwrap().remove(&rt);
    crate::perf::unregister_runtime(rt);
}

pub fn rt_key_from_ptr(rt: *mut std::ffi::c_void) -> RtKey {
    rt as RtKey
}

type RuntimeCleanupFn = fn(*mut std::ffi::c_void);

fn runtime_cleanups(
) -> &'static std::sync::Mutex<std::collections::HashMap<RtKey, Vec<RuntimeCleanupFn>>> {
    static CLEANUPS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<RtKey, Vec<RuntimeCleanupFn>>>,
    > = std::sync::OnceLock::new();
    CLEANUPS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Register a callback to run with `*mut JSRuntime` just before the runtime shuts down.
pub fn register_runtime_cleanup(rt: RtKey, f: RuntimeCleanupFn) {
    let mut map = runtime_cleanups().lock().unwrap();
    let list = map.entry(rt).or_default();
    if !list.iter().any(|&existing| existing as usize == f as usize) {
        list.push(f);
    }
}

/// Run and remove all registered cleanup callbacks for `rt`.
///
/// # Safety
/// `rt` must be a valid, uniquely-locked `*mut JSRuntime` whose contexts have not been freed yet.
pub unsafe fn run_runtime_cleanups(rt: *mut std::ffi::c_void) {
    let key = rt_key_from_ptr(rt);
    let callbacks = runtime_cleanups().lock().unwrap().remove(&key);
    if let Some(callbacks) = callbacks {
        for cb in callbacks {
            cb(rt);
        }
    }
}

/// Enter terminal shutdown. Cleanup may still run JS but must not restart the loop.
pub fn stop_runtime(rt: RtKey) {
    let state = state_for(rt);
    state.stopping.store(true, Ordering::Release);
    state.quiescent.notify_waiters();
}

pub fn has_refed_handles(rt: RtKey) -> bool {
    state_for(rt).alive()
}

pub fn should_keep_process_alive(rt: RtKey) -> bool {
    has_refed_handles(rt) || has_http_inflight(rt)
}

pub fn has_http_inflight(rt: RtKey) -> bool {
    state_for(rt).http_inflight.load(Ordering::Acquire) > 0
}

/// Keep unref timers running while an HTTP request is in flight. The peer
/// may disconnect at any await point, dropping the entire dispatch future.
#[must_use]
pub fn track_http_request(rt: RtKey) -> impl Drop {
    struct InFlight(RtKey, Arc<RuntimeLoopState>);

    impl Drop for InFlight {
        fn drop(&mut self) {
            self.1.http_inflight.fetch_sub(1, Ordering::AcqRel);
            crate::driver_poll::wake_native_drivers(self.0 as *mut rquickjs::qjs::JSRuntime);
        }
    }

    let state = state_for(rt);
    state.http_inflight.fetch_add(1, Ordering::AcqRel);
    crate::driver_poll::wake_native_drivers(rt as *mut rquickjs::qjs::JSRuntime);
    InFlight(rt, state)
}

/// Whether a handle and the runtime as a whole still require background I/O tasks.
pub fn keeps_event_loop_alive(loop_ref: &EventLoopRef) -> bool {
    loop_ref.state.alive()
}

/// Completes when [`keeps_event_loop_alive`] becomes false for this handle.
pub async fn wait_until_io_unref(loop_ref: Arc<EventLoopRef>) {
    loop {
        let changed = loop_ref.state.quiescent.notified();
        if !keeps_event_loop_alive(&loop_ref) {
            return;
        }
        changed.await;
    }
}

fn increment_ref(state: &RuntimeLoopState, id: u64, kind: &'static str) {
    state.refs.fetch_add(1, Ordering::AcqRel);
    state.active.lock().unwrap().insert(id, kind);
}

fn decrement_ref(state: &RuntimeLoopState, rt: RtKey, id: u64) {
    state.active.lock().unwrap().remove(&id);
    let prev = state
        .refs
        .try_update(Ordering::AcqRel, Ordering::Acquire, |v| {
            Some(v.saturating_sub(1))
        })
        .expect("try_update");
    if prev == 1 {
        state.quiescent.notify_waiters();
        // SAFETY: RtKey is the JSRuntime pointer bitcast from callers.
        crate::driver_poll::wake_native_drivers(rt as *mut rquickjs::qjs::JSRuntime);
    }
}

/// The process module keeps JS owners weakly, outside the shared loop state.
#[derive(rquickjs::JsLifetime)]
pub struct RegisterHandle<'js>(pub rquickjs::Function<'js>);

/// Stable order for both process.getActiveResourcesInfo and _getActiveHandles.
pub fn active_resources(rt: RtKey) -> Vec<(u64, &'static str)> {
    let state = state_for(rt);
    let guard = state.active.lock().unwrap();
    let mut entries: Vec<(u64, &'static str)> = guard.iter().map(|(&id, &k)| (id, k)).collect();
    entries.sort_unstable_by_key(|(id, _)| *id);
    entries
}

/// Shared notify fired when this runtime's ref count hits zero.
pub fn quiescence_watch(rt: RtKey) -> Arc<Notify> {
    state_for(rt).quiescent.clone()
}

/// A single ref/unref handle (timer, socket, message port, …).
#[derive(Debug)]
pub struct EventLoopRef {
    // Keep the original state across teardown. A late drop must not recreate
    // a removed runtime entry or decrement a new runtime at the same address.
    state: Arc<RuntimeLoopState>,
    id: u64,
    rt: RtKey,
    kind: &'static str,
    referenced: AtomicBool,
}

impl EventLoopRef {
    /// Create a handle that starts referenced (increments the runtime ref count).
    pub fn new_referenced(rt: RtKey) -> Arc<Self> {
        Self::new_referenced_named(rt, "Handle")
    }

    /// Create a named handle that starts referenced.
    pub fn new_referenced_named(rt: RtKey, kind: &'static str) -> Arc<Self> {
        let id = NEXT_HANDLE_ID.fetch_add(1, Ordering::Relaxed);
        let state = state_for(rt);
        increment_ref(&state, id, kind);
        Arc::new(Self {
            state,
            id,
            rt,
            kind,
            referenced: AtomicBool::new(true),
        })
    }

    /// Create an unreferenced handle (does not increment the runtime ref count).
    pub fn new_unreferenced(rt: RtKey) -> Arc<Self> {
        Self::new_unreferenced_named(rt, "Handle")
    }

    /// Create a named unreferenced handle.
    pub fn new_unreferenced_named(rt: RtKey, kind: &'static str) -> Arc<Self> {
        let id = NEXT_HANDLE_ID.fetch_add(1, Ordering::Relaxed);
        Arc::new(Self {
            state: state_for(rt),
            id,
            rt,
            kind,
            referenced: AtomicBool::new(false),
        })
    }

    pub fn register_owner(&self, owner: &rquickjs::Object<'_>) -> rquickjs::Result<()> {
        let register = owner
            .ctx()
            .userdata::<RegisterHandle>()
            .map(|r| r.0.clone());
        if let Some(register) = register {
            register.call::<_, ()>((self.id, owner.clone()))?;
        }
        Ok(())
    }

    pub fn is_referenced(&self) -> bool {
        self.referenced.load(Ordering::Acquire)
    }

    pub fn rt(&self) -> RtKey {
        self.rt
    }

    /// Terminal shutdown is different from a temporarily idle loop.
    pub fn is_stopping(&self) -> bool {
        self.state.stopping.load(Ordering::Acquire)
    }

    pub fn reference(&self) {
        if !self.referenced.swap(true, Ordering::AcqRel) {
            increment_ref(&self.state, self.id, self.kind);
        }
    }

    pub fn unreference(&self) {
        if self.referenced.swap(false, Ordering::AcqRel) {
            decrement_ref(&self.state, self.rt, self.id);
        }
    }
}

impl Drop for EventLoopRef {
    fn drop(&mut self) {
        if self.referenced.load(Ordering::Acquire) {
            decrement_ref(&self.state, self.rt, self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_counting_and_quiescence() {
        let rt = 1usize;
        assert!(!has_refed_handles(rt));

        let a = EventLoopRef::new_referenced(rt);
        assert!(has_refed_handles(rt));

        a.unreference();
        assert!(!has_refed_handles(rt));

        a.reference();
        assert!(has_refed_handles(rt));
        drop(a);
        assert!(!has_refed_handles(rt));
    }
}
