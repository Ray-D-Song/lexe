// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{env, result::Result as StdResult};

use rquickjs::{
    context::EvalOptions, loader::FileResolver, prelude::Func, AsyncContext, AsyncRuntime,
    CatchResultExt, Ctx, Error, Function, Result, Value,
};

use crate::libs::{
    context::set_spawn_error_handler,
    json,
    logging::print_error_and_exit,
    utils::{
        clone::structured_clone,
        primordials::{BasePrimordials, Primordial},
        time,
    },
};
#[cfg(feature = "async-hooks")]
use crate::modules::async_hooks::promise_hook_tracker;
use crate::modules::{
    data_url::{DataUrlLoader, DataUrlResolver},
    embedded::{loader::EmbeddedLoader, resolver::EmbeddedResolver, BYTECODE_CACHE},
    module_builder::{ModuleBuilder, ModuleBuilderConfig},
    package::{loader::PackageLoader, resolver::PackageResolver},
};
use crate::{environment, http, security};

pub struct Vm {
    pub runtime: AsyncRuntime,
    pub ctx: AsyncContext,
    rt_key: usize,
}

pub struct VmOptions {
    pub module_builder: ModuleBuilder,
    pub sqlite_enabled: bool,
    pub max_stack_size: usize,
    pub gc_threshold_mb: usize,
}

impl Default for VmOptions {
    fn default() -> Self {
        let sqlite_enabled = true;
        let module_builder = ModuleBuilder::with_config(ModuleBuilderConfig { sqlite_enabled })
            .with_global(crate::modules::embedded::init)
            .with_global(crate::builtins_inspect::init)
            .with_module(crate::modules::lexe::hex::LexeHexModule)
            .with_module(crate::modules::lexe::qjs::LexeQjsModule)
            .with_module(crate::modules::lexe::util::LexeUtilModule)
            .with_module(crate::modules::lexe::xml::LexeXmlModule);

        Self {
            module_builder,
            sqlite_enabled,
            max_stack_size: 2 * 1024 * 1024,
            gc_threshold_mb: {
                const DEFAULT_GC_THRESHOLD_MB: usize = 20;

                let gc_threshold_mb: usize = env::var(environment::ENV_LEXE_GC_THRESHOLD_MB)
                    .map(|threshold| threshold.parse().unwrap_or(DEFAULT_GC_THRESHOLD_MB))
                    .unwrap_or(DEFAULT_GC_THRESHOLD_MB);

                gc_threshold_mb * 1024 * 1024
            },
        }
    }
}

