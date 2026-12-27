// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Node-compatible process shutdown: drain the event loop, emit `beforeExit`,
//! drain again, then emit `exit` — the process only leaves through an explicit
//! `process.exit()`/signal default, never through `std::process::exit` here.

use lexe_core::vm::Vm;
#[cfg(not(target_family = "wasm"))]
use lexe_process::lifecycle::emit_os_signal;
use lexe_process::lifecycle::{emit_before_exit, emit_process_exit};
use lexe_utils::{driver_poll, event_loop::quiescence_watch};
use rquickjs::qjs;
#[cfg(not(target_family = "wasm"))]
use rquickjs::Ctx;
use tokio::time::{sleep, Duration};

#[cfg(not(target_family = "wasm"))]
use crate::signal_bridge;

/// Await a preload's evaluation, without waiting for servers and timers
/// it deliberately leaves running. Do not run main after unsettled TLA.
pub async fn finish_preload(vm: &Vm) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let key = vm.js_runtime_key();
    loop {
        let pending = vm
            .ctx
            .with(|ctx| {
                while ctx.execute_pending_job() {}
                Vm::entry_pending(&ctx)
            })
            .await?;
        if !pending {
            return Ok(true);
        }
        if schedule_signals(vm).await? {
            continue;
        }
        poll_drivers(vm).await;
        if !stay_alive(vm, key).await {
            idle_bounded(vm).await?;
            return Ok(!vm.ctx.with(|ctx| Vm::entry_pending(&ctx)).await?);
        }
        idle_until_wake(vm, key).await?;
    }
}

pub async fn run_until_process_exit(
    vm: &Vm,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let rt_key = vm.js_runtime_key();
    lexe_utils::perf::mark_loop_start_once(rt_key);

    loop {
        if schedule_signals(vm).await? {
            continue;
        }

        run_event_loop(vm, rt_key).await?;

        #[cfg(unix)]
        signal_bridge::finish_self_signals().await;
        if schedule_signals(vm).await? {
            continue;
        }

        if stay_alive(vm, rt_key).await {
            continue;
        }

        vm.ctx
            .with(|ctx| {
                if let Err(err) = emit_before_exit(&ctx) {
                    if !err.is_exception() {
                        return Err(err);
                    }
                    let error = ctx.catch();
                    if !lexe_process::dispatch_uncaught_exception(&ctx, error.clone()) {
                        return Err(ctx.throw(error));
                    }
                }
                // A tick or Promise reaction can schedule a referenced handle.
                // A checkpoint alone must not emit beforeExit a second time.
                while ctx.execute_pending_job() {}
                if lexe_utils::event_loop::has_refed_handles(rt_key) {
                    lexe_worker_threads::resume_workers(&ctx);
                }
                Ok::<_, rquickjs::Error>(())
            })
            .await
            .map_err(|e: rquickjs::Error| e.to_string())?;

        // Observe work scheduled by beforeExit before draining it. A
        // referenced timer can finish in one turn, leaving no evidence by
        // the time run_event_loop returns.
        if stay_alive(vm, rt_key).await {
            continue;
        }

        run_event_loop(vm, rt_key).await?;

        #[cfg(unix)]
        signal_bridge::finish_self_signals().await;
        if schedule_signals(vm).await? {
            continue;
        }

        if stay_alive(vm, rt_key).await {
            continue;
        }

        // beforeExit can restart the loop. Once it has settled, neither exit
        // listeners nor finalizer jobs may arm or refresh a timer.
        lexe_utils::event_loop::stop_runtime(rt_key);
        vm.ctx
            .with(|ctx| {
                let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
                lexe_timers::discard_all_timers_on_process_exit(&ctx, rt)
            })
            .await
            .map_err(|e: rquickjs::Error| e.to_string())?;

        run_event_loop(vm, rt_key).await?;
        poll_drivers(vm).await;

        lexe_utils::perf::mark_loop_exit(rt_key);
        vm.ctx
            .with(|ctx| {
                let _active = lexe_utils::perf::ActiveTurnGuard::enter(rt_key);
                if Vm::entry_pending(&ctx)? {
                    let process: rquickjs::Object = ctx.globals().get("process")?;
                    if process
                        .get::<_, Option<rquickjs::Value>>("exitCode")?
                        .is_none()
                    {
                        process.set("exitCode", 13)?;
                        if lexe_process::no_warnings() {
                            return emit_process_exit(&ctx);
                        }
                        let mut line = 0;
                        let ptr = ctx.as_raw().as_ptr();
                        let name = unsafe {
                            rquickjs::Value::from_raw(
                                ctx.clone(),
                                qjs::JS_GetPendingModuleName(ptr, &mut line),
                            )
                        };
                        let location = name
                            .as_string()
                            .and_then(|s| s.to_string().ok())
                            .map(|file| {
                                let url =
                                    lexe_core::modules::module::resolver::path_or_url_to_file_url(
                                        &file,
                                    );
                                let source = if url.ends_with("/[eval1]") {
                                    lexe_process::argv().get(2).cloned()
                                } else {
                                    let path = url::Url::parse(&url)
                                        .ok()
                                        .and_then(|url| url.to_file_path().ok());
                                    path.filter(|p| {
                                        lexe_utils::permissions::has(
                                            "fs.read",
                                            Some(&p.to_string_lossy()),
                                        )
                                    })
                                    .and_then(|p| std::fs::read_to_string(p).ok())
                                };
                                let excerpt = source
                                    .as_deref()
                                    .and_then(|src| {
                                        src.lines().nth(line.saturating_sub(1) as usize)
                                    })
                                    .map_or_else(String::new, |text| {
                                        format!("\n{}", text.chars().take(256).collect::<String>())
                                    });
                                format!(" at {url}:{line}{excerpt}")
                            })
                            .unwrap_or_default();
                        eprintln!("Warning: Detected unsettled top-level await{location}");
                    }
                }
                emit_process_exit(&ctx)
            })
            .await
            .map_err(|e: rquickjs::Error| e.to_string())?;

        break;
    }

    Ok(())
}

