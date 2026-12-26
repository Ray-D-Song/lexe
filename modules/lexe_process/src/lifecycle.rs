// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::HashSet,
    sync::{
        atomic::{AtomicBool, AtomicI32, Ordering},
        Arc, Mutex, RwLock,
    },
    task::{Poll, Waker},
};

use lexe_events::EventEmitter;
use lexe_utils::{error::WorkerError, event_loop::WorkerTasks};

use rquickjs::{
    function::{Args, This},
    Class, Ctx, Exception, Function, Object, Result, Value,
};

use crate::{emit_exit, EXIT_CODE};

/// Per-runtime process state. The process-wide exit status belongs to the main
/// runtime only. A worker can request termination even while its entry promise
/// or a referenced timer is keeping its event loop alive.
#[derive(rquickjs::JsLifetime)]
pub struct WorkerExit {
    tasks: WorkerTasks,
    code: AtomicI32,
    requested: AtomicBool,
    wake: Mutex<Option<Waker>>,
    error: Mutex<Option<WorkerError>>,
}

impl WorkerExit {
    pub fn new(tasks: WorkerTasks) -> Self {
        Self {
            tasks,
            code: AtomicI32::new(0),
            requested: AtomicBool::new(false),
            wake: Mutex::new(None),
            error: Mutex::new(None),
        }
    }

    pub fn current(ctx: &Ctx<'_>) -> Option<Arc<Self>> {
        ctx.userdata::<Arc<Self>>().map(|state| state.clone())
    }

    pub fn code(&self) -> i32 {
        self.code.load(Ordering::Relaxed)
    }
    pub fn requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }
    pub fn take_error(&self) -> Option<WorkerError> {
        self.error.lock().unwrap().take()
    }

    pub async fn wait(&self) {
        std::future::poll_fn(|cx| {
            let mut wake = self.wake.lock().unwrap();
            if self.requested() {
                return Poll::Ready(());
            }
            *wake = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }

    fn request(&self, code: i32) -> bool {
        if self.requested.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.code.store(code, Ordering::Relaxed);
        if let Some(waker) = self.wake.lock().unwrap().take() {
            waker.wake();
        }
        true
    }

    pub fn fail(&self, ctx: &Ctx<'_>, message: WorkerError) {
        if self.request(1) {
            *self.error.lock().unwrap() = Some(message);
            // A failed bootstrap can precede the installation of the
            // worker's process state. Never write the host's exit status.
            if !self.tasks.stopped() && Self::current(ctx).is_some() {
                set_exit_code(ctx, Some(1));
                let _ = emit_process_exit(ctx);
            }
            self.tasks.stop();
        }
    }

    pub(crate) fn terminate(&self, ctx: &Ctx<'_>, code: i32, emit: bool) -> Result<()> {
        if self.request(code) && emit {
            let _ = emit_process_exit(ctx);
        }
        // Synchronous exit listeners may run. Stop before the scheduler can
        // poll another native callback or execute a queued promise reaction.
        self.tasks.stop();
        // Unwind the current JS invocation without allowing user catch blocks
        // to resume user code in an isolate that is already exiting.
        let exception = Exception::from_message(ctx.clone(), "Worker exited")?;
        unsafe {
            rquickjs::qjs::JS_SetUncatchableError(
                ctx.as_raw().as_ptr(),
                exception.as_object().as_value().as_raw(),
            )
        };
        Err(exception.throw())
    }
}

// Node exposes a signed int32 exit code, including a distinct unset state.
// Only the final OS exit status is reduced to eight bits.
#[derive(Default, rquickjs::JsLifetime)]
pub(crate) struct ExitStatus(std::cell::Cell<Option<i32>>);

pub(crate) fn exit_code(ctx: &Ctx<'_>) -> Option<i32> {
    ctx.userdata::<ExitStatus>()
        .and_then(|status| status.0.get())
}

pub(crate) fn current_exit_code(ctx: &Ctx<'_>) -> i32 {
    WorkerExit::current(ctx).map_or_else(
        || exit_code(ctx).unwrap_or_default(),
        |worker| worker.code(),
    )
}

pub(crate) fn set_exit_code(ctx: &Ctx<'_>, code: Option<i32>) {
    if let Some(status) = ctx.userdata::<ExitStatus>() {
        status.0.set(code);
    }
    let code = code.unwrap_or_default();
    if let Some(worker) = WorkerExit::current(ctx) {
        worker.code.store(code, Ordering::Relaxed);
    } else {
        EXIT_CODE.store(code as u8, Ordering::Relaxed);
    }
}

pub fn run_finalization_phase<'js>(ctx: &Ctx<'js>, phase: &str) -> Result<()> {
    let process: Object = ctx.globals().get("process")?;
    let hook_fn: Value = ctx.eval(
        r#"(function (proc, phase) {
  const fn = proc[Symbol.for("lexe.runFinalization")];
  if (typeof fn === "function") fn(phase);
})"#,
    )?;
    if let Some(f) = hook_fn.as_function() {
        let _ = f.call::<_, ()>((process, phase));
    }
    Ok(())
}