impl Vm {
    pub async fn from_options(
        vm_options: VmOptions,
    ) -> StdResult<Self, Box<dyn std::error::Error + Send + Sync>> {
        time::init();
        let node_start_ns = time::monotonic_elapsed_nanos();
        http::init()?;
        security::init()?;

        let mut file_resolver = FileResolver::default();
        let mut paths: Vec<&str> = Vec::with_capacity(10);

        paths.push(".");

        if cfg!(debug_assertions) {
            paths.push("bundle");
        } else {
            paths.push("/opt");
        }

        for path in paths.iter() {
            file_resolver.add_path(*path);
        }

        let (module_resolver, module_loader, mut global_attachment) =
            vm_options.module_builder.build();

        // Public embedded bytecode modules (e.g. stream) must be ModuleNames
        // builtins so require() uses load_via_import instead of disk paths.
        // Keep lexe:* private and out of Module.builtinModules.
        for &name in BYTECODE_CACHE.keys() {
            if name == "test" || name == "test/reporters" {
                global_attachment = global_attachment.add_node_only_name(name);
            } else if !name.starts_with("lexe:") {
                global_attachment = global_attachment.add_name(name);
            }
        }

        let resolver = (
            module_resolver,
            EmbeddedResolver,
            DataUrlResolver,
            PackageResolver,
            file_resolver,
        );
        let loader = (module_loader, EmbeddedLoader, DataUrlLoader, PackageLoader);

        let v8_start_ns = time::monotonic_elapsed_nanos();
        let runtime = AsyncRuntime::new()?;
        runtime.set_max_stack_size(vm_options.max_stack_size).await;
        runtime.set_gc_threshold(vm_options.gc_threshold_mb).await;
        runtime.set_loader(resolver, loader).await;

        let environment_ns = time::monotonic_elapsed_nanos();
        let ctx = AsyncContext::full(&runtime).await?;
        let (rt_key, initialized) = ctx
            .with(|ctx| {
                let rt = unsafe {
                    let rt = rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
                    lexe_utils::shared_array_buffer::install_on_runtime(rt);
                    rquickjs::qjs::JS_SetCanBlock(rt, true);
                    lexe_utils::perf::install_gc_hook(rt);
                    rt
                };
                let initialized = (|| {
                    BasePrimordials::init(&ctx)?;
                    lexe_utils::atomics::install(&ctx)?;
                    global_attachment.attach(&ctx)?;
                    self::init(&ctx)?;
                    #[cfg(feature = "process")]
                    unsafe {
                        rquickjs::qjs::JS_SetMultipleResolveHandler(
                            ctx.as_raw().as_ptr(),
                            Some(multiple_resolve),
                        );
                        rquickjs::qjs::JS_SetJobErrorHandler(
                            ctx.as_raw().as_ptr(),
                            Some(job_error),
                        );
                    }
                    let bootstrap_complete_ns = time::monotonic_elapsed_nanos();
                    lexe_utils::perf::set_boot_milestones(
                        rt as usize,
                        node_start_ns,
                        v8_start_ns,
                        environment_ns,
                        bootstrap_complete_ns,
                    );
                    Ok(())
                })()
                .catch(&ctx)
                .map_err(|err| err.to_string());
                (
                    lexe_utils::event_loop::rt_key_from_ptr(rt.cast()),
                    initialized,
                )
            })
            .await;
        // A worker shares its host process. A partially initialized VM must
        // release its runtime roots and return the bootstrap error to the caller.
        if let Err(message) = initialized {
            Vm {
                runtime,
                ctx,
                rt_key,
            }
            .shutdown()
            .await;
            return Err(message.into());
        }

        // Always register the Promise hook when async-hooks is built in.
        // The hook fast-paths when no AsyncLocalStorage consumers or enabled
        // createHook() instances exist.
        #[cfg(feature = "async-hooks")]
        runtime.set_promise_hook(Some(promise_hook_tracker())).await;

        // Initialize before loading user modules: require() can hold a
        // userdata borrow while its module creates a rejected Promise.
        ctx.with(|ctx| rejection_tracker_cache(&ctx).map(|_| ()))
            .await?;
        runtime
            .set_host_promise_rejection_tracker(Some(Box::new(
                |ctx, promise, reason, is_handled| {
                    // Leave room for a Rust -> JS -> Rust round trip, even when
                    // the rejection itself was caused by JS stack exhaustion.
                    let rt = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
                    if !unsafe { rquickjs::qjs::JS_HasStackSpace(rt, 16 * 1024) } {
                        if !is_handled {
                            eprintln!("Exception in PromiseRejectCallback:\nRangeError: Maximum call stack size exceeded");
                        }
                        return;
                    }
                    if let Err(err) = track_promise_rejection(ctx.clone(), promise, reason, is_handled) {
                        // A deeply recursive async call can exhaust the stack in the
                        // tracker. Consume only its failure, leaving the rejected
                        // promise and its reason intact for the caller.
                        if err.is_exception() {
                            let thrown = ctx.catch();
                            let message = thrown.as_exception().and_then(|e| e.message());
                            if ctx.has_exception() {
                                ctx.catch();
                            }
                            eprintln!("Exception in PromiseRejectCallback:\n{}", message.as_deref().unwrap_or("unknown exception"));
                        } else {
                            eprintln!("Exception in PromiseRejectCallback:\n{err}");
                        }
                    }
                },
            )))
            .await;

        Ok(Vm {
            runtime,
            ctx,
            rt_key,
        })
    }