/// Let pending JS work run, then poll native drivers.
///
/// `idle` is never cancelled: dropping it mid-poll skips the runtime's pending
/// context cleanup and strands JS values, which later aborts teardown with
/// QuickJS's `gc_obj_list` assertion. It parks while spawned tasks are pending,
/// so the handles that own those tasks release the loop reference when they
/// finish; when they do, the quiescence notify wakes this wait.
async fn run_event_loop(
    vm: &Vm,
    rt_key: usize,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    loop {
        if pending_signal() {
            return Ok(());
        }

        poll_drivers(vm).await;
        if !stay_alive(vm, rt_key).await {
            // Nothing owns pending work any more: take one last bounded turn so
            // already-runnable JS callbacks still execute, then stop.
            idle_bounded(vm).await?;
            poll_drivers(vm).await;
            return Ok(());
        }

        idle_until_wake(vm, rt_key).await?;
        poll_drivers(vm).await;
    }
}

fn pending_signal() -> bool {
    #[cfg(target_family = "wasm")]
    {
        false
    }

    #[cfg(not(target_family = "wasm"))]
    {
        signal_bridge::has_pending_signal()
    }
}

/// Run the loop until it settles or a signal arrives.
///
/// Used only when no handle keeps the loop alive. `idle` is never cancelled:
/// dropping it mid-poll skips the runtime's pending-context cleanup and strands
/// JS values, which later aborts teardown with QuickJS's `gc_obj_list`
/// assertion.
async fn idle_bounded(vm: &Vm) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(target_family = "wasm")]
    {
        vm.idle().await?;
        return Ok(());
    }

    #[cfg(not(target_family = "wasm"))]
    {
        let wake = signal_bridge::wake_handle();
        tokio::select! {
            res = vm.idle() => res?,
            _ = wake.notified() => {},
        }

        Ok(())
    }
}

