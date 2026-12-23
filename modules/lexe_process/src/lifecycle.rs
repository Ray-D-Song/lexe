// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::HashSet,
    sync::{atomic::Ordering, Arc, RwLock},
};

use lexe_events::EventEmitter;

use rquickjs::{
    function::{Args, This},
    Class, Ctx, Function, Object, Result, Value,
};

use crate::{emit_exit, EXIT_CODE};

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
    let code = EXIT_CODE.load(Ordering::Relaxed);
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
    let code = EXIT_CODE.load(Ordering::Relaxed);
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