    pub fn js_runtime_key(&self) -> usize {
        self.rt_key
    }

    pub async fn new() -> StdResult<Self, Box<dyn std::error::Error + Send + Sync>> {
        let vm = Self::from_options(VmOptions::default()).await?;
        Ok(vm)
    }

    pub async fn run_with<F>(&self, f: F)
    where
        F: for<'js> FnOnce(&Ctx<'js>) -> Result<()> + std::marker::Send,
    {
        let rt_key = self.rt_key;
        self.ctx
            .with(|ctx| {
                let _active = lexe_utils::perf::ActiveTurnGuard::enter(rt_key);
                if let Err(err) = f(&ctx).catch(&ctx) {
                    handle_uncaught_error(&ctx, err);
                }
            })
            .await;
    }

    pub async fn run<S: Into<Vec<u8>> + Send>(&self, source: S, strict: bool, global: bool) {
        self.run_with(|ctx| {
            let mut options = EvalOptions::default();
            options.strict = strict;
            options.promise = true;
            options.global = global;
            let res = ctx.eval_with_options::<Value, _>(source, options)?;
            if res.is_promise() {
                rejection_tracker_cache(ctx)?.entry.call::<_, ()>((res,))?;
            }
            Ok::<_, Error>(())
        })
        .await;
    }

    /// Determine the grammar without executing user code. Explicit input
    /// types win even when the other grammar would parse successfully.
    pub async fn eval_input(&self, source: &str, mode: Option<&str>, print: bool, stdin: bool) {
        fn evaluate<'js>(ctx: Ctx<'js>, source: String, stdin: bool) -> Result<Value<'js>> {
            let mut options = EvalOptions::default();
            options.filename = Some(if stdin { "[stdin]" } else { "[eval]" }.to_owned());
            options.global = true;
            options.strict = false;
            #[cfg(feature = "process")]
            {
                options.strict = crate::modules::process::has_exec_flag("--use-strict");
            }
            let _event = lexe_utils::trace_events::script(
                "V8.Execute",
                if stdin { "[stdin]" } else { "[eval]" },
                source.len(),
            );
            ctx.eval_with_options(source, options)
        }
        self.run_with(|ctx| {
            let filename = if stdin { "[stdin]" } else { "[eval]" };
            let (prepared, esm) =
                lexe_modules::module::ts_strip::prepare_eval(ctx, filename, source, mode)?;
            let source = prepared.as_ref();
            if esm {
                if print {
                    let err = rquickjs::Exception::from_message(
                        ctx.clone(),
                        "--print cannot be used with ESM input",
                    )?;
                    err.set("code", "ERR_EVAL_ESM_CANNOT_PRINT")?;
                    return Err(ctx.throw(err.into_value()));
                }
                if !stdin {
                    let install: Function = ctx.eval(include_str!("eval_globals.js"))?;
                    install.call::<_, ()>((rquickjs::Null, source, print))?;
                }
                let path = std::env::current_dir()
                    .unwrap_or_else(|_| std::path::PathBuf::from("."))
                    .join("[eval1]");
                let url = lexe_modules::module::resolver::path_or_url_to_file_url(
                    &path.to_string_lossy(),
                );
                let module = lexe_modules::module::compile_cache::declare_user_esm(
                    ctx,
                    &url,
                    source.as_bytes(),
                )?;
                let meta = module.meta()?;
                lexe_modules::module::resolver::populate_import_meta(ctx, &meta, &url)?;
                meta.set("main", true)?;
                let (_, promise) = module.eval()?;
                Self::track_entry(ctx, promise)
            } else if stdin && !print {
                evaluate(ctx.clone(), source.to_owned(), true)?;
                Ok(())
            } else {
                // Keep the bootstrap separate to preserve source positions.
                let mut options = EvalOptions::default();
                options.filename = Some("lexe:eval".to_owned());
                let run: Function =
                    ctx.eval_with_options(include_str!("eval_globals.js"), options)?;
                run.call((Func::from(evaluate), source, print, stdin))
            }
        })
        .await
    }

    pub async fn eval_script(&self, source: &str, print: bool) {
        self.eval_input(source, None, print, false).await;
    }

    pub async fn eval_module(&self, source: &str) {
        self.eval_input(source, Some("module"), false, false).await;
    }

    pub async fn preload(&self, specifier: &str) {
        let mut code = String::from("await import(\"");
        json::escape::escape_json_string(&mut code, specifier.as_bytes());
        code.push_str("\")");
        self.run(code, true, true).await;
    }

    pub async fn run_file(&self, filename: impl AsRef<str>, _strict: bool, _global: bool) {
        // Canonicalize symlinked entry scripts (realpath) per Node ESM default
        // behavior so isolated node_modules layouts (Bun/pnpm) resolve
        // transitive dependencies from the real store path.
        let raw = filename.as_ref();
        #[cfg(feature = "process")]
        let preserve = crate::modules::process::has_exec_flag("--preserve-symlinks-main");
        #[cfg(not(feature = "process"))]
        let preserve = false;
        let resolved_entry = if preserve && !raw.contains(':') {
            std::path::absolute(raw)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| raw.to_owned())
        } else if !raw.starts_with("file://") && !raw.starts_with("data:") {
            std::fs::canonicalize(raw)
                .map(|p| {
                    let s = p.to_string_lossy().into_owned();
                    #[cfg(windows)]
                    let s = s.strip_prefix(r"\\?\").unwrap_or(&s).to_string();
                    s
                })
                .unwrap_or_else(|_| raw.to_string())
        } else {
            raw.to_string()
        };
        let resolved_entry = resolved_entry.replace('\\', "/");
        self.run_with(|ctx| {
            let result = lexe_modules::module::facade::run_entry(ctx, &resolved_entry)?;
            if result.is_promise() {
                rejection_tracker_cache(ctx)?
                    .entry
                    .call::<_, ()>((result,))?;
            }
            Ok(())
        })
        .await
    }

    pub async fn run_bytecode(&self, bytecode: &[u8], entry_path: Option<&std::path::Path>) {
        let entry_path = entry_path.map(std::path::Path::to_path_buf);
        let rt_key = self.rt_key;
        self.run_with(|ctx| {
            let _active = lexe_utils::perf::ActiveTurnGuard::enter(rt_key);
            let module = EmbeddedLoader::load_bytecode_module(ctx.clone(), bytecode)?;
            let resolved_path = entry_path
                .or_else(|| std::env::current_exe().ok())
                .unwrap_or_else(|| std::path::PathBuf::from("index.js"));
            let entry_url = lexe_modules::module::resolver::path_or_url_to_file_url(
                &resolved_path.to_string_lossy(),
            );
            let meta: rquickjs::Object = module.meta()?;
            lexe_modules::module::resolver::populate_import_meta(ctx, &meta, &entry_url)?;
            let (_module, promise) = module.eval()?;
            rejection_tracker_cache(ctx)?
                .entry
                .call::<_, ()>((promise,))
        })
        .await;
    }

    /// Register an entry promise while letting the event loop service its
    /// timers, IPC and beforeExit listeners. A promise alone cannot keep it alive.
    pub fn track_entry<'js>(ctx: &Ctx<'js>, promise: rquickjs::Promise<'js>) -> Result<()> {
        rejection_tracker_cache(ctx)?.entry.call((promise,))
    }

    /// Check entry evaluation only after beforeExit has had a chance to
    /// resolve it. Ordinary unreferenced promises never affect exit status.
    pub fn entry_pending(ctx: &Ctx<'_>) -> Result<bool> {
        rejection_tracker_cache(ctx)?.entry_pending.call(())
    }

    pub async fn idle(&self) -> StdResult<(), Box<dyn std::error::Error + Sync + Send>> {
        IdleInstrumentedFuture {
            rt_key: self.rt_key,
            inner: self.runtime.idle(),
            pending_since: None,
        }
        .await;
        Ok(())
    }

    /// Tear the VM down in the only safe order.
    ///
    /// QuickJS asserts that every GC object has been released when the runtime
    /// is freed, so context userdata that caches JS values (module/require
    /// state, primordials, the rejection tracker) must be released, and the
    /// context must be dropped before the runtime. Field order alone would drop
    /// the runtime first.
    pub async fn shutdown(self) {
        let _ = self
            .shutdown_with(|| Ok::<(), std::convert::Infallible>(()))
            .await;
    }

    /// Tear down the context first, run `before_runtime_free` while the
    /// underlying `JSRuntime` is still alive, and then free the runtime.
    pub async fn shutdown_with<E>(
        self,
        before_runtime_free: impl FnOnce() -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let rt_key = self.rt_key;
        let _ = self
            .ctx
            .with(|ctx| {
                unsafe {
                    let rt = rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
                    lexe_utils::perf::uninstall_gc_hook(rt);
                }
                lexe_utils::event_loop::unregister_runtime(rt_key);
                let _ = shutdown_module_state(&ctx);
                let _ = shutdown_context_userdata(&ctx);
                unsafe {
                    let rt = rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
                    lexe_utils::event_loop::run_runtime_cleanups(rt as *mut std::ffi::c_void);
                }
                Ok::<(), Error>(())
            })
            .await;

        let Vm { ctx, runtime, .. } = self;
        drop(ctx);
        let res = before_runtime_free();
        drop(runtime);
        res
    }
}

