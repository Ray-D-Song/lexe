// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::env;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::time::UNIX_EPOCH;

use std::sync::OnceLock;

use lexe_events::{Emitter, EventEmitter};
use lexe_hooking::{allocate_hook_resource_id, init_async_resource};
use lexe_utils::env_store::env_store_handle;
use lexe_utils::signals;

use lexe_utils::primordials::{BasePrimordials, Primordial};
pub use lexe_utils::sysinfo;
use lexe_utils::{
    module::ModuleInfo,
    sysinfo::{ARCH, PLATFORM},
    time, VERSION,
};
#[cfg(feature = "napi")]
use rquickjs::qjs;
use rquickjs::Exception;
use rquickjs::{
    convert::Coerced,
    function::Args,
    module::{Declarations, Exports, ModuleDef},
    object::{Accessor, Property},
    prelude::{Func, Opt},
    Array, BigInt, Class, Ctx, Error, Function, IntoJs, Object, Result, Value,
};

pub static EXIT_CODE: AtomicU8 = AtomicU8::new(0);
static EXITING: AtomicBool = AtomicBool::new(false);
static ROUTED_SIGNAL: OnceLock<(i32, fn())> = OnceLock::new();
pub fn route_self_signal(signal: i32, enqueue: fn()) {
    let _ = ROUTED_SIGNAL.set((signal, enqueue));
}
static SELF_SIGNAL: OnceLock<fn(i32)> = OnceLock::new();
pub fn observe_self_signals(callback: fn(i32)) {
    let _ = SELF_SIGNAL.set(callback);
}
static PROCESS_ARGV: OnceLock<Vec<String>> = OnceLock::new();

pub static NO_WARNINGS: AtomicBool = AtomicBool::new(false);
pub static TRACE_WARNINGS: AtomicBool = AtomicBool::new(false);

pub mod lifecycle;
mod stats;
pub mod trace_events;
#[cfg(unix)]
mod unix;

pub use stats::{
    allowed_env_flags, exec_argv, exec_option, has_exec_flag, inherited_env_flags, needs_value,
    parse_env_content, set_env_flags, set_exec_argv, set_source_maps_default, set_title_writer,
    set_worker_args, source_maps_default, visit_exec_options,
};

fn process_id() -> u32 {
    #[cfg(target_family = "wasm")]
    {
        1
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::process::id()
    }
}

pub fn set_argv(argv: Vec<String>) {
    let _ = PROCESS_ARGV.set(argv);
}

pub fn no_warnings() -> bool {
    NO_WARNINGS.load(Ordering::Relaxed)
}

pub fn argv() -> Vec<String> {
    stats::worker_argv()
        .or_else(|| PROCESS_ARGV.get().cloned())
        .unwrap_or_else(|| env::args().collect())
}

/// Node-compat identity advertised to ecosystem semver gates.
const NODE_MODULE_VERSION: i32 = 137;
const NODE_COMPAT_VERSION: &str = "24.3.0";

const EVENT_EMITTER_METHODS: &[&str] = &[
    "on",
    "once",
    "off",
    "emit",
    "addListener",
    "removeListener",
    "prependListener",
    "prependOnceListener",
    "eventNames",
    "listenerCount",
    "listeners",
    "removeAllListeners",
];

const PROCESS_NAMED_EXPORTS: &[&str] = &[
    "env",
    "cwd",
    "chdir",
    "argv0",
    "execPath",
    "execArgv",
    "id",
    "domain",
    "pid",
    "ppid",
    "argv",
    "platform",
    "arch",
    "hrtime",
    "uptime",
    "memoryUsage",
    "cpuUsage",
    "threadCpuUsage",
    "resourceUsage",
    "constrainedMemory",
    "availableMemory",
    "umask",
    "title",
    "debugPort",
    "config",
    "features",
    "allowedNodeEnvironmentFlags",
    "loadEnvFile",
    "getActiveResourcesInfo",
    "_getActiveHandles",
    "setUncaughtExceptionCaptureCallback",
    "hasUncaughtExceptionCaptureCallback",
    "abort",
    "finalization",
    "ref",
    "unref",
    "sourceMapsEnabled",
    "setSourceMapsEnabled",
    "report",
    "release",
    "version",
    "versions",
    "exitCode",
    "exit",
    "reallyExit",
    "binding",
    "moduleLoadList",
    "_fatalException",
    "openStdin",
    "kill",
    "_kill",
    "_rawDebug",
    "nextTick",
    "stdin",
    "stdout",
    "stderr",
    "emitWarning",
];

#[cfg(feature = "napi")]
const PROCESS_NAPI_EXPORTS: &[&str] = &["dlopen"];

#[cfg(unix)]
const PROCESS_UNIX_EXPORTS: &[&str] = &[
    "getuid",
    "getgid",
    "geteuid",
    "getegid",
    "setuid",
    "setgid",
    "seteuid",
    "setegid",
    "getgroups",
    "setgroups",
    "initgroups",
    "execve",
];

#[cfg(feature = "napi")]
pub fn ensure_addon(ctx: &Ctx<'_>) -> Result<()> {
    if has_exec_flag("--no-addons") {
        let err = Exception::from_message(
            ctx.clone(),
            "Cannot load native addon because loading addons is disabled",
        )?;
        err.set("code", "ERR_DLOPEN_DISABLED")?;
        return Err(ctx.throw(err.into_value()));
    }
    lexe_utils::permissions::ensure_addon(ctx)
}

#[cfg(feature = "napi")]
fn dlopen<'js>(
    ctx: Ctx<'js>,
    module: Object<'js>,
    filename: String,
    flags: Opt<u32>,
) -> Result<()> {
    ensure_addon(&ctx)?;
    let exports: Object = module.get("exports")?;
    let exports_val = exports.clone().into_value().as_raw();
    let ctx_ptr = ctx.as_raw();
    let flag_bits = flags.0.unwrap_or(0);
    let new_exports = lexe_napi::dlopen::process_dlopen(ctx_ptr, exports_val, &filename, flag_bits)
        .map_err(|e| lexe_napi::dlopen::throw_dlopen_error(&ctx, &e))?;
    unsafe {
        let module_val = module.clone().into_value().as_raw();
        qjs::JS_SetPropertyStr(
            ctx_ptr.as_ptr(),
            module_val,
            c"exports".as_ptr(),
            new_exports,
        );
    }
    Ok(())
}

fn tick_id<'js>(ctx: Ctx<'js>, resource: Object<'js>) -> Result<usize> {
    let uid = allocate_hook_resource_id();
    init_async_resource(&ctx, "TickObject", uid, resource.into_value())?;
    Ok(uid)
}

fn queue_tick<'js>(ctx: Ctx<'js>, cb: Function<'js>) -> Result<()> {
    lexe_utils::ctx::enqueue_host_job(ctx, cb, false)
}

/// Private lookup installed by the module loader. A forged stack alone
/// must never authorize reading source from a file.
#[derive(rquickjs::JsLifetime)]
pub struct FailedModuleLookup<'js>(pub Function<'js>);

pub fn failed_module<'js>(ctx: Ctx<'js>, error: Value<'js>) -> Result<Option<String>> {
    let lookup = ctx.userdata::<FailedModuleLookup>().map(|f| f.0.clone());
    match lookup {
        Some(f) => f.call((error,)),
        None => Ok(None),
    }
}