pub fn emit_before_exit<'js>(ctx: &Ctx<'js>) -> Result<()> {
    let process: Object = ctx.globals().get("process")?;
    let code = current_exit_code(ctx);
    let emit: Function = process.get("emit")?;
    let mut args = Args::new(ctx.clone(), 2);
    args.this(process.clone())?;
    args.push_arg("beforeExit")?;
    args.push_arg(code)?;
    let _ = emit.call_arg::<Value>(args)?;
    run_finalization_phase(ctx, "beforeExit")?;
    Ok(())
}

pub fn emit_process_exit<'js>(ctx: &Ctx<'js>) -> Result<()> {
    let process: Object = ctx.globals().get("process")?;
    let code = current_exit_code(ctx);
    run_finalization_phase(ctx, "exit")?;
    emit_exit(ctx, &process, code)?;
    Ok(())
}

pub fn observe_process_events(ctx: &Ctx<'_>) -> Result<Arc<RwLock<HashSet<String>>>> {
    let process: Class<EventEmitter> = ctx.globals().get("process")?;
    let names = Arc::new(RwLock::new(HashSet::new()));
    let mirror = names.clone();
    process
        .borrow_mut()
        .observe_event_names(ctx, move |_, name, added| {
            let mut names = mirror.write().unwrap();
            if added {
                names.insert(name.to_owned());
            } else {
                names.remove(name);
            }
        });
    Ok(names)
}

/// Deliver the actual signal name on the JS thread, where the listener set
/// is current even if the handler was registered in the preceding callback.
pub fn emit_os_signal<'js>(ctx: &Ctx<'js>, signal_name: &str) -> Result<bool> {
    let process: Object = ctx.globals().get("process")?;
    let emit: Function = process.get("emit")?;
    #[cfg(unix)]
    let number = lexe_utils::signals::signal_from_str(signal_name).unwrap_or_default();
    #[cfg(not(unix))]
    let number = 2; // The Windows bridge forwards Ctrl+C as SIGINT.
    let handled: bool = emit.call((This(process.clone()), signal_name, signal_name, number))?;
    if handled {
        return Ok(true);
    }
    // Compatibility with older Lexe programs forwarding "signal" themselves.
    emit.call((This(process), "signal", signal_name))
}

/// Restore the OS disposition so the parent observes a signal, including
/// when the main JS thread is busy and cannot run another callback.
pub fn terminate_by_default(name: &str) -> ! {
    #[cfg(unix)]
    if let Some(sig) = lexe_utils::signals::signal_from_str(name) {
        // This is a normal Tokio task, never an asynchronous signal handler.
        unsafe {
            if libc::signal(sig, libc::SIG_DFL) != libc::SIG_ERR {
                libc::raise(sig);
            }
        }
        std::process::exit(128 + sig);
    }
    let _ = name;
    std::process::exit(1)
}