struct IdleInstrumentedFuture<F> {
    rt_key: usize,
    inner: F,
    pending_since: Option<u64>,
}

impl<F> Drop for IdleInstrumentedFuture<F> {
    fn drop(&mut self) {
        if let Some(since) = self.pending_since.take() {
            let elapsed = time::monotonic_elapsed_nanos().saturating_sub(since);
            lexe_utils::perf::add_idle_ns(self.rt_key, elapsed);
        }
    }
}

impl<F: std::future::Future<Output = ()>> std::future::Future for IdleInstrumentedFuture<F> {
    type Output = ();

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        // SAFETY: `rt_key` and `pending_since` are Unpin; `inner` remains pinned in place.
        let this = unsafe { self.get_unchecked_mut() };
        lexe_utils::perf::mark_loop_start_once(this.rt_key);
        if let Some(since) = this.pending_since.take() {
            let elapsed = time::monotonic_elapsed_nanos().saturating_sub(since);
            lexe_utils::perf::add_idle_ns(this.rt_key, elapsed);
        }
        lexe_utils::perf::inc_loop_count(this.rt_key);
        let poll_res = {
            let _active = lexe_utils::perf::ActiveTurnGuard::enter(this.rt_key);
            let inner = unsafe { std::pin::Pin::new_unchecked(&mut this.inner) };
            inner.poll(cx)
        };
        if poll_res.is_pending() {
            this.pending_since = Some(time::monotonic_elapsed_nanos());
        }
        poll_res
    }
}

