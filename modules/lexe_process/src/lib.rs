// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::env;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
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
static SELF_SIGNAL: OnceLock<fn(i32)> = OnceLock::new();
pub fn observe_self_signals(callback: fn(i32)) {
    let _ = SELF_SIGNAL.set(callback);
}
static PROCESS_ARGV: OnceLock<Vec<String>> = OnceLock::new();

pub static NO_WARNINGS: AtomicBool = AtomicBool::new(false);
pub static TRACE_WARNINGS: AtomicBool = AtomicBool::new(false);

pub mod lifecycle;
mod stats;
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
    "permission",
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
    eprintln!("{message}");
    if matches!(status, 1 | 7) && has_exec_flag("--abort-on-uncaught-exception") {
        std::process::abort();
    }
    exit(ctx.clone(), Opt(Some(Value::new_int(ctx, status))))
}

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
    // Stable Node-like format: "ENOENT: <os message>, chdir '<path>'"
    let message = format!("{code}: {error}, chdir '{path}'");
    let exception = Exception::from_message(ctx.clone(), &message)?;
    exception.as_object().set("code", code)?;
    exception.as_object().set("path", path)?;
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

    match env::set_current_dir(&path) {
        Ok(()) => Ok(()),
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
        std::process::exit(code);
    }

    let process = process_object(&ctx)?;
    let _ = lifecycle::run_finalization_phase(&ctx, "exit");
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
    std::process::exit(resolved)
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

