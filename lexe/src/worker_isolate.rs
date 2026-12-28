// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use lexe_process::lifecycle::WorkerExit;
use std::sync::Arc;

use lexe_core::modules::module::register_worker::{
    set_module_hooks_worker_runner, HookResponse, HooksRequest, ModuleHooksWorkerStart,
};
use lexe_core::vm::{Vm, VmOptions};
use lexe_utils::clone_wire::{deserialize, serialize};
use lexe_utils::error::WorkerError;
use lexe_worker_threads::{
    attach_thread_inbox, set_worker_isolate_runner, set_worker_thread_id, unregister_thread_inbox,
    worker_write_stderr_hook, worker_write_stdout_hook, MainToWorker, WorkerEnvMode,
    WorkerIsolateStart, WorkerToMain,
};
use rquickjs::{prelude::Func, CatchResultExt, Ctx, Function, Object, Promise, TypedArray};

use url::Url;

pub fn register() {
    set_worker_isolate_runner(run_worker_isolate);
    set_module_hooks_worker_runner(run_module_hooks_worker);
}

fn run_worker_isolate(start: WorkerIsolateStart) {
    set_worker_thread_id(start.thread_id);
    let to_main = start.to_main.clone();
    // Creating the I/O driver can fail under descriptor pressure. This
    // belongs to this worker, including in panic=abort release builds.
    let (code, error) = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => {
            #[cfg(feature = "base")]
            let _fds = start
                .track_unmanaged_fds
                .then(lexe_core::modules::fs::fd_sync::track_worker_fds);
            let result = rt
                .block_on(run_worker_isolate_async(start))
                .unwrap_or_else(|message| (1, Some(message)));
            // Release transports and tracked descriptors before parent exit
            // handlers can open a new file or reuse a worker-owned port.
            drop(rt);
            result
        },
        Err(error) => (1, Some(WorkerError::init_failed(error.to_string()))),
    };
    if let Some(message) = error {
        let _ = to_main.send(WorkerToMain::Error(message));
    }
    let _ = to_main.send(WorkerToMain::Exit { code, signal: None });
}