fn saved_error_stack(error: Value<'_>) -> Value<'_> {
    // SAFETY: QuickJS returns an owned string or undefined in the same runtime.
    unsafe {
        Value::from_raw(
            error.ctx().clone(),
            rquickjs::qjs::JS_GetSavedErrorStack(error.as_raw()),
        )
    }
}

fn fatal_exit<'js>(ctx: Ctx<'js>, message: String, error: Value<'js>, status: i32) -> Result<()> {
    if let Some(worker) = lifecycle::WorkerExit::current(&ctx) {
        if status == 6 {
            lifecycle::set_exit_code(&ctx, Some(status));
            return worker.terminate(&ctx, status, true);
        }
        worker.fail(
            &ctx,
            error
                .as_exception()
                .map(lexe_utils::error::WorkerError::capture)
                .unwrap_or_else(|| message.into()),
        );
        return worker.terminate(&ctx, 1, false);
    }
    if matches!(status, 1 | 7) && has_exec_flag("--abort-on-uncaught-exception") {
        eprintln!("{message}");
        std::process::abort();
    }
    lifecycle::set_exit_code(&ctx, Some(status));
    let process = process_object(&ctx)?;
    // An exit listener runs before the uncaught exception is printed.
    // Its own failure must not hide the original diagnostic.
    if let Err(Error::Exception) = emit_exit(&ctx, &process, status) {
        ctx.catch();
    }
    eprintln!("{message}");
    exit(ctx, Opt(None))
}

// Workers cannot change cwd. A successful chdir on the main thread
// invalidates the per-isolate caches, including those of nested workers.
static CWD_GENERATION: AtomicU64 = AtomicU64::new(0);

fn cwd(ctx: Ctx<'_>) -> Result<String> {
    match env::current_dir() {
        Ok(path) => Ok(path.to_string_lossy().into_owned()),
        Err(error) => {
            let code = io_error_code(&error);
            let exception =
                Exception::from_message(ctx.clone(), &format!("{code}: {error}, uv_cwd"))?;
            exception.set("code", code)?;
            exception.set("errno", -error.raw_os_error().unwrap_or(1))?;
            exception.set("syscall", "uv_cwd")?;
            Err(exception.throw())
        },
    }
}

/// Map `std::io::ErrorKind` to a Node-style system error code for `chdir`.
fn io_error_code(error: &std::io::Error) -> &'static str {
    match error.kind() {
        std::io::ErrorKind::NotFound => "ENOENT",
        std::io::ErrorKind::PermissionDenied => "EACCES",
        std::io::ErrorKind::NotADirectory => "ENOTDIR",
        std::io::ErrorKind::InvalidInput => "EINVAL",
        _ => "UNKNOWN",
    }
}

fn create_chdir_error<'js>(
    ctx: &Ctx<'js>,
    error: std::io::Error,
    path: &str,
) -> Result<Exception<'js>> {
    let code = io_error_code(&error);
    let from = env::current_dir().unwrap_or_default();
    let from = from.to_string_lossy();
    let reason = match code {
        "ENOENT" => "no such file or directory",
        "EACCES" => "permission denied",
        "ENOTDIR" => "not a directory",
        "EINVAL" => "invalid argument",
        _ => &error.to_string(),
    };
    let message = format!("{code}: {reason}, chdir '{from}' -> '{path}'");
    let exception = Exception::from_message(ctx.clone(), &message)?;
    let object = exception.as_object();
    object.set("code", code)?;
    if let Some(errno) = error.raw_os_error() {
        object.set("errno", -errno)?;
    }
    object.set("path", from.as_ref())?;
    object.set("dest", path)?;
    exception.as_object().set("syscall", "chdir")?;
    Ok(exception)
}

/// Change the process working directory.
///
/// Accepts a JS `Value` so missing / non-string arguments raise TypeError
/// without implicit `String(value)` coercion (Node `ERR_INVALID_ARG_TYPE`).
fn chdir(ctx: Ctx<'_>, path: Opt<Value<'_>>) -> Result<()> {
    require_main_thread(&ctx, "chdir")?;
    let Some(value) = path.0.as_ref().and_then(Value::as_string) else {
        return Err(lexe_utils::error::invalid_arg(
            &ctx,
            "directory",
            "string",
            path.0.as_ref(),
        ));
    };
    let path = value.to_string()?;

    lexe_utils::permissions::ensure_fs_read(&ctx, &path)?;
    match env::set_current_dir(&path) {
        Ok(()) => {
            CWD_GENERATION.fetch_add(1, Ordering::Release);
            Ok(())
        },
        Err(error) => Err(create_chdir_error(&ctx, error, &path)?.throw()),
    }
}