fn queue_rejection_check<'js>(ctx: Ctx<'js>, callback: Function<'js>) -> Result<()> {
    lexe_utils::ctx::enqueue_host_job(ctx, callback, true)
}

fn track_promise_rejection<'js>(
    ctx: Ctx<'js>,
    promise: Value<'js>,
    reason: Value<'js>,
    is_handled: bool,
) -> Result<()> {
    let cache = rejection_tracker_cache(&ctx)?;
    cache.track.call::<_, ()>((promise, reason, is_handled))?;

    Ok(())
}

/// Private ctx userdata holding the deferred rejection tracker functions.
/// Pending map / schedule state live in the JS closure — not on `globalThis`.
#[derive(Clone, rquickjs::JsLifetime)]
struct RejectionTrackerCache<'js> {
    track: Function<'js>,
    multiple: Function<'js>,
    entry: Function<'js>,
    entry_pending: Function<'js>,
}

fn rejection_tracker_cache<'js>(ctx: &Ctx<'js>) -> Result<RejectionTrackerCache<'js>> {
    if let Some(cached) = ctx.userdata::<RejectionTrackerCache>() {
        return Ok(cached.clone());
    }

    let factory: Function = crate::startup::run(ctx, crate::startup::Script::Rejections)?;
    let unsettled = Func::from(|value: Value<'_>| unsafe {
        rquickjs::qjs::JS_IsUnsettledImport(value.ctx().as_raw().as_ptr(), value.as_raw())
    });
    #[cfg(feature = "async-hooks")]
    let in_context = Func::from(crate::modules::async_hooks::in_rejection_context);
    #[cfg(not(feature = "async-hooks"))]
    let in_context = ctx.eval::<Function, _>("((promise, emit) => emit())")?;
    let obj: rquickjs::Object = factory.call((
        Func::from(queue_rejection_check),
        unsettled,
        in_context,
        Func::from(|unhandled: u64, late: u64| {
            use lexe_utils::trace_events::{emit, json};
            emit(
                "node,node.promises,node.promises.rejections",
                "rejections",
                'C',
                None,
                || json!({"unhandled":unhandled,"handledAfter":late}),
            );
        }),
    ))?;
    let cache = RejectionTrackerCache {
        track: obj.get("track")?,
        multiple: obj.get("multiple")?,
        entry: obj.get("entry")?,
        entry_pending: obj.get("entryPending")?,
    };
    let _ = ctx.store_userdata(cache.clone());
    if let Some(cached) = ctx.userdata::<RejectionTrackerCache>() {
        return Ok(cached.clone());
    }
    Ok(cache)
}