async fn run_worker_isolate_async(
    start: WorkerIsolateStart,
) -> Result<(i32, Option<WorkerError>), WorkerError> {
    lexe_process::set_worker_args(
        start.thread_id,
        start.argv,
        start.exec_argv,
        start.env_flags,
    );
    let mut preloads = Vec::new();
    let mut requires = Vec::new();
    lexe_process::visit_exec_options(|name, value| {
        let Some(value) = value else { return };
        match name {
            "-r" | "--require" => requires.push(value.to_owned()),
            // The CommonJS worker eval path skips module preloads.
            "--import" if !start.eval => preloads.push(value.to_owned()),
            _ => {},
        }
    });
    for specifier in &mut preloads {
        if specifier.starts_with('.') || std::path::Path::new(specifier).is_absolute() {
            let file = std::env::current_dir()
                .map_err(|e| e.to_string())?
                .join(&*specifier);
            *specifier = Url::from_file_path(file)
                .map_err(|_| "Invalid worker preload path".to_string())?
                .to_string();
        }
    }
    let sqlite_enabled = !lexe_process::has_exec_flag("--no-experimental-sqlite");
    let vm_opts = VmOptions {
        sqlite_enabled,
        max_stack_size: start.resource_limits.js_stack_bytes(),
        module_builder: crate::cli_module_builder(
            sqlite_enabled,
            lexe_process::has_exec_flag("--expose-internals"),
        ),
        ..VmOptions::default()
    };
    let vm = Vm::from_options(vm_opts)
        .await
        .map_err(|e| WorkerError::init_failed(e.to_string()))?;

    #[cfg(all(feature = "base", not(target_family = "wasm")))]
    crate::inspector::install(&vm, false, None)
        .await
        .map_err(|e| WorkerError::init_failed(e.to_string()))?;

    #[cfg(not(target_family = "wasm"))]
    vm.ctx
        .with(|ctx| crate::node_cli::initialize_isolate(&ctx, start.thread_id))
        .await
        .map_err(|e| WorkerError::init_failed(e.to_string()))?;

    // The mailbox cannot interrupt synchronous JS or a pending entry module.
    // Monitor the same cancellation request in all three execution phases.
    let mut terminate = start.terminate;
    let bootstrap_cancel = terminate.clone();
    let alive_ref = vm
        .ctx
        .with(|ctx| {
            let rt_ptr = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
            lexe_utils::event_loop::EventLoopRef::new_referenced(
                lexe_utils::event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void),
            )
        })
        .await;

    let rt_key = alive_ref.rt();
    let _ = start
        .performance
        .set(lexe_utils::perf::WorkerPerformance::start(rt_key));
    let tasks = lexe_utils::event_loop::WorkerTasks::new(rt_key);
    let exit = Arc::new(WorkerExit::new(tasks.clone()));
    let init_exit = exit.clone();
    let interrupt = terminate.clone();
    let cancel_tasks = tasks.clone();
    let interrupt_exit = Arc::clone(&exit);
    let init_tasks = tasks.clone();
    vm.runtime
        .set_interrupt_handler(Some(Box::new(move || {
            // Parent termination and process.exit() must both stop the job
            // queue, even while AsyncRuntime::idle still owns the scheduler.
            if *interrupt.borrow() {
                cancel_tasks.stop();
            } else if unsafe { rquickjs::qjs::JS_WorkerHeapExhausted(rt_key as *mut _) } {
                // rt_key is the owner of this synchronous interrupt handler.
                interrupt_exit.out_of_memory();
            }
            cancel_tasks.stopped()
        })))
        .await;
    let to_main_init = start.to_main.clone();
    let mut from_main = start.from_main;
    let thread_id = start.thread_id;
    let env_mode = start.env_mode;
    let piped_stdin = start.piped_stdin;
    let resource_limits = start.resource_limits;
    let thread_inbox = start.thread_inbox;

    let init_result: Result<(), WorkerError> = vm
        .ctx
        .with(move |ctx| {
            if *bootstrap_cancel.borrow() { return Ok(()); }
            let _turn = lexe_utils::perf::ActiveTurnGuard::enter(rt_key);
            let to_main = to_main_init;
            ctx.store_userdata(Arc::clone(&init_exit))
                .map_err(|_| "could not install worker process state".to_string())?;
            ctx.store_userdata(init_tasks)
                .map_err(|_| "could not install worker cancellation state".to_string())?;
            lexe_worker_threads::init(&ctx).map_err(|e| e.to_string())?;
            unsafe {
                let rt = rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
                rquickjs::qjs::JS_SetWorkerId(rt, thread_id);
            }
            attach_thread_inbox(thread_id, thread_inbox);

            let worker_data = deserialize(&ctx, &start.worker_data).map_err(|e| e.to_string())?;
            let env_data = deserialize(&ctx, &start.env_snapshot).map_err(|e| e.to_string())?;
            ctx.globals()
                .set("__lexeWorkerBootstrapData", worker_data)
                .map_err(|e| e.to_string())?;
            ctx.globals()
                .set("__lexeWorkerEnvironmentSnapshot", env_data)
                .map_err(|e| e.to_string())?;

            let rl_obj = Object::new(ctx.clone()).map_err(|e| e.to_string())?;
            rl_obj
                .set(
                    "maxYoungGenerationSizeMb",
                    resource_limits.max_young_generation_size_mb.unwrap_or(16.0),
                )
                .map_err(|e| e.to_string())?;
            rl_obj
                .set(
                    "maxOldGenerationSizeMb",
                    resource_limits.max_old_generation_size_mb.unwrap_or(2048.0),
                )
                .map_err(|e| e.to_string())?;
            rl_obj
                .set(
                    "codeRangeSizeMb",
                    resource_limits.code_range_size_mb.unwrap_or(0.0),
                )
                .map_err(|e| e.to_string())?;
            rl_obj
                .set(
                    "stackSizeMb",
                    resource_limits.stack_size_mb.unwrap_or(4.0),
                )
                .map_err(|e| e.to_string())?;
            ctx.globals()
                .set("__lexeWorkerResourceLimits", rl_obj)
                .map_err(|e| e.to_string())?;

            match env_mode {
                WorkerEnvMode::Shared(shared_map) => {
                    lexe_utils::env_store::replace_env_map(&ctx, shared_map);
                },
                WorkerEnvMode::Snapshot(map) => {
                    lexe_utils::env_store::replace_env_map(
                        &ctx,
                        std::sync::Arc::new(std::sync::RwLock::new(map)),
                    );
                },
            }

            lexe_worker_threads::set_worker_parent_channel(to_main.clone());
            ctx.globals()
                .set(
                    "__lexeWorkerParentPostMessage",
                    Func::from(lexe_worker_threads::worker_parent_post_message_hook),
                )
                .map_err(|e| e.to_string())?;
            ctx.globals()
                .set("__lexeWorkerWriteStdout", Func::from(worker_write_stdout_hook))
                .map_err(|e| e.to_string())?;
            ctx.globals()
                .set("__lexeWorkerWriteStderr", Func::from(worker_write_stderr_hook))
                .map_err(|e| e.to_string())?;

            let stdio_setup = format!(
                r#"
{{
  const loadMod = (id) =>
    typeof require === "function" ? require(id) : process.getBuiltinModule(id);
  const streamMod = loadMod("node:stream");
  function workerOutput(write) {{
    return new streamMod.Writable({{
      write(chunk, _enc, cb) {{
        write(chunk);
        cb();
      }},
    }});
  }}
  Object.defineProperties(process, {{
    stdout: {{ value: workerOutput(globalThis.__lexeWorkerWriteStdout), writable: true, configurable: true }},
    stderr: {{ value: workerOutput(globalThis.__lexeWorkerWriteStderr), writable: true, configurable: true }},
  }});
  const consoleMod = loadMod("node:console");
  globalThis.console = new consoleMod.Console({{ stdout: process.stdout, stderr: process.stderr }});
  if ({piped_stdin}) {{
    const inStream = new streamMod.PassThrough();
    const stdinRef = typeof globalThis.__lexeCreateLoopRefController === "function"
      ? globalThis.__lexeCreateLoopRefController()
      : {{ ref() {{}}, unref() {{}} }};
    stdinRef.ref();
    inStream.once("end", () => queueMicrotask(() => stdinRef.unref()));
    inStream.once("close", () => queueMicrotask(() => stdinRef.unref()));
    globalThis.__lexeWorkerStdinStream = inStream;
    Object.defineProperty(process, "stdin", {{ value: inStream, writable: true, configurable: true }});
  }}
}}
"#,
            );

            if let Some(old_mb) = resource_limits.max_old_generation_size_mb {
                if old_mb >= 0.0 && old_mb.is_finite() {
                    let bytes = (old_mb * 1024.0 * 1024.0) as usize;
                    unsafe {
                        let rt = rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
                        // In QuickJS zero disables the limit. An explicit zero
                        // budget must fail before running the worker entry.
                        if bytes == 0 {
                            return Err(WorkerError::out_of_memory());
                        }
                        if rquickjs::qjs::JS_GetCurrentMallocSize(rt) as usize >= bytes {
                            rquickjs::qjs::JS_RunGC(rt);
                            if rquickjs::qjs::JS_GetCurrentMallocSize(rt) as usize >= bytes {
                                return Err(WorkerError::out_of_memory());
                            }
                        }
                        let interval = resource_limits.max_young_generation_size_mb
                            .filter(|&mb| mb.is_finite() && mb > 0.0)
                            .map_or(0, |mb| (mb * 1024.0 * 1024.0) as usize);
                        rquickjs::qjs::JS_SetWorkerMemoryLimit(rt, bytes as _, interval as _);
                    }
                }
            }

            #[cfg(feature = "base")]
            crate::diagnostics_cli::configure_near_limit(&ctx);
            let set_entry=|name:String| {
                let _=ctx.store_userdata(lexe_core::modules::module::extensions::EntryPath(name));
            };
            let body = if start.eval {
                use lexe_core::modules::module::{extensions::can_parse_eval, ts_strip::strip_file};
                let input = lexe_process::exec_option("--input-type");
                let mode = input.as_deref();
                let mut source = start.script;
                let accepts_types = mode.is_some_and(|t| t.ends_with("-typescript")) ||
                    (mode.is_none() && !lexe_process::has_exec_flag("--no-experimental-strip-types")
                        && !can_parse_eval(&ctx, &source).catch(&ctx)?);
                if accepts_types {
                    source = strip_file(&ctx, "[worker eval]", &source).catch(&ctx)?;
                }
                let module_syntax = !lexe_process::has_exec_flag("--no-experimental-detect-module")
                    && !can_parse_eval(&ctx, &source).catch(&ctx)?;
                if mode.is_some_and(|v| v.starts_with("commonjs"))
                    && module_syntax
                    && source.trim_start().starts_with("import ")
                {
                    Err::<(), _>(rquickjs::Exception::throw_syntax(
                        &ctx, "Cannot use import statement outside a module"
                    )).catch(&ctx)?;
                }
                if mode.map_or(module_syntax, |v| v.starts_with("module")) {
                    let data_url =
                        format!("data:text/javascript;base64,{}", encode_base64(source.as_bytes()));
                    set_entry(data_url.clone());
                    format!("await import({data_url:?});")
                } else {
                    source
                }
            } else if lexe_utils::string::is_data_url(&start.script) {
                set_entry(start.script.clone());
                format!("await import({:?});", start.script)
            } else {
                let script_path = resolve_script(&start.script)?;
                let import_url = Url::from_file_path(&script_path)
                    .map_err(|_| format!("Path is not absolute: {script_path}"))?;
                set_entry(script_path);
                format!("await import({:?});", import_url.as_str())
            };

            let bootstrap = format!(
                r#"
globalThis.workerData = globalThis.__lexeWorkerBootstrapData;
// Install the receiver before advertising readiness. Messages arriving
// before an imported entry attaches a listener stay in the parent queue.
require("node:worker_threads");
if (typeof globalThis.__lexeSetWorkerData === "function") {{
  globalThis.__lexeSetWorkerData(globalThis.workerData);
}}
delete globalThis.__lexeWorkerBootstrapData;
(function () {{
  const snap = globalThis.__lexeWorkerEnvironmentSnapshot;
  if (snap && typeof snap === "object") {{
    globalThis.__lexeWorkerApplyEnvironmentSnapshot(snap);
  }}
  delete globalThis.__lexeWorkerEnvironmentSnapshot;
}})();
{stdio_setup}
for (const key of Object.keys(globalThis)) {{
  if (key === "workerData" || key.startsWith("__lexeWorker"))
    Object.defineProperty(globalThis, key, {{ enumerable: false }});
}}
"#
            );

            ctx.eval::<(), _>(bootstrap).catch(&ctx).map_err(|e| WorkerError::init_failed(e.to_string()))?;

            ctx.eval::<(), _>(include_str!("worker_process.js")).catch(&ctx)?;
            // Report readiness before user code can post a message or exit.
            let _ = to_main.send(WorkerToMain::Online);
            if !requires.is_empty() {
                lexe_core::modules::module::facade::preload(&ctx, &requires).catch(&ctx)?;
            }
            // Keep imports in order. Wait through the same rejection tracker
            // as the CLI so an entry can exchange messages while suspended.
            let mut source = String::new();
            for specifier in preloads {
                source.push_str(&format!("await import({specifier:?});\n"));
            }
            if lexe_process::has_exec_flag("--frozen-intrinsics") {
                source.push_str(include_str!("freeze_intrinsics.js"));
                source.push_str(";\n");
            }
            source.push_str(&body);
            let mut opts = rquickjs::context::EvalOptions::default();
            opts.promise = true;
            opts.filename = Some("[worker eval]".into());
            opts.strict = lexe_process::has_exec_flag("--use-strict");
            let entry = ctx.eval_with_options::<Promise, _>(source, opts).catch(&ctx)?;
            Vm::track_entry(&ctx, entry).catch(&ctx)?;
            Ok(())
        })
        .await;

    // Deliver messages sent during startup after the entry module has had
    // a chance to install its process listeners.
    if init_result.is_ok() && !exit.requested() && !*terminate.borrow() {
        vm.ctx
            .with(|ctx| lexe_worker_threads::start_thread_inbox_pump(&ctx))
            .await;
    }
    // Bootstrap owns a ref only until evaluation finishes. Live timers,
    // message listeners and piped stdin now own their own references.
    alive_ref.unreference();
    if let Err(err) = init_result {
        vm.ctx.with(|ctx| exit.fail(&ctx, err)).await;
    }
    let mut poll_vm = true;
    while !exit.requested() && !*terminate.borrow() {
        tokio::select! {
            biased;
            // The parent only publishes a transition to true. A dropped
            // sender also means this isolate no longer has a parent.
            _ = terminate.changed() => break,
            _ = exit.wait() => break,
            ev = from_main.recv() => {
                if handle_main_event(&vm, ev).await {
                    break;
                }
                poll_vm = true;
            }
            _ = vm.idle(), if poll_vm => {
                if exit.requested() || *terminate.borrow() {
                    break;
                }
                if !lexe_utils::event_loop::has_refed_handles(rt_key) {
                    vm.ctx.with(|ctx| {
                        if let Err(err) = lexe_process::lifecycle::emit_before_exit(&ctx).catch(&ctx) {
                            exit.fail(&ctx, err.into());
                        }
                        while !exit.requested() && ctx.execute_pending_job() {}
                        if lexe_utils::event_loop::has_refed_handles(rt_key) {
                            lexe_worker_threads::resume_workers(&ctx);
                        } else if !exit.requested() && Vm::entry_pending(&ctx).unwrap_or(false) {
                            if let Ok(proc) = ctx.globals().get::<_,Object>("process") {
                                if proc.get::<_,Option<i32>>("exitCode").ok().flatten().is_none() {
                                    let _ = proc.set("exitCode", 13);
                                }
                            }
                        }
                    }).await;
                    if !lexe_utils::event_loop::has_refed_handles(rt_key) {
                        break;
                    }
                    continue;
                }
                poll_vm = false;
            }
            _ = lexe_utils::event_loop::wait_until_io_unref(Arc::clone(&alive_ref)), if !poll_vm => {
                poll_vm = true;
            }
        }
    }
    let terminated = *terminate.borrow() || from_main.is_closed();
    if !terminated && !exit.requested() {
        vm.ctx
            .with(|ctx| {
                let _ = lexe_process::lifecycle::emit_process_exit(&ctx);
            })
            .await;
    }
    let code = if terminated { 1 } else { exit.code() };
    tasks.stop();
    lexe_worker_threads::shutdown_workers();
    drop(alive_ref);

    unregister_thread_inbox(thread_id);
    // Never drive the scheduler after exit. A pending native promise can
    // otherwise block shutdown or call user code after the exit event.
    // rquickjs drops the outstanding futures before freeing the JS runtime.
    vm.ctx
        .with(|ctx| unsafe {
            let rt = rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
            let _ = lexe_timers::discard_all_timers_on_process_exit(&ctx, rt);
            rquickjs::qjs::JS_DiscardPendingJobsForContext(ctx.as_raw().as_ptr());
            rquickjs::qjs::JS_SetWorkerMemoryLimit(rt, 0, 0);
        })
        .await;
    vm.shutdown().await;
    Ok((code, if terminated { None } else { exit.take_error() }))
}