fn hr_time_big_int(ctx: Ctx<'_>) -> Result<BigInt<'_>> {
    let now = time::now_nanos();
    let started = time::origin_nanos();

    let elapsed = now.saturating_sub(started);

    BigInt::from_u64(ctx, elapsed)
}

fn hr_time(ctx: Ctx<'_>) -> Result<Array<'_>> {
    let now = time::now_nanos();
    let started = time::origin_nanos();
    let elapsed = now.saturating_sub(started);

    let seconds = elapsed / 1_000_000_000;
    let remaining_nanos = elapsed % 1_000_000_000;

    let array = Array::new(ctx)?;

    array.set(0, seconds)?;
    array.set(1, remaining_nanos)?;

    Ok(array)
}

fn to_exit_code(ctx: &Ctx<'_>, value: &Value<'_>) -> Result<Option<i32>> {
    use lexe_utils::error::{invalid_arg, out_of_range};
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    let number = if let Some(number) = value.as_number() {
        Some(number)
    } else if let Some(string) = value.as_string() {
        if string.to_string()?.is_empty() {
            None
        } else {
            let number = value.get::<Coerced<f64>>()?.0;
            (!number.is_nan()).then_some(number)
        }
    } else {
        None
    };
    let number = number.ok_or_else(|| invalid_arg(ctx, "code", "number", Some(value)))?;
    if number.fract() != 0.0 || number.abs() > 9_007_199_254_740_991.0 {
        return Err(out_of_range(
            ctx,
            &format!(
                "The value of \"code\" is out of range. It must be an integer. Received {}",
                value.get::<Coerced<String>>()?.0
            ),
        ));
    }
    Ok(Some(number as i64 as i32))
}

/// Synchronously emit `process` `"exit"` without terminating the process.
pub(crate) fn emit_exit<'js>(ctx: &Ctx<'js>, process: &Object<'js>, code: i32) -> Result<()> {
    if process.get::<_, Option<bool>>("_exiting")?.unwrap_or(false) {
        return Ok(());
    }
    let _span = lexe_utils::trace_events::environment("AtExit");
    process.set("_exiting", true)?;
    let emit: Function = process.get("emit")?;
    let mut args = Args::new(ctx.clone(), 2);
    args.this(process.clone())?;
    args.push_arg("exit")?;
    args.push_arg(code)?;
    emit.call_arg::<()>(args)?;
    Ok(())
}

fn exit(ctx: Ctx<'_>, code: Opt<Value<'_>>) -> Result<()> {
    if let Some(value) = code.0 {
        lifecycle::set_exit_code(&ctx, to_exit_code(&ctx, &value)?);
    }
    let code = lifecycle::current_exit_code(&ctx);
    if let Some(worker) = lifecycle::WorkerExit::current(&ctx) {
        return worker.terminate(&ctx, code, true);
    }

    // Prevent recursive `process.exit()` from exit listeners re-emitting.
    if EXITING.swap(true, Ordering::SeqCst) {
        lexe_utils::trace_events::finish();
        std::process::exit(code);
    }

    let process = process_object(&ctx)?;
    emit_exit(&ctx, &process, code)?;
    let really_exit: Function = process.get("reallyExit")?;
    let result = really_exit.call::<_, ()>((
        rquickjs::prelude::This(process),
        lifecycle::current_exit_code(&ctx),
    ));
    EXITING.store(false, Ordering::SeqCst);
    result
}

fn really_exit(ctx: Ctx<'_>, code: Opt<Value<'_>>) -> Result<()> {
    let resolved = match code.0 {
        Some(v) => to_exit_code(&ctx, &v)?,
        None => None,
    }
    .unwrap_or_else(|| lifecycle::current_exit_code(&ctx));
    if let Some(worker) = lifecycle::WorkerExit::current(&ctx) {
        return worker.terminate(&ctx, resolved, false);
    }
    lexe_utils::trace_events::finish();
    lexe_utils::coverage::take(ctx);
    std::process::exit(resolved)
}

fn open_stdio<'js>(ctx: Ctx<'js>, process: Object<'js>, fd: i32) -> Result<Value<'js>> {
    if fd == 0 {
        let stdin = lexe_tty::ReadStream::new(ctx.clone(), fd)?;
        if stdin.borrow().is_tty() {
            return Ok(stdin.into_value());
        }
        let install: Function = ctx.eval(include_str!("stdin.js"))?;
        install.call((process, stdin))
    } else {
        let stream = lexe_tty::WriteStream::new(ctx, fd)?;
        stream.set("_isStdio", true)?;
        Ok(stream.into_value())
    }
}

fn open_stdin(ctx: Ctx<'_>) -> Result<Value<'_>> {
    let process = process_object(&ctx)?;
    process.get("stdin")
}

fn uptime() -> f64 {
    let elapsed = time::now_nanos().saturating_sub(time::origin_nanos());
    (elapsed as f64) / 1_000_000_000.0
}

fn require_main_thread(ctx: &Ctx<'_>, operation: &str) -> Result<()> {
    if lifecycle::WorkerExit::current(ctx).is_some() {
        let error = Exception::from_message(
            ctx.clone(),
            &format!("process.{operation}() is not supported in workers"),
        )?;
        error.set("code", "ERR_WORKER_UNSUPPORTED_OPERATION")?;
        return Err(error.throw());
    }
    Ok(())
}

fn process_abort(ctx: Ctx<'_>) -> Result<()> {
    require_main_thread(&ctx, "abort")?;
    std::process::abort()
}

/// Use the same monitor, capture and exception listeners as nextTick and
/// promise rejection checkpoints for exceptions from native callbacks.
pub fn dispatch_uncaught_exception<'js>(ctx: &Ctx<'js>, error: Value<'js>) -> bool {
    let Ok(process) = process_object(ctx) else {
        return false;
    };
    let Ok(key) = rquickjs::Symbol::new_global(ctx.clone(), "lexe.fatalException") else {
        return false;
    };
    let Ok(fatal) = process.get::<_, Function>(key) else {
        return false;
    };
    // A worker's fatalExit can itself throw a termination exception.
    if let Err(err) = fatal.call::<_, ()>((error, "uncaughtException")) {
        if err.is_exception() {
            ctx.catch();
        }
        return false;
    }
    true
}

/// Keep native callbacks and the module export bound to the original
/// process even if guest code replaces globalThis.process.
fn process_object<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    ctx.globals()
        .get(rquickjs::Symbol::new_global(ctx.clone(), "lexe.process")?)
}

fn change_timezone(ctx: &Ctx<'_>, value: Option<&str>) {
    if stats::worker_argv().is_none() {
        let change = ctx
            .userdata::<lexe_utils::env_store::TimeZoneChange>()
            .map(|hook| hook.0);
        if let Some(change) = change {
            change(ctx, value)
        }
    }
}

/// Install into each realm before preloads, including vm contexts.
pub fn configure_proto(ctx: &Ctx<'_>) -> Result<()> {
    match exec_option("--disable-proto").as_deref() {
        Some("delete") => ctx.eval("delete Object.prototype.__proto__"),
        Some("throw") => ctx.eval(r#"(() => {
            const ErrorCtor = Error;
            const denied = function() {
                const error = new ErrorCtor("Accessing Object.prototype.__proto__ has been disallowed with --disable-proto=throw");
                error.code = "ERR_PROTO_ACCESS";
                throw error;
            };
            Object.defineProperty(Object.prototype, "__proto__", { get: denied, set: denied, configurable: true });
        })()"#),
        _ => Ok(()),
    }
}

pub fn pending_deprecation(ctx: &Ctx<'_>) -> bool {
    has_exec_flag("--pending-deprecation")
        || lexe_utils::env_store::current_env_map(ctx)
            .read()
            .unwrap()
            .get("NODE_PENDING_DEPRECATION")
            .is_some_and(|v| v == "1")
}

fn build_env_proxy<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let h_get = env_store_handle(ctx);
    let h_set = env_store_handle(ctx);
    let h_has = env_store_handle(ctx);
    let h_del = env_store_handle(ctx);
    let h_keys = env_store_handle(ctx);

    let env_get = Function::new(ctx.clone(), move |key: String| {
        let map = h_get.0.read().unwrap().clone();
        let guard = map.read().unwrap();
        Ok::<Option<String>, Error>(guard.get(&key).cloned())
    })?;
    let env_set = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'_>, key: String, val: String| {
            let map = h_set.0.read().unwrap().clone();
            if !key.is_empty() && !key.contains('=') && !key.contains('\0') {
                let value = val
                    .split_once('\0')
                    .map_or_else(|| val.clone(), |(head, _)| head.to_owned());
                if key == "TZ" {
                    change_timezone(&ctx, Some(&value));
                }
                map.write().unwrap().insert(key, value);
            }
            Ok::<(), Error>(())
        },
    )?;
    let env_has = Function::new(ctx.clone(), move |key: String| {
        let map = h_has.0.read().unwrap().clone();
        let guard = map.read().unwrap();
        Ok::<bool, Error>(guard.contains_key(&key))
    })?;
    let env_del = Function::new(ctx.clone(), move |ctx: Ctx<'_>, key: String| {
        if key == "TZ" {
            change_timezone(&ctx, None);
        }
        let map = h_del.0.read().unwrap().clone();
        map.write().unwrap().remove(&key);
        Ok::<(), Error>(())
    })?;
    let env_keys = Function::new(ctx.clone(), move || {
        let map = h_keys.0.read().unwrap().clone();
        let guard = map.read().unwrap();
        Ok::<Vec<String>, Error>(guard.keys().cloned().collect())
    })?;

    let js = has_exec_flag("--trace-env-js-stack");
    let native = has_exec_flag("--trace-env-native-stack");
    unsafe { rquickjs::qjs::JS_SetTraceLocations(ctx.as_raw().as_ptr(), js) };
    let log = if js || native || has_exec_flag("--trace-env") {
        Some(Function::new(
            ctx.clone(),
            move |op: String, key: Option<String>, stack: Option<String>| {
                use std::fmt::Write;
                let mut line = format!("[--trace-env] {op}");
                if let Some(key) = key {
                    let _ = write!(line, " {key:?}");
                }
                if native {
                    let _ = write!(
                        line,
                        "\n----- Native stack trace -----\n{}",
                        std::backtrace::Backtrace::force_capture()
                    );
                }
                if let Some(stack) = stack {
                    line.push_str("\n----- JavaScript stack trace -----");
                    for frame in stack.lines().filter(|s| {
                        s.trim_start().starts_with("at ")
                            && !s.contains("node:internal/process/env:")
                    }) {
                        line.push('\n');
                        line.push_str(frame);
                    }
                }
                eprintln!("{line}");
            },
        )?)
    } else {
        None
    };
    let mut opts = rquickjs::context::EvalOptions::default();
    opts.filename = Some("node:internal/process/env".into());
    let factory: Function = ctx.eval_with_options(include_str!("env.js"), opts)?;
    let stack = if js {
        Some(Function::new(ctx.clone(), saved_error_stack)?)
    } else {
        None
    };
    let settings = Object::new(ctx.clone())?;
    settings.set("log", log)?;
    settings.set("savedStack", stack)?;
    settings.set("pendingDeprecation", pending_deprecation(ctx))?;
    factory.call((env_get, env_set, env_has, env_del, env_keys, settings))
}