/// Run the loop while work remains, waking on quiescence or a signal instead of
/// polling, so `idle` is never cancelled mid-flight.
async fn idle_until_wake(
    vm: &Vm,
    rt_key: usize,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let quiescent = quiescence_watch(rt_key);

    #[cfg(target_family = "wasm")]
    {
        let _ = quiescent;
        vm.idle().await?;
        return Ok(());
    }

    #[cfg(not(target_family = "wasm"))]
    {
        if signal_bridge::has_pending_signal() {
            return Ok(());
        }

        let _ = quiescent;
        let wake = signal_bridge::wake_handle();
        tokio::select! {
            res = vm.idle() => res?,
            _ = wake.notified() => {},
            _ = sleep(Duration::from_millis(20)) => {},
        }

        Ok(())
    }
}

/// Only inspect listeners on the JS thread, after idle releases the lock.
async fn schedule_signals(vm: &Vm) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(target_family = "wasm")]
    {
        let _ = vm;
        return Ok(false);
    }

    #[cfg(not(target_family = "wasm"))]
    {
        if !signal_bridge::has_pending_signal() {
            return Ok(false);
        }

        for name in signal_bridge::take_pending_signals() {
            let handled = vm
                .ctx
                .with(|ctx| {
                    #[cfg(feature = "base")]
                    if name == "SIGUSR2" && crate::diagnostics_cli::snapshot_signal() {
                        crate::diagnostics_cli::snapshot(&ctx);
                        return true;
                    }
                    emit_os_signal(&ctx, &name).unwrap_or_else(|err| {
                        report_signal_error(&ctx, err);
                        true
                    })
                })
                .await;
            if !handled && !signal_bridge::ignored_by_default(&name) {
                lexe_process::lifecycle::terminate_by_default(&name);
            }
        }
        Ok(true)
    }
}

#[cfg(not(target_family = "wasm"))]
fn report_signal_error(ctx: &Ctx<'_>, err: rquickjs::Error) {
    let caught = ctx.catch();
    if let Some(exception) = caught.as_exception() {
        eprintln!("{}", exception.message().unwrap_or_default());
        if let Some(stack) = exception.stack() {
            eprintln!("{stack}");
        }
        return;
    }
    let value = caught.as_value();
    let text: std::result::Result<String, rquickjs::Error> = value.get();
    eprintln!("{}", text.unwrap_or_else(|_| format!("{err:?}")));
}

async fn poll_drivers(vm: &Vm) {
    let rt_key = vm.js_runtime_key();
    let _ = vm
        .ctx
        .with(|ctx| {
            let _active = lexe_utils::perf::ActiveTurnGuard::enter(rt_key);
            let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
            lexe_timers::resume_timer_loop_if_idle(&ctx)?;
            driver_poll::poll_native_drivers(rt);
            lexe_utils::perf::flush_pending_gc(&ctx);
            Ok::<_, rquickjs::Error>(())
        })
        .await;
}

async fn stay_alive(vm: &Vm, rt_key: usize) -> bool {
    vm.ctx
        .with(|ctx| {
            let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
            // Signal watchers alone do not keep a Node process alive.
            event_loop_alive(rt_key, rt)
        })
        .await
}

/// Whether the JS loop still has work that must finish before `exit`:
/// live handle references, a referenced timer, or pending native driver work
/// (async work, referenced TSFNs, queued jobs) that runs as spawned tasks.
fn event_loop_alive(rt_key: usize, rt: *mut qjs::JSRuntime) -> bool {
    lexe_utils::event_loop::should_keep_process_alive(rt_key)
        || lexe_timers::keeps_timers_alive(rt)
        || driver_poll::drivers_busy(rt)
}