async fn handle_main_event(vm: &Vm, ev: Option<MainToWorker>) -> bool {
    let _turn = lexe_utils::perf::ActiveTurnGuard::enter(vm.js_runtime_key());
    match ev {
        Some(MainToWorker::HeapStatistics { response }) => {
            #[cfg(feature = "base")]
            let result = vm
                .ctx
                .with(|ctx| Ok(Vec::from(lexe_core::modules::v8::heap_statistics(&ctx))))
                .await;
            #[cfg(not(feature = "base"))]
            let result = Err("heap statistics are unavailable in this build".into());
            let _ = response.send(result);
            false
        },
        Some(MainToWorker::HeapSnapshot { filename, response }) => {
            #[cfg(feature = "base")]
            let result = vm
                .ctx
                .with(|ctx| {
                    lexe_core::modules::v8::heap::write_heap_snapshot(
                        ctx.clone(),
                        rquickjs::function::Opt(Some(filename)),
                    )
                    .map_err(|error| {
                        let exception = ctx.catch();
                        format!("{error}: {exception:?}")
                    })
                })
                .await;
            #[cfg(not(feature = "base"))]
            let result = {
                let _ = filename;
                Err("heap snapshots are unavailable in this build".into())
            };
            if let Err(Ok(filename)) = response.send(result) {
                let _ = std::fs::remove_file(filename);
            }
            false
        },
        Some(MainToWorker::Message(wire)) => {
            vm.ctx
                .with(|ctx| {
                    if let Ok(v) = deserialize(&ctx, &wire) {
                        let _ = ctx
                            .globals()
                            .get::<_, Function>("__lexeWorkerDispatchParentMessage")
                            .and_then(|f| f.call::<_, ()>((v,)));
                    }
                })
                .await;
            false
        },
        Some(MainToWorker::EnvPatch { key, value }) => {
            vm.ctx
                .with(|ctx| {
                    if let (Ok(k), Ok(v)) = (deserialize(&ctx, &key), deserialize(&ctx, &value)) {
                        let _ = ctx
                            .globals()
                            .get::<_, Function>("__lexeWorkerApplyEnvPatch")
                            .and_then(|f| f.call::<_, ()>((k, v)));
                    }
                })
                .await;
            false
        },
        Some(MainToWorker::StdinData(bytes)) => {
            vm.ctx
                .with(|ctx| {
                    if let Ok(Some(stream)) = ctx
                        .globals()
                        .get::<_, Option<Object>>("__lexeWorkerStdinStream")
                    {
                        if let Ok(arr) = TypedArray::<u8>::new_copy(ctx.clone(), &bytes) {
                            if let Ok(push_fn) = stream.get::<_, Function>("write") {
                                let _ = push_fn.call::<_, rquickjs::Value>((
                                    rquickjs::prelude::This(stream),
                                    arr.into_value(),
                                ));
                            }
                        }
                    }
                })
                .await;
            false
        },
        Some(MainToWorker::StdinEnd) => {
            vm.ctx
                .with(|ctx| {
                    if let Ok(Some(stream)) = ctx
                        .globals()
                        .get::<_, Option<Object>>("__lexeWorkerStdinStream")
                    {
                        if let Ok(end_fn) = stream.get::<_, Function>("end") {
                            let _ = end_fn
                                .call::<_, rquickjs::Value>((rquickjs::prelude::This(stream),));
                        }
                    }
                })
                .await;
            false
        },
        None => true,
    }
}