#[cfg(unix)]
fn getuid() -> u32 {
    unsafe { libc::getuid() }
}

#[cfg(unix)]
fn getgid() -> u32 {
    unsafe { libc::getgid() }
}

#[cfg(unix)]
fn geteuid() -> u32 {
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
fn getegid() -> u32 {
    unsafe { libc::getegid() }
}

#[cfg(unix)]
fn getgroups(ctx: Ctx<'_>) -> Result<Vec<u32>> {
    let len = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    if len < 0 {
        let err = std::io::Error::last_os_error();
        return Err(Exception::throw_message(&ctx, &format!("getgroups: {err}")));
    }
    let mut gids = vec![0 as libc::gid_t; len as usize];
    if len > 0 {
        let got = unsafe { libc::getgroups(len, gids.as_mut_ptr()) };
        if got < 0 {
            let err = std::io::Error::last_os_error();
            return Err(Exception::throw_message(&ctx, &format!("getgroups: {err}")));
        }
        gids.truncate(got as usize);
    }
    #[allow(clippy::unnecessary_cast)]
    let out = gids.into_iter().map(|g| g as u32).collect();
    Ok(out)
}

#[derive(rquickjs::JsLifetime)]
struct SyncWarning<'js>(Function<'js>);

/// Startup diagnostics must be delivered before a fatal compile error can
/// terminate the process. Share warning policy with process.emitWarning.
pub fn emit_warning_sync(ctx: &Ctx<'_>, message: &str) -> Result<()> {
    let emit = ctx.userdata::<SyncWarning>().map(|w| w.0.clone());
    if let Some(emit) = emit {
        emit.call::<_, ()>((message,))?;
    }
    Ok(())
}

#[derive(rquickjs::JsLifetime)]
struct ModuleLoads<'js>(Array<'js>);

pub fn record_builtin_load(ctx: &Ctx<'_>, name: &str) {
    if let Some(entries) = ctx.userdata::<ModuleLoads>().map(|v| v.0.clone()) {
        // A sealed diagnostic list cannot prevent an actual module load.
        if let Err(err) = entries.set(entries.len(), format!("NativeModule {name}")) {
            if err.is_exception() {
                ctx.catch();
            }
        }
    }
}

fn visit_versions(mut version: impl FnMut(&str, &str) -> Result<()>) -> Result<()> {
    version("node", NODE_COMPAT_VERSION)?;
    version("lexe", VERSION)?;
    let qjs_version = unsafe { std::ffi::CStr::from_ptr(rquickjs::qjs::JS_GetVersion()) };
    version("quickjs", &qjs_version.to_string_lossy())?;
    version("modules", &NODE_MODULE_VERSION.to_string())?;
    #[cfg(feature = "napi")]
    version("napi", &lexe_napi::NAPI_VERSION.to_string())?;
    version("cjs_module_lexer", "2.1.0")?;
    version("sqlite", "3.50.1")?;

    Ok(())
}