fn build_env_proxy<'js>(ctx: &Ctx<'js>) -> Result<Value<'js>> {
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

    let factory: Function = ctx.eval(
        r#"(function(getFn, setFn, hasFn, delFn, keysFn) {
          const { getOwnPropertyDescriptor, defineProperty } = Reflect;
          const { hasOwn } = Object;
          return new Proxy({}, {
            get(t, p) { return typeof p === "string" && hasFn(p) ? getFn(p) : t[p]; },
            set(_t, p, v) { if (typeof p === "symbol") throw new TypeError("Cannot convert a Symbol value to a string"); setFn(p, `${v}`); return true; },
            has(t, p) { return (typeof p === "string" && hasFn(p)) || p in t; },
            deleteProperty(t, p) { if (typeof p === "string") delFn(p); else return delete t[p]; return true; },
            ownKeys() { return keysFn(); },
            getOwnPropertyDescriptor(t, p) {
              if (typeof p !== "string") return getOwnPropertyDescriptor(t, p);
              const v = getFn(p);
              return v === undefined ? undefined : { value: v, writable: true, enumerable: true, configurable: true };
            },
            defineProperty(t, p, desc) {
              if (typeof p !== "string") return defineProperty(t, p, desc);
              if (!hasOwn(desc, "value") || !desc.configurable || !desc.enumerable || !desc.writable) {
                const reason = hasOwn(desc, "get") || hasOwn(desc, "set")
                  ? "does not accept an accessor(getter/setter) descriptor"
                  : "only accepts a configurable, writable, and enumerable data descriptor";
                throw Object.assign(new TypeError("'process.env' " + reason), {
                  code: "ERR_INVALID_OBJECT_DEFINE_PROPERTY"
                });
              }
              setFn(p, `${desc.value}`);
              return true;
            },
          });
        })"#,
    )?;
    factory.call((env_get, env_set, env_has, env_del, env_keys))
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
    version("node", NODE_COMPAT_VERSION)?;
    version("lexe", VERSION)?;
    let qjs_version = unsafe { std::ffi::CStr::from_ptr(rquickjs::qjs::JS_GetVersion()) };
    version("quickjs", &qjs_version.to_string_lossy())?;
    version("modules", &NODE_MODULE_VERSION.to_string())?;
    #[cfg(feature = "napi")]
    version("napi", &lexe_napi::NAPI_VERSION.to_string())?;
    version("cjs_module_lexer", "2.1.0")?;
    version("sqlite", "3.50.1")?;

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
    stats::init_title(initial_argv0.clone());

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
    process.set("env", env_proxy)?;
    process.set("cwd", Func::from(cwd))?;
    process.set("chdir", Func::from(chdir))?;
    process.set("argv0", initial_argv0.clone())?;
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
    // Node-standard pid: enumerable, non-writable, configurable.
    process.prop(
        "pid",
        Property::from(process_id()).enumerable().configurable(),
    )?;
    process.prop(
        "ppid",
        Property::from(stats::parent_pid())
            .enumerable()
            .configurable(),
    )?;
    process.set("argv", args)?;
    process.set("platform", PLATFORM)?;
    process.set("arch", ARCH)?;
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
    process.prop(
        "title",
        Accessor::new(
            |ctx| {
                let _ctx: Ctx<'_> = ctx;
                Ok::<String, Error>(stats::get_title())
            },
            |ctx, value: Coerced<String>| {
                let _ctx: Ctx<'_> = ctx;
                if stats::worker_argv().is_none() {
                    stats::set_title(value.0);
                }
                Ok::<(), Error>(())
            },
        )
        .configurable()
        .enumerable(),
    )?;
    process.set("debugPort", 9229i32)?;
    process.set("config", stats::build_config_obj(ctx)?)?;
    process.set("features", stats::build_features_obj(ctx)?)?;
    process.set(
        "allowedNodeEnvironmentFlags",
        stats::build_allowed_env_flags(ctx)?,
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

    let write_report_fn =
        Function::new(ctx.clone(), |ctx: Ctx<'_>, path: String, json: String| {
            stats::write_report_file(&ctx, &path, &json)
        })?;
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
    let warning: Function = ctx.eval(
        r#"
        ((proc, silent, trace, writeWarning, disabled, sync) => {
          const isDisabled = disabled.includes.bind(disabled);
          return function emitWarning(warning, type, code) {
            if (proc.noDeprecation && type === "DeprecationWarning") return;
            let detail;
            if (type !== null && typeof type === "object" && !Array.isArray(type)) {
                detail = type.detail;
                code = type.code;
                type = type.type || "Warning";
            } else if (typeof type === "function") {
                type = code = undefined;
            }
            if (typeof code === "function") code = undefined;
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
                        const frames = error.stack.split("\n").filter(line =>
                            /^\s+at /.test(line) && !/^\s+at emitWarning /.test(line));
                        for (const frame of frames) {
                            text += "\n" + frame.replace(/at <anonymous> \((.+\.c?js:\d+:\d+)\)/, "at Object.<anonymous> ($1)");
                        }
                    }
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
    ))?;
    let _ = ctx.store_userdata(SyncWarning(sync_warning));
    let emit_warning: Function = warning.call((
        process.clone(),
        silent,
        trace,
        write_warning,
        disabled,
        false,
    ))?;
    process.set("emitWarning", emit_warning)?;
    process.set(
        "_kill",
        Func::from(|ctx, pid, signal| {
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
    ))?;

    let handles: Function = ctx.eval(include_str!("active_handles.js"))?;
    let register: Function =
        handles.call((process.clone(), Func::from(stats::active_handle_ids)))?;
    ctx.store_userdata(lexe_utils::event_loop::RegisterHandle(register))
        .map_err(|_| Exception::throw_message(ctx, "Failed to initialize active handles"))?;

    let install_ticks: Function = ctx.eval(include_str!("next_tick.js"))?;
    install_ticks.call::<_, ()>((
        process.clone(),
        Func::from(queue_tick),
        Func::from(tick_id),
        Func::from(fatal_exit),
        Func::from(saved_error_stack),
    ))?;

    #[cfg(feature = "napi")]
    {
        process.set("dlopen", Func::from(dlopen))?;
    }

    // Real TTY/stdio streams (Node-compatible ReadStream / WriteStream).
    let stdin = lexe_tty::ReadStream::new(ctx.clone(), 0)?;
    if stdin.borrow().is_tty() {
        process.set("stdin", stdin)?;
    } else {
        let install: Function = ctx.eval(include_str!("stdin.js"))?;
        install.call::<_, ()>((process.clone(), stdin))?;
    }
    for (name, fd) in [("stdout", 1), ("stderr", 2)] {
        let stream = lexe_tty::WriteStream::new(ctx.clone(), fd)?;
        stream.set("_isStdio", true)?;
        process.set(name, stream)?;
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
        nodeModules: false,
        generatedCode: false,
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
      const prev = proc[symSourceMaps] || { nodeModules: false, generatedCode: false };
      proc[symSourceMaps] = Object.freeze({
        __proto__: null,
        enabled: val,
        nodeModules: Boolean(prev.nodeModules),
        generatedCode: Boolean(prev.generatedCode),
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
    const entries = [];
    const validateFinalizationArgs = (ref, shutdown) => {
      if ((typeof ref !== "object" && typeof ref !== "function" && typeof ref !== "symbol") || ref === null) {
        const err = new TypeError('The "ref" argument must be an object, function, or symbol');
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
      if (typeof shutdown !== "function") {
        const err = new TypeError('The "shutdown" argument must be of type function');
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
    };
    const isSymbolTarget = (v) => typeof v === "symbol";
    const symRunFinalization = Symbol.for("lexe.runFinalization");
    Object.defineProperty(proc, symRunFinalization, {
      enumerable: false,
      configurable: true,
      value(phase) {
        for (let i = entries.length - 1; i >= 0; i--) {
          const item = entries[i];
          if (phase === "beforeExit" && !item.beforeExit) continue;
          const target = item.weak ? item.weak.deref() : item.raw;
          if (phase === "beforeExit" && !item.firedBeforeExit) {
            item.firedBeforeExit = true;
            if (target !== undefined) {
              try { item.shutdown(target, "beforeExit"); } catch {}
            }
          } else if (phase === "exit") {
            entries.splice(i, 1);
            if (target !== undefined) {
              try { item.shutdown(target, "exit"); } catch {}
            }
          }
        }
      },
    });
    proc.finalization = {
      register(ref, shutdown) {
        validateFinalizationArgs(ref, shutdown);
        entries.push({
          weak: isSymbolTarget(ref) ? null : new WeakRef(ref),
          raw: isSymbolTarget(ref) ? ref : undefined,
          shutdown,
          beforeExit: false,
          firedBeforeExit: false,
        });
      },
      registerBeforeExit(ref, shutdown) {
        validateFinalizationArgs(ref, shutdown);
        entries.push({
          weak: isSymbolTarget(ref) ? null : new WeakRef(ref),
          raw: isSymbolTarget(ref) ? ref : undefined,
          shutdown,
          beforeExit: true,
          firedBeforeExit: false,
        });
      },
      unregister(ref) {
        for (let i = entries.length - 1; i >= 0; i--) {
          const item = entries[i];
          const target = item.weak ? item.weak.deref() : item.raw;
          if (target === undefined || target === ref) {
            entries.splice(i, 1);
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
        writeReportHost(fullPath, json);
        return fullPath;
      },
    };
    proc.report = report;
  };
})()"#;

impl ModuleDef for ProcessModule {
    fn declare(declare: &Declarations) -> Result<()> {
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