fn resolve_script(script: &str) -> Result<String, String> {
    let path = if script.starts_with("file://") {
        Url::parse(script)
            .ok()
            .and_then(|u| u.to_file_path().ok())
            .ok_or_else(|| format!("Invalid worker entry URL: {script}"))?
    } else {
        std::path::absolute(script).map_err(|e| e.to_string())?
    };
    // The worker's entry is its main module. --preserve-symlinks applies
    // to its dependencies and must not change its relative import base.
    let path = if lexe_process::has_exec_flag("--preserve-symlinks-main") {
        path
    } else {
        path.canonicalize().unwrap_or(path)
    };
    let path = path.to_string_lossy();
    #[cfg(windows)]
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    Ok(path.to_string())
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((b1 & 0x0f) << 2) | (b2 >> 6)] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[b2 & 0x3f] as char
        } else {
            '='
        });
    }
    out
}

fn run_module_hooks_worker(start: ModuleHooksWorkerStart) {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt.block_on(run_module_hooks_worker_async(start)),
        Err(error) => {
            let _ = start.ready_tx.send(Err(error.to_string()));
        },
    }
}

async fn run_module_hooks_worker_async(mut start: ModuleHooksWorkerStart) {
    let thread_id = lexe_worker_threads::start_internal_thread();
    let vm_opts = VmOptions {
        module_builder: crate::cli_module_builder(false, false),
        ..VmOptions::default()
    };
    let vm = match Vm::from_options(vm_opts).await {
        Ok(vm) => vm,
        Err(err) => {
            let _ = start.ready_tx.send(Err(err.to_string()));
            return;
        },
    };

    let initial = vm
        .ctx
        .with(|ctx| {
            unsafe {
                rquickjs::qjs::JS_SetWorkerId(
                    rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()),
                    thread_id,
                );
            }
            init_loader_worker(&ctx)
                .catch(&ctx)
                .map_err(|err| err.to_string())
        })
        .await;
    if let Err(error) = initial {
        let _ = start.ready_tx.send(Err(error));
        vm.shutdown().await;
        return;
    }
    let _ = start.ready_tx.send(Ok(()));
    let mut active = false;
    loop {
        let request = tokio::select! {
            item=start.from_main.recv()=>item,
            _=vm.idle(),if active=>{active=false; continue;}
        };
        let Some(HooksRequest::Invoke {
            kind,
            input,
            data,
            reply,
        }) = request
        else {
            break;
        };
        let (done, mut output) = tokio::sync::oneshot::channel();
        let dispatched = vm
            .ctx
            .with(|ctx| {
                let result = deserialize(&ctx, &data)
                    .and_then(|data| dispatch_loader(&ctx, kind, input, data, done));
                result.catch(&ctx).map_err(|e| e.to_string())
            })
            .await;
        let response = if let Err(error) = dispatched {
            HookResponse::Error(error)
        } else {
            // A bare Promise is not an event-loop reference. If idle wins
            // without a callback, propagate a pending import to the caller.
            tokio::select! {
                result=&mut output=>result.unwrap_or(HookResponse::Unsettled),
                _=vm.idle()=>output.try_recv().unwrap_or(HookResponse::Unsettled),
            }
        };
        let _ = reply.send(response);
        active = true;
    }
    // The loader's open ports must not hold the application's shutdown.
    vm.shutdown().await;
}