pub fn init(ctx: &Ctx<'_>) -> Result<()> {
    if ctx.userdata::<lifecycle::ExitStatus>().is_none() {
        ctx.store_userdata(lifecycle::ExitStatus::default())
            .map_err(|_| {
                Exception::throw_message(ctx, "Failed to initialize process exit state")
            })?;
    }
    let globals = ctx.globals();
    BasePrimordials::init(ctx)?;

    // Register EventEmitter class/prototype without exposing a global constructor.
    let _ctor = Class::<EventEmitter>::create_constructor(ctx)?
        .expect("Can't create EventEmitter constructor");
    EventEmitter::add_event_emitter_prototype(ctx)?;

    // process is an EventEmitter instance; methods come from the prototype
    // (not copied as own enumerable properties).
    let process_class = Class::instance(ctx.clone(), EventEmitter::new())?;
    let process = Object::from_value(process_class.into_value())?;

    let process_versions = Object::new(ctx.clone())?;
    // Report the compatibility ABI alongside the actual runtime. Consumers
    // use component names (particularly v8 and openssl) as feature probes.
    let version = |name: &str, value: &str| {
        process_versions.prop(name, Property::from(value).enumerable().configurable())
    };
    visit_versions(version)?;

    if let Some(n) = stats::exec_option("--stack-trace-limit").and_then(|n| n.parse::<i32>().ok()) {
        globals
            .get::<_, Object>("Error")?
            .set("stackTraceLimit", n.max(0))?;
    }
    if stats::has_exec_flag("--disallow-code-generation-from-strings") {
        unsafe {
            rquickjs::qjs::JS_SetCodegenFromStrings(ctx.as_raw().as_ptr(), false);
        }
    }
    let hr_time = Function::new(ctx.clone(), hr_time)?;
    hr_time.set("bigint", Func::from(hr_time_big_int))?;

    let release = Object::new(ctx.clone())?;
    release.prop("name", Property::from("lexe").enumerable().configurable())?;

    let mut args: Vec<String> = argv();
    let is_worker = stats::worker_argv().is_some();

    if let Some(arg) = args.get(1) {
        if !is_worker
            && args.len() >= 3
            && matches!(
                arg.as_str(),
                "-e" | "--eval" | "-p" | "--print" | "-pe" | "-ep"
            )
        {
            args.remove(1);
            args.remove(1);
        }
    }

    let env_proxy = build_env_proxy(ctx)?;

    let initial_argv0 = args.first().cloned().unwrap_or_default();
    if !is_worker {
        stats::init_title(initial_argv0.clone());
    }

    globals.prop(
        rquickjs::Symbol::new_global(ctx.clone(), "lexe.envProxy")?,
        Property::from(env_proxy.clone()),
    )?;
    let loads = Array::new(ctx.clone())?;
    let _ = ctx.store_userdata(ModuleLoads(loads.clone()));
    process.prop(
        "moduleLoadList",
        Property::from(loads).enumerable().configurable(),
    )?;
    lexe_utils::coverage::start(ctx, stats::worker_thread_id().unwrap_or_default())?;
    process.set("env", env_proxy)?;
    if stats::worker_thread_id().unwrap_or_default() == 0 {
        process.set("cwd", Func::from(cwd))?;
    } else {
        // Load before reading the directory so a racing chdir invalidates
        // this value on the next call. Never cache a failed lookup.
        let cached: Function = ctx.eval(
            r#"(read, AtomicsLoad) => {
          let generation, value;
          return function cwd() {
            const current = AtomicsLoad();
            if (generation !== current) {
              value = read();
              generation = current;
            }
            return value;
          };
        }"#,
        )?;
        process.set(
            "cwd",
            cached.call::<_, Function>((
                Func::from(cwd),
                Func::from(|| CWD_GENERATION.load(Ordering::Acquire) as f64),
            ))?,
        )?;
    }
    process.set("chdir", Func::from(chdir))?;
    process.prop("argv0", Property::from(initial_argv0.clone()).enumerable())?;
    process.set("execPath", stats::exec_path(&initial_argv0))?;
    process.set("execArgv", stats::exec_argv())?;
    for (option, key) in [
        ("--no-deprecation", "noDeprecation"),
        ("--trace-deprecation", "traceDeprecation"),
        ("--throw-deprecation", "throwDeprecation"),
    ] {
        if has_exec_flag(option) {
            process.set(key, true)?;
        }
    }
    // Lexe-legacy name kept for compatibility (ordinary writable data property).
    // Prefer process.pid for Node compatibility.
    process.set("id", process_id())?;
    process.set("domain", rquickjs::Null)?;
    // Node-standard pid: enumerable, non-writable, configurable.
    process.prop(
        "pid",
        Property::from(process_id()).enumerable().configurable(),
    )?;
    process.set("ppid", stats::parent_pid())?;
    process.set("argv", args)?;
    process.prop(
        "platform",
        Property::from(PLATFORM).enumerable().configurable(),
    )?;
    process.prop("arch", Property::from(ARCH).enumerable().configurable())?;
    process.set("hrtime", hr_time)?;
    process.set("uptime", Func::from(uptime))?;
    process.set("abort", Func::from(process_abort))?;
    process.prop(
        "release",
        Property::from(release).enumerable().configurable(),
    )?;
    process.prop(
        "version",
        Property::from(format!("v{NODE_COMPAT_VERSION}"))
            .enumerable()
            .configurable(),
    )?;
    process.prop(
        "versions",
        Property::from(process_versions).enumerable().configurable(),
    )?;

    let mem_fn = Function::new(ctx.clone(), stats::memory_usage)?;
    mem_fn.set("rss", Func::from(stats::memory_usage_rss))?;
    process.set("memoryUsage", mem_fn)?;
    process.set("cpuUsage", Func::from(stats::cpu_usage))?;
    process.set("threadCpuUsage", Func::from(stats::thread_cpu_usage))?;
    process.set("resourceUsage", Func::from(stats::resource_usage))?;
    process.set("constrainedMemory", Func::from(stats::constrained_memory))?;
    process.set("availableMemory", Func::from(stats::available_memory))?;
    process.set("umask", Func::from(stats::umask))?;
    if is_worker {
        // Workers own an ordinary copy. A later defineProperty on the
        // main thread's native descriptor would still call its OS setter.
        process.set("title", stats::get_title())?;
    } else {
        process.prop(
            "title",
            Accessor::new(
                |ctx| {
                    let _ctx: Ctx<'_> = ctx;
                    Ok::<String, Error>(stats::get_title())
                },
                |ctx, value: Coerced<String>| {
                    let _ctx: Ctx<'_> = ctx;
                    lexe_utils::trace_events::metadata("process_name", &value.0);
                    stats::set_title(value.0);
                    Ok::<(), Error>(())
                },
            )
            .configurable()
            .enumerable(),
        )?;
        // Keep the native process title live while exposing Node's writable
        // data descriptor. Reading the title never executes JavaScript.
        if unsafe {
            rquickjs::qjs::JS_MarkHostDataProperty(
                ctx.as_raw().as_ptr(),
                process.as_raw(),
                c"title".as_ptr(),
            )
        } < 0
        {
            return Err(Error::Exception);
        }
    }
    let debug_port: Function = ctx.eval(r#"(proc => {
      let port = 9229;
      Object.defineProperty(proc, "debugPort", {
        configurable: true, enumerable: true,
        get() { return port; },
        set(value) {
          if (typeof value === "symbol") throw new TypeError("Cannot convert a Symbol value to a number");
          const n = value | 0;
          if (n !== 0 && (n < 1024 || n > 65535))
            throw new RangeError("process.debugPort must be 0 or in range 1024 to 65535");
          port = n;
        },
      });
    })"#)?;
    debug_port.call::<_, ()>((process.clone(),))?;
    process.prop(
        "config",
        Property::from(stats::build_config_obj(ctx)?)
            .enumerable()
            .configurable(),
    )?;
    process.prop(
        "features",
        Property::from(stats::build_features_obj(ctx)?).enumerable(),
    )?;
    process.set("loadEnvFile", Func::from(stats::load_env_file))?;
    process.set(
        "getActiveResourcesInfo",
        Func::from(stats::get_active_resources_info),
    )?;
    let perm_val = stats::build_permission_obj(ctx)?;
    if !perm_val.is_undefined() {
        process.set("permission", perm_val)?;
    }

    let write_report_fn = Function::new(
        ctx.clone(),
        |ctx: Ctx<'_>, path: String, json: String, resource: String| {
            stats::write_report_file(&ctx, &path, &json, &resource)
        },
    )?;
    let iso_start = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as f64 * 1000.0)
        .unwrap_or(0.0);
    let extras_installer: Function = ctx.eval(PROCESS_EXTRAS_JS)?;
    extras_installer.call::<_, ()>((
        process.clone(),
        stats::source_maps_default(),
        write_report_fn,
        iso_start,
        stats::glibc_version_runtime(),
        lexe_utils::error::validators(ctx)?,
    ))?;

    process.prop(
        "exitCode",
        Accessor::new(
            |ctx| {
                struct Args<'js>(Ctx<'js>);
                let Args(ctx) = Args(ctx);
                lifecycle::exit_code(&ctx).into_js(&ctx)
            },
            |ctx, code| {
                struct Args<'js>(Ctx<'js>, Value<'js>);
                let Args(ctx, code) = Args(ctx, code);
                lifecycle::set_exit_code(&ctx, to_exit_code(&ctx, &code)?);
                Ok::<_, Error>(())
            },
        )
        .enumerable(),
    )?;
    process.set("exit", Func::from(exit))?;
    if has_exec_flag("--trace-exit") {
        let wrap: Function = ctx.eval(r#"((proc, threadId) => {
            const terminate = proc.exit;
            const origin = threadId ? "(node:" + proc.pid + ", thread:" + threadId + ")" : "(node:" + proc.pid + ")";
            proc.exit = function exit(...args) {
                proc._rawDebug(origin + " WARNING: Exited the environment with code " +
                    (args[0] ?? proc.exitCode ?? 0) + "\n" + new Error().stack);
                return terminate(...args);
            };
        })"#)?;
        wrap.call::<_, ()>((process.clone(), stats::worker_thread_id()))?;
    }
    process.set("reallyExit", Func::from(really_exit))?;
    process.set("openStdin", Func::from(open_stdin))?;
    // Resolve the executable before user code can replace intrinsics used
    // by deferred warnings and uncaught exception diagnostics.
    let executable = std::path::Path::new(&initial_argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("node");
    let command = rquickjs::String::from_str(
        ctx.clone(),
        executable.strip_suffix(".exe").unwrap_or(executable),
    )?;
    let warning: Function = ctx.eval(
        r#"
        ((proc, silent, trace, writeWarning, disabled, sync, bin) => {
          let showedHint = false;
          const isDisabled = disabled.includes.bind(disabled);
          const captureStackTrace = Error.captureStackTrace;
          return function emitWarning(warning, type, code, ctor) {
            if (proc.noDeprecation && type === "DeprecationWarning") return;
            let detail;
            if (type !== null && typeof type === "object" && !Array.isArray(type)) {
                detail = type.detail;
                ctor = type.ctor;
                code = type.code;
                type = type.type || "Warning";
            } else if (typeof type === "function") {
                ctor = type;
                type = code = undefined;
            }
            if (typeof code === "function") {
                ctor = code;
                code = undefined;
            }
            const invalid = (key, expected) => {
                const err = new TypeError('The "' + key + '" argument must be ' + expected);
                err.code = "ERR_INVALID_ARG_TYPE";
                throw err;
            };
            if (type !== undefined && typeof type !== "string") invalid("type", "a string");
            if (code !== undefined && typeof code !== "string") invalid("code", "a string");
            let error = warning;
            if (typeof warning === "string") {
                error = new Error(warning);
                error.name = type || "Warning";
                if (code !== undefined) error.code = code;
                if (typeof detail === "string") error.detail = detail;
                // Capture after setting the warning name. QuickJS eagerly
                // formats new Error() with the name it has at construction.
                captureStackTrace(error, typeof ctor === "function" ? ctor : emitWarning);
            } else if (!(warning instanceof Error)) {
                invalid("warning", "a string or an Error");
            }
            // Capture the policy before yielding. User code can reset both
            // flags between emitWarning() and the next tick.
            const deprecated = error.name === "DeprecationWarning";
            if (deprecated && proc.noDeprecation) return;
            if (deprecated && proc.throwDeprecation) {
                return proc.nextTick(() => { throw error; });
            }
            const deliver = () => {
                if (!silent && !isDisabled(error.name) && !isDisabled(error.code) && proc.env.NODE_NO_WARNINGS !== "1" && !(deprecated && proc.noDeprecation)) {
                    const code = error.code == null ? "" : "[" + error.code + "] ";
                    let text = "(node:" + proc.pid + ") " + code + error.name + ": " + error.message;
                    if ((trace || (deprecated && proc.traceDeprecation)) && typeof error.stack === "string") {
                        // A warning can carry the rejection's original stack.
                        // A multiline message can itself contain call sites.
                        const stack = error.stack;
                        text = "(node:" + proc.pid + ") " + code +
                          (stack.startsWith("    at ") ? error.name + ": " + error.message + "\n" : "") + stack;
                    } else if (!showedHint) {
                        showedHint = true;
                        const option = deprecated ? "--trace-deprecation" : "--trace-warnings";
                        text += "\n(Use `" + bin + " " + option + " ...` to show where the warning was created)";
                    }
                    if (error.detail) text += "\n" + error.detail;
                    if (!writeWarning(text)) proc.stderr.write(text + "\n");
                }
                proc.emit("warning", error);
            };
            if (sync) deliver();
            else proc.nextTick(deliver);
          };
        })
    "#,
    )?;
    let silent = if is_worker {
        has_exec_flag("--no-warnings")
    } else {
        no_warnings()
    };
    let trace = if is_worker {
        has_exec_flag("--trace-warnings")
    } else {
        TRACE_WARNINGS.load(Ordering::Relaxed)
    };
    let redirect = exec_option("--redirect-warnings")
        .or_else(|| env::var("NODE_REDIRECT_WARNINGS").ok())
        .filter(|s| !s.is_empty());
    let write_warning = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'_>, text: String| -> Result<bool> {
            use std::io::Write;
            let Some(path) = redirect.as_ref() else {
                return Ok(false);
            };
            lexe_utils::permissions::ensure_fs_write(&ctx, path)?;
            Ok(std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .and_then(|mut file| writeln!(file, "{text}"))
                .is_ok())
        },
    )?;
    let mut disabled = vec![];
    visit_exec_options(|name, val| {
        if let ("--disable-warning", Some(v)) = (name, val) {
            disabled.push(v.to_owned())
        }
    });
    let disabled = rquickjs::IntoJs::into_js(disabled, ctx)?;
    let sync_warning: Function = warning.call((
        process.clone(),
        silent,
        trace,
        write_warning.clone(),
        disabled.clone(),
        true,
        command.clone(),
    ))?;
    let _ = ctx.store_userdata(SyncWarning(sync_warning));
    let emit_warning: Function = warning.call((
        process.clone(),
        silent,
        trace,
        write_warning,
        disabled,
        false,
        command.clone(),
    ))?;
    process.set("emitWarning", emit_warning)?;
    let asm_warning: Function = ctx.eval(
        r#"(file, line) =>
        process.emitWarning(file + ":" + line + " Invalid asm.js: Invalid return type", "V8")"#,
    )?;
    unsafe {
        rquickjs::qjs::JS_SetAsmWarningHandler(
            ctx.as_raw().as_ptr(),
            asm_warning.as_value().as_raw(),
        );
    }
    process.set(
        "_kill",
        Func::from(|ctx, pid, signal| {
            if pid == process_id() as i32 {
                if let Some((_, enqueue)) =
                    ROUTED_SIGNAL.get().filter(|(number, _)| *number == signal)
                {
                    enqueue();
                    return Ok(0i32);
                }
            }
            signals::kill(&ctx, pid, signal, false).map(|_| {
                if pid == process_id() as i32 && signal > 0 {
                    if let Some(notify) = SELF_SIGNAL.get() {
                        notify(signal)
                    }
                }
                0i32
            })
        }),
    )?;

    #[cfg(unix)]
    {
        process.set("getuid", Func::from(getuid))?;
        process.set("getgid", Func::from(getgid))?;
        process.set("geteuid", Func::from(geteuid))?;
        process.set("getegid", Func::from(getegid))?;
        process.set("getgroups", Func::from(getgroups))?;
        process.set("setgroups", Func::from(unix::setgroups))?;
        process.set("initgroups", Func::from(unix::initgroups))?;
        process.set("execve", Func::from(unix::execve))?;
    }
    #[cfg(unix)]
    let set_id = Function::new(ctx.clone(), unix::set_id)?;
    #[cfg(not(unix))]
    let set_id = Value::new_undefined(ctx.clone());
    let mut options = rquickjs::context::EvalOptions::default();
    options.filename = Some("node:internal/process/per_thread".into());
    let install: Function = ctx.eval_with_options(include_str!("platform.js"), options)?;
    install.call::<_, ()>((
        process.clone(),
        lexe_utils::error::validators(ctx)?,
        Func::from(|v| signals::parse_signal(Some(v))),
        Func::from(|message: String| {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "{message}");
        }),
        set_id,
        rquickjs::function::Flat((Func::from(open_stdio), Func::from(lexe_tty::isatty))),
        rquickjs::function::Flat((
            Func::from(stats::build_allowed_env_flags),
            pending_deprecation(ctx),
        )),
    ))?;

    let handles: Function = ctx.eval(include_str!("active_handles.js"))?;
    let register: Function =
        handles.call((process.clone(), Func::from(stats::active_handle_ids)))?;
    ctx.store_userdata(lexe_utils::event_loop::RegisterHandle(register))
        .map_err(|_| Exception::throw_message(ctx, "Failed to initialize active handles"))?;

    fn throw_site(error: Value<'_>) -> Result<Value<'_>> {
        let ctx = error.ctx();
        // The location has no references to user properties or stack hooks.
        let site = unsafe { rquickjs::qjs::JS_GetThrowSite(ctx.as_raw().as_ptr(), error.as_raw()) };
        if unsafe { rquickjs::qjs::JS_IsException(site) } {
            return Err(Error::Exception);
        }
        Ok(unsafe { Value::from_raw(ctx.clone(), site) })
    }
    fn take_throw_trace(ctx: Ctx<'_>) -> Value<'_> {
        // QuickJS transfers a string owned by this context (or undefined).
        unsafe {
            let trace = rquickjs::qjs::JS_TakeThrowTrace(ctx.as_raw().as_ptr());
            Value::from_raw(ctx, trace)
        }
    }
    let trace_uncaught = has_exec_flag("--trace-uncaught") && !has_exec_flag("--no-trace-uncaught");
    unsafe { rquickjs::qjs::JS_SetTraceUncaught(ctx.as_raw().as_ptr(), trace_uncaught) };
    let install_ticks: Function = ctx.eval(include_str!("next_tick.js"))?;
    let prepare: Function = install_ticks.call((
        process.clone(),
        Func::from(queue_tick),
        Func::from(tick_id),
        Func::from(fatal_exit),
        Func::from(saved_error_stack),
        Func::from(take_throw_trace),
        rquickjs::function::Flat((
            trace_uncaught,
            command,
            Func::from(failed_module),
            Func::from(throw_site),
            lexe_utils::ctx::host_data(ctx)?,
        )),
    ))?;
    unsafe {
        rquickjs::qjs::JS_MarkIntrinsic(ctx.as_raw().as_ptr(), prepare.as_raw());
        rquickjs::qjs::JS_SetDefaultPrepareStackTrace(ctx.as_raw().as_ptr(), prepare.as_raw())
    };

    if stats::worker_thread_id().unwrap_or_default() == 0 && lexe_utils::permissions::is_enabled() {
        let emit: Function = process.get("emitWarning")?;
        for (scope, flag) in [
            ("addon", "--allow-addons"),
            ("child", "--allow-child-process"),
            ("wasi", "--allow-wasi"),
            ("worker", "--allow-worker"),
        ] {
            if lexe_utils::permissions::has(scope, None) {
                let warning = format!("The flag {flag} must be used with extreme caution. It could invalidate the permission model.");
                emit.call::<_, ()>((warning, "SecurityWarning"))?;
            }
        }
    }

    #[cfg(feature = "napi")]
    {
        process.set("dlopen", Func::from(dlopen))?;
    }

    globals.prop(
        rquickjs::Symbol::new_global(ctx.clone(), "lexe.process")?,
        Property::from(process.clone()),
    )?;
    globals.set("process", process)?;

    Ok(())
}

pub struct ProcessModule;

const PROCESS_EXTRAS_JS: &str = r#"(function () {
  return function installProcessExtras(proc, initialSourceMapsEnabled, writeReportHost, startMs, glibcVersionRuntime, validators) {
    "use strict";

    // --- Uncaught exception capture callback ---
    let captureCallback = null;
    const symCapture = Symbol.for("lexe.invokeUncaughtCapture");
    Object.defineProperty(proc, symCapture, {
      enumerable: false,
      configurable: true,
      value(err) {
        if (typeof captureCallback !== "function") return false;
        captureCallback(err);
        return true;
      },
    });
    Object.defineProperty(proc, Symbol.for("lexe.checkDomain"), {
      value() {
        if (captureCallback === null) return;
        const error = new Error("A callback was registered through process.setUncaughtExceptionCaptureCallback(), which is mutually exclusive with using the `domain` module");
        error.code = "ERR_DOMAIN_CALLBACK_NOT_AVAILABLE";
        throw error;
      },
    });
    proc.setUncaughtExceptionCaptureCallback = function setUncaughtExceptionCaptureCallback(fn) {
      if (fn === null) {
        captureCallback = null;
        return;
      }
      if (typeof fn !== "function") {
        throw validators.invalidType("fn","of type function or null",fn);
      }
      if (captureCallback !== null) {
        const err = new Error(
          "process.setupUncaughtExceptionCapture() was called while a capture callback was already active"
        );
        err.code = "ERR_UNCAUGHT_EXCEPTION_CAPTURE_ALREADY_SET";
        throw err;
      }
      captureCallback = fn;
    };
    proc.hasUncaughtExceptionCaptureCallback = function hasUncaughtExceptionCaptureCallback() {
      return captureCallback !== null;
    };

    // --- Source maps state shared with node:module ---
    const symSourceMaps = Symbol.for("lexe.sourceMapsSupport");
    Object.defineProperty(proc, symSourceMaps, {
      enumerable: false,
      configurable: true,
      writable: true,
      value: Object.freeze({
        __proto__: null,
        enabled: Boolean(initialSourceMapsEnabled),
        nodeModules: Boolean(initialSourceMapsEnabled),
        generatedCode: Boolean(initialSourceMapsEnabled),
      }),
    });
    proc.setSourceMapsEnabled = function setSourceMapsEnabled(val) {
      if (typeof val !== "boolean") {
        const err = new TypeError('The "val" argument must be of type boolean');
        err.code = "ERR_INVALID_ARG_TYPE";
        Object.defineProperty(err, "toString", {
          value() {return this.name+" ["+this.code+"]: "+this.message;}, configurable:true, writable:true
        });
        throw err;
      }
      proc[symSourceMaps] = Object.freeze({
        __proto__: null,
        enabled: val,
        nodeModules: val,
        generatedCode: val,
      });
    };
    Object.defineProperty(proc, "sourceMapsEnabled", {
      enumerable: true,
      configurable: true,
      get() {
        return Boolean(proc[symSourceMaps] && proc[symSourceMaps].enabled);
      },
    });

    // --- process.ref() / process.unref() ---
    for (const method of ["ref", "unref"]) {
      const symbol = Symbol.for("nodejs." + method);
      proc[method] = (target) => {
        const fn = target?.[symbol] ?? target?.[method];
        if (typeof fn === "function") fn.call(target);
      };
    }

    // --- process.finalization ---
    const registrations = { beforeExit: new Set(), exit: new Set() };
    const handlers = {
      beforeExit: () => finalize("beforeExit"),
      exit: () => finalize("exit"),
    };
    const collected = new FinalizationRegistry(removeRegistration);
    function removeRegistration(item) {
      const { event } = item;
      const group = registrations[event];
      if (group.delete(item) && !group.size) proc.removeListener(event, handlers[event]);
    }
    function finalize(event) {
      const group = registrations[event];
      for (const item of [...group]) {
        if (!group.delete(item)) continue;
        collected.unregister(item);
        const target = item.ref.deref();
        if (target !== undefined) item.shutdown(target, event);
      }
    }
    function registerFinalizer(event, obj, shutdown) {
      if (!obj || (typeof obj !== "object" && typeof obj !== "function"))
        throw validators.invalidType("obj", "of type object", obj);
      validators.validateFunction(shutdown, "fn");
      const group = registrations[event];
      if (!group.size) proc.once(event, handlers[event]);
      const item = { ref: new WeakRef(obj), shutdown, event };
      collected.register(obj, item, item);
      group.add(item);
      // QuickJS normally frees an unreferenced object at the end of the
      // current job. Keep it eligible for shutdown until the next tracing
      // collection, like Node, without retaining it in the registry.
      const untilGC = { obj };
      untilGC.self = untilGC;
    }
    proc.finalization = {
      register(obj, shutdown) { registerFinalizer("exit", obj, shutdown); },
      registerBeforeExit(obj, shutdown) { registerFinalizer("beforeExit", obj, shutdown); },
      unregister(obj) {
        for (const group of Object.values(registrations)) {
          for (const item of group) {
            const target = item.ref.deref();
            if (target !== undefined && target !== obj) continue;
            collected.unregister(item);
            removeRegistration(item);
          }
        }
      },
    };

    // --- process.report ---
    const report = {
      compact: false,
      directory: "",
      filename: "",
      excludeEnv: false,
      excludeNetwork: false,
      reportOnFatalError: false,
      reportOnSignal: false,
      reportOnUncaughtException: false,
      signal: "SIGUSR2",
      getReport(err) {
        const now = new Date();
        const jsStack = err instanceof Error || (err && typeof err === "object" && ("message" in err || "stack" in err))
          ? {
              message: String(err.message || err),
              stack: typeof err.stack === "string" ? err.stack.split("\n") : [],
            }
          : { message: "No error" };
        let envCopy = {};
        if (!report.excludeEnv && proc.env) {
          envCopy = { ...proc.env };
        }
        return {
          header: {
            reportVersion: 5,
            event: "JavaScript API",
            trigger: "GetReport",
            filename: report.filename || null,
            dumpEventTime: now.toISOString(),
            dumpEventTimeStamp: String(now.getTime() || Math.floor(startMs)),
            processId: proc.pid,
            cwd: proc.cwd(),
            commandLine: Array.isArray(proc.argv) ? proc.argv.slice() : [],
            nodejsVersion: proc.version,
            wordSize: 64,
            arch: proc.arch,
            platform: proc.platform,
            componentVersions: { ...proc.versions },
            release: { ...proc.release },
            ...(glibcVersionRuntime ? { glibcVersionRuntime } : {}),
          },
          javascriptStack: jsStack,
          resourceUsage: proc.resourceUsage(),
          environmentVariables: envCopy,
          libuv: [],
          sharedObjects: [],
        };
      },
      writeReport(filename, err) {
        let targetName = filename;
        let targetErr = err;
        if (filename !== undefined && typeof filename !== "string") {
          targetErr = filename;
          targetName = undefined;
        }
        let resolvedName = targetName || report.filename;
        if (!resolvedName) {
          const d = new Date();
          const pad = (n, w = 2) => String(n).padStart(w, "0");
          const datePart = `${d.getUTCFullYear()}${pad(d.getUTCMonth() + 1)}${pad(d.getUTCDate())}`;
          const timePart = `${pad(d.getUTCHours())}${pad(d.getUTCMinutes())}${pad(d.getUTCSeconds())}`;
          resolvedName = `report.${datePart}.${timePart}.${proc.pid}.0.001.json`;
        }
        const sep = proc.platform === "win32" ? "\\" : "/";
        const baseDir = report.directory || proc.cwd();
        const isAbs = resolvedName.startsWith("/") || resolvedName.startsWith("\\") || /^[A-Za-z]:[\\/]/.test(resolvedName);
        const fullPath = isAbs ? resolvedName : `${baseDir.replace(/[\\/]+$/, "")}${sep}${resolvedName}`;
        const data = report.getReport(targetErr);
        data.header.trigger = "WriteReport";
        data.header.filename = fullPath;
        const json = report.compact ? JSON.stringify(data) : JSON.stringify(data, null, 2);
        writeReportHost(fullPath, json, targetName || report.filename || baseDir);
        return fullPath;
      },
    };
    Object.defineProperty(proc, "report", {
      enumerable: true, configurable: true, get() { return report; },
    });
  };
})()"#;