// QuickJS calls this only for a second settlement attempt. Borrowed
// arguments must be duplicated before the deferred event can retain them.
#[cfg(feature = "process")]
unsafe extern "C" fn multiple_resolve(
    raw: *mut rquickjs::qjs::JSContext,
    promise: rquickjs::qjs::JSValue,
    value: rquickjs::qjs::JSValue,
    reject: i32,
) {
    unsafe {
        let ctx = Ctx::from_raw(std::ptr::NonNull::new_unchecked(raw));
        let Some(cache) = ctx
            .userdata::<RejectionTrackerCache>()
            .map(|c| c.multiple.clone())
        else {
            return;
        };
        let dup = |v| Value::from_raw(ctx.clone(), rquickjs::qjs::JS_DupValue(raw, v));
        if let Err(err) = cache.call::<_, ()>((dup(promise), dup(value), reject != 0)) {
            if err.is_exception() {
                ctx.catch();
            }
        }
    }
}

// AsyncRuntime::idle otherwise logs exceptions thrown by deferred callbacks
// and continues executing jobs, even when the process should be exiting.
#[cfg(feature = "process")]
unsafe extern "C" fn job_error(raw: *mut rquickjs::qjs::JSContext) {
    // QuickJS is running a job on this live context under the runtime lock.
    let ctx = unsafe { Ctx::from_raw(std::ptr::NonNull::new_unchecked(raw)) };
    let err = rquickjs::CaughtError::from_error(&ctx, Error::Exception);
    handle_uncaught_error(&ctx, err);
}

fn handle_uncaught_error<'js>(ctx: &Ctx<'js>, err: rquickjs::CaughtError<'js>) {
    #[cfg(feature = "process")]
    {
        if ctx
            .userdata::<lexe_utils::event_loop::WorkerTasks>()
            .is_some_and(|tasks| tasks.stopped())
        {
            return;
        }
        let value = match &err {
            rquickjs::CaughtError::Exception(ex) => Some(ex.clone().into_value()),
            rquickjs::CaughtError::Value(value) => Some(value.clone()),
            _ => None,
        };
        if value
            .is_some_and(|value| crate::modules::process::dispatch_uncaught_exception(ctx, value))
        {
            return;
        }
    }
    #[cfg(feature = "process")]
    if let Some(worker) = crate::modules::process::lifecycle::WorkerExit::current(ctx) {
        if !worker.requested() {
            worker.fail(ctx, err.into());
        }
        return;
    }
    print_error_and_exit(ctx, err);
}