fn init_loader_worker<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<()> {
    use lexe_core::modules::module::{facade, loader, resolver};
    ctx.globals().prop(
        "__lexeInternalThread",
        rquickjs::object::Property::from(true),
    )?;
    ctx.store_userdata(lexe_core::modules::module::register_worker::InternalLoader)?;
    let mut requires = Vec::new();
    lexe_process::visit_exec_options(|key, value| {
        if let ("-r" | "--require", Some(file)) = (key, value) {
            requires.push(file.to_owned());
        }
    });
    let resolve = Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>,
         specifier: String,
         parent: Option<String>,
         conditions: Option<Vec<String>>|
         -> rquickjs::Result<Object<'js>> {
            let parent = parent.unwrap_or_else(|| resolver::path_or_url_to_file_url(""));
            let url = resolver::default_hook_resolve(&ctx, &specifier, &parent, conditions)?;
            let result = Object::new(ctx)?;
            loader::set_resolve_format(&result, &url, false)?;
            result.set("url", url)?;
            Ok(result)
        },
    )?;
    let factory: Function = ctx.eval(include_str!("async_loader.js"))?;
    let dispatch: Function = factory.call((resolve, Func::from(loader::worker_default_load)))?;
    ctx.globals().prop(
        "__lexeDispatchLoader",
        rquickjs::object::Property::from(dispatch),
    )?;
    facade::preload(ctx, &requires)
}