impl ModuleDef for ProcessModule {
    fn declare(declare: &Declarations) -> Result<()> {
        if lexe_utils::permissions::is_enabled() {
            declare.declare("permission")?;
        }
        for &name in PROCESS_NAMED_EXPORTS {
            declare.declare(name)?;
        }

        #[cfg(feature = "napi")]
        {
            for &name in PROCESS_NAPI_EXPORTS {
                declare.declare(name)?;
            }
        }

        for &name in EVENT_EMITTER_METHODS {
            declare.declare(name)?;
        }

        #[cfg(unix)]
        {
            for &name in PROCESS_UNIX_EXPORTS {
                declare.declare(name)?;
            }
        }

        declare.declare("getBuiltinModule")?;
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let process = process_object(ctx)?;

        // Only export the fixed declared surface. Do not iterate runtime keys —
        // user-added enumerable properties must not break module evaluation.
        if lexe_utils::permissions::is_enabled() {
            exports.export("permission", process.get::<_, Value>("permission")?)?;
        }
        for &name in PROCESS_NAMED_EXPORTS {
            let value: Value = process.get(name)?;
            exports.export(name, value)?;
        }
        #[cfg(feature = "napi")]
        {
            for &name in PROCESS_NAPI_EXPORTS {
                let value: Value = process.get(name)?;
                exports.export(name, value)?;
            }
        }
        for &name in EVENT_EMITTER_METHODS {
            let value: Value = process.get(name)?;
            exports.export(name, value)?;
        }
        #[cfg(unix)]
        {
            for &name in PROCESS_UNIX_EXPORTS {
                let value: Value = process.get(name)?;
                exports.export(name, value)?;
            }
        }

        let get_builtin = process
            .get::<_, Value>("getBuiltinModule")
            .unwrap_or_else(|_| Value::new_undefined(ctx.clone()));
        exports.export("getBuiltinModule", get_builtin)?;
        exports.export("default", process)?;

        Ok(())
    }
}

