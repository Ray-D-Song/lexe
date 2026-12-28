// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Bridge OS signals into named JS process events.
//!
//! Signal streams are polled on a background task, which must never touch
//! QuickJS: `AsyncRuntime::idle` holds the runtime lock while pending. Instead
//! the signal name is queued and the drain loop is woken; [`take_pending_signals`]
//! is then consumed on the JS thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use lexe_utils::driver_poll;
use tokio::sync::{mpsc, Notify};

// A self-directed signal can be sent in the last synchronous turn. Only
// wait for signals with a live OS watcher; registering a listener alone
// must never prevent natural exit. Unix may coalesce identical signals.
#[cfg(unix)]
static WATCHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(unix)]
static SENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(unix)]
fn record_delivery(signal: i32) {
    if let Some(mask) = 1u64.checked_shl(signal as u32) {
        SENT.fetch_or(mask & WATCHED.load(Ordering::Acquire), Ordering::AcqRel);
    }
}

#[cfg(unix)]
pub async fn finish_self_signals() {
    if SENT.load(Ordering::Acquire) == 0 || has_pending_signal() {
        return;
    }
    // A host can block a signal independently of the JS listener. Do not
    // strand process exit in that case.
    if tokio::time::timeout(
        std::time::Duration::from_millis(100),
        SIGNAL_WAKE.notified(),
    )
    .await
    .is_err()
    {
        SENT.store(0, Ordering::Release);
    }
}

static SIGNAL_BRIDGE_STARTED: AtomicBool = AtomicBool::new(false);
static PENDING_SIGNALS: LazyLock<Mutex<VecDeque<String>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));
/// Wakes the drain loop out of `Vm::idle` so a queued signal is dispatched.
static SIGNAL_WAKE: LazyLock<Arc<Notify>> = LazyLock::new(|| Arc::new(Notify::new()));

// Ordinary Unix signals coalesce. Preserve separate diagnostic requests
// issued by the process itself, dispatching via the normal signal listeners.
#[cfg(all(unix, feature = "base"))]
pub fn queue_snapshot_signal() {
    PENDING_SIGNALS.lock().unwrap().push_back("SIGUSR2".into());
    SIGNAL_WAKE.notify_one();
}

/// Notified whenever an OS signal is queued. Permits are retained, so a signal
/// that arrives between loop turns is not lost.
pub fn wake_handle() -> Arc<Notify> {
    SIGNAL_WAKE.clone()
}

/// Whether a signal arrived but has not been dispatched on the JS thread yet.
pub fn has_pending_signal() -> bool {
    !PENDING_SIGNALS.lock().unwrap().is_empty()
}

/// Pop every signal that arrived since the last event-loop turn.
pub fn take_pending_signals() -> Vec<String> {
    let names: Vec<String> = PENDING_SIGNALS.lock().unwrap().drain(..).collect();
    #[cfg(unix)]
    for name in &names {
        if let Some(number) = lexe_utils::signals::signal_from_str(name) {
            SENT.fetch_and(!(1u64 << number), Ordering::AcqRel);
        }
    }
    names
}

// File writes already report EFBIG. Without a handler the kernel can
// terminate the runtime before JavaScript sees that recoverable error.
pub fn ignored_by_default(name: &str) -> bool {
    matches!(name, "SIGWINCH" | "SIGXFSZ")
}

pub async fn install(
    vm: &lexe_core::vm::Vm,
    interactive: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if SIGNAL_BRIDGE_STARTED.swap(true, Ordering::SeqCst) {
        return Ok(());
    }

    let listeners = vm
        .ctx
        .with(|ctx| lexe_process::lifecycle::observe_process_events(&ctx))
        .await
        .map_err(|e| e.to_string())?;
    let rt_addr = vm.js_runtime_key();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();

    tokio::spawn(async move {
        while let Some(name) = rx.recv().await {
            // Read only the mirrored names here. Dispatching handlers must
            // wait for JS, but unhandled signals must also stop tight loops.
            let handled = {
                let names = listeners.read().unwrap();
                names.contains(&name) || names.contains("signal")
            };
            if !handled && !ignored_by_default(&name) {
                lexe_process::lifecycle::terminate_by_default(&name);
            }
            PENDING_SIGNALS.lock().unwrap().push_back(name);
            driver_poll::wake_native_drivers(rt_addr as *mut rquickjs::qjs::JSRuntime);
            SIGNAL_WAKE.notify_one();
        }
    });

    #[cfg(unix)]
    {
        spawn_unix_listeners(tx.clone(), interactive)?;
        lexe_process::observe_self_signals(record_delivery);
    }
    #[cfg(windows)]
    if !interactive {
        spawn_ctrl_c_listener(tx.clone())?;
    }

    Ok(())
}

#[cfg(unix)]
fn spawn_unix_listeners(
    tx: mpsc::UnboundedSender<String>,
    interactive: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tokio::signal::unix::{signal, SignalKind};

    fn forward(
        kind: SignalKind,
        name: &'static str,
        tx: mpsc::UnboundedSender<String>,
    ) -> std::io::Result<()> {
        let mut stream = signal(kind)?;
        if let Some(number) = lexe_utils::signals::signal_from_str(name) {
            WATCHED.fetch_or(1u64 << number, Ordering::Release);
        }
        tokio::spawn(async move {
            while stream.recv().await.is_some() {
                if tx.send(name.into()).is_err() {
                    break;
                }
            }
        });
        Ok(())
    }

    // Register a caught signal (reset by exec) rather than making child
    // programs inherit SIG_IGN. The REPL handles interactive keys itself.
    forward(SignalKind::from_raw(libc::SIGXFSZ), "SIGXFSZ", tx.clone())?;
    if interactive {
        return Ok(());
    }

    // SIGUSR2 is also a user signal when heap snapshots are disabled.
    forward(SignalKind::user_defined2(), "SIGUSR2", tx.clone())?;
    forward(SignalKind::user_defined1(), "SIGUSR1", tx.clone())?;
    forward(SignalKind::interrupt(), "SIGINT", tx.clone())?;
    forward(SignalKind::terminate(), "SIGTERM", tx.clone())?;
    forward(SignalKind::hangup(), "SIGHUP", tx.clone())?;
    forward(SignalKind::window_change(), "SIGWINCH", tx)?;

    Ok(())
}

#[cfg(windows)]
fn spawn_ctrl_c_listener(
    tx: mpsc::UnboundedSender<String>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tokio::spawn(async move {
        loop {
            if tokio::signal::ctrl_c().await.is_err() {
                break;
            }
            if tx.send("SIGINT".into()).is_err() {
                break;
            }
        }
    });
    Ok(())
}