fn dispatch_loader<'js>(
    ctx: &Ctx<'js>,
    kind: &str,
    input: String,
    data: rquickjs::Value<'js>,
    done: tokio::sync::oneshot::Sender<HookResponse>,
) -> rquickjs::Result<()> {
    use rquickjs::function::Opt;
    let dispatch: Function = ctx.globals().get("__lexeDispatchLoader")?;
    let sender = std::cell::Cell::new(Some(done));
    let complete = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              success: bool,
              value: rquickjs::Value<'js>,
              code: Opt<Option<String>>| {
            if let Some(done) = sender.take() {
                let result = match serialize(&ctx, value.clone(), Opt(None)).catch(&ctx) {
                    Ok(value) => HookResponse::Complete {
                        success,
                        value,
                        code: code.0.flatten(),
                    },
                    Err(err) if !success => {
                        // Symbols, functions and objects containing them cannot
                        // cross a structured clone boundary. Preserve a useful
                        // representation of the originally thrown value.
                        let display = lexe_core::libs::logging::format_values(
                            &ctx,
                            rquickjs::function::Rest(vec![value]),
                            false,
                            false,
                        )
                        .and_then(|s| rquickjs::IntoJs::into_js(s, &ctx))
                        .and_then(|s| serialize(&ctx, s, Opt(None)));
                        match display {
                            Ok(value) => HookResponse::Complete {
                                success: false,
                                value,
                                code: None,
                            },
                            Err(_) => HookResponse::Error(err.to_string()),
                        }
                    },
                    Err(err) => HookResponse::Error(err.to_string()),
                };
                let _ = done.send(result);
            }
        },
    )?;
    dispatch.call((kind, input, data, complete))
}