impl From<ProcessModule> for ModuleInfo<ProcessModule> {
    fn from(val: ProcessModule) -> Self {
        ModuleInfo {
            name: "process",
            module: val,
        }
    }
}

#[cfg(test)]
mod tests {
    use lexe_test::{call_test, test_async_with, ModuleEvaluator};

    use super::*;

    #[tokio::test]
    async fn test_hr_time() {
        time::init();
        test_async_with(|ctx| {
            Box::pin(async move {
                init(&ctx).unwrap();
                ModuleEvaluator::eval_rust::<ProcessModule>(ctx.clone(), "process")
                    .await
                    .unwrap();

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test",
                    r#"
                        import { hrtime } from 'process';

                        export async function test() {
                            // TODO: Delaying with setTimeout
                            for(let i=0; i < (1<<20); i++){}
                            return hrtime()

                        }
                    "#,
                )
                .await
                .unwrap();
                let result = call_test::<Vec<u32>, _>(&ctx, &module, ()).await;
                assert_eq!(result.len(), 2);
                assert_eq!(result[0], 0);
                assert!(result[1] > 0);
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_hr_time_bigint() {
        time::init();
        test_async_with(|ctx| {
            Box::pin(async move {
                init(&ctx).unwrap();
                ModuleEvaluator::eval_rust::<ProcessModule>(ctx.clone(), "process")
                    .await
                    .unwrap();

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test",
                    r#"
                        import { hrtime } from 'process';

                        export async function test() {
                            // TODO: Delaying with setTimeout
                            for(let i=0; i < (1<<20); i++){}
                            return hrtime.bigint()

                        }
                    "#,
                )
                .await
                .unwrap();
                let result = call_test::<Coerced<i64>, _>(&ctx, &module, ()).await;
                assert!(result.0 > 0);
            })
        })
        .await;
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[tokio::test]
    async fn test_report_header_glibc_version_runtime() {
        time::init();
        test_async_with(|ctx| {
            Box::pin(async move {
                init(&ctx).unwrap();
                let ver: String = ctx
                    .eval("process.report.getReport().header.glibcVersionRuntime || ''")
                    .unwrap();
                assert!(
                    !ver.is_empty() && ver.contains('.'),
                    "expected glibc version string, got: {ver:?}"
                );
            })
        })
        .await;
    }
}