fn init(ctx: &Ctx<'_>) -> Result<()> {
    set_spawn_error_handler(|ctx, err| {
        handle_uncaught_error(ctx, err);
    });

    let globals = ctx.globals();

    globals.set(
        "__gc",
        Func::from(|ctx: Ctx| {
            ctx.run_gc();
            lexe_utils::perf::flush_pending_gc(&ctx);
        }),
    )?;
    globals.set("global", ctx.globals())?;
    globals.set("self", ctx.globals())?;
    globals.set(
        "structuredClone",
        Func::from(|ctx, value, options| structured_clone(&ctx, value, options)),
    )?;

    json::redefine_static_methods(ctx)?;
    crate::startup::run::<()>(ctx, crate::startup::Script::Globals)?;

    Ok(())
}

/// Tear down module-related JS/Rust state before V8 bridge teardown.
pub fn shutdown_module_state<'js>(ctx: &Ctx<'js>) -> Result<()> {
    crate::modules::module::shutdown_context_state(ctx)
}

/// Tear down non-module context userdata before V8 bridge teardown.
pub fn shutdown_context_userdata<'js>(ctx: &Ctx<'js>) -> Result<()> {
    if ctx.userdata::<BasePrimordials>().is_some() {
        ctx.remove_userdata::<BasePrimordials>()
            .map_err(|_| Error::Unknown)?;
        if ctx.userdata::<BasePrimordials>().is_some() {
            return Err(Error::Unknown);
        }
    }
    if ctx.userdata::<RejectionTrackerCache>().is_some() {
        ctx.remove_userdata::<RejectionTrackerCache>()
            .map_err(|_| Error::Unknown)?;
        if ctx.userdata::<RejectionTrackerCache>().is_some() {
            return Err(Error::Unknown);
        }
    }
    if ctx
        .userdata::<crate::modules::module::ModuleNames>()
        .is_some()
    {
        ctx.remove_userdata::<crate::modules::module::ModuleNames>()
            .map_err(|_| Error::Unknown)?;
        if ctx
            .userdata::<crate::modules::module::ModuleNames>()
            .is_some()
        {
            return Err(Error::Unknown);
        }
    }
    if ctx.userdata::<lexe_hooking::AsyncTrackingState>().is_some() {
        ctx.remove_userdata::<lexe_hooking::AsyncTrackingState>()
            .map_err(|_| Error::Unknown)?;
        if ctx.userdata::<lexe_hooking::AsyncTrackingState>().is_some() {
            return Err(Error::Unknown);
        }
    }

    #[cfg(feature = "ffi")]
    crate::modules::ffi::shutdown_context(ctx)?;

    Ok(())
}

/// Tear down context userdata that retains `Ctx` roots before `AsyncContext` drop.
pub fn shutdown_context<'js>(ctx: &Ctx<'js>) -> Result<()> {
    use std::cell::RefCell;

    use crate::modules::module::RequireState;

    if ctx.userdata::<RefCell<RequireState>>().is_some() {
        shutdown_module_state(ctx)?;
    }

    shutdown_context_userdata(ctx)
}

/// Final GC sweep before V8 bridge teardown (prefer [`lexe_napi::shutdown_environment`]).
pub fn run_final_context_gc<'js>(ctx: &Ctx<'js>) {
    let rt = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    for _ in 0..16 {
        ctx.run_gc();
        unsafe {
            rquickjs::qjs::JS_RunGC(rt);
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn bootstrap_failure_returns_to_the_host() {
    let mut options = VmOptions::default();
    options.module_builder = options
        .module_builder
        .with_global(|ctx| Err(rquickjs::Exception::throw_message(ctx, "bootstrap fixture")));
    let err = Vm::from_options(options)
        .await
        .err()
        .expect("failed attachment");
    assert!(err.to_string().contains("bootstrap fixture"), "{err}");
    Vm::new()
        .await
        .expect("host can create a new VM")
        .shutdown()
        .await;
}
