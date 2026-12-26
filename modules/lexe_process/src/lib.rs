// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::env;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::UNIX_EPOCH;

use std::sync::OnceLock;

use lexe_events::{Emitter, EventEmitter};
use lexe_hooking::{allocate_hook_resource_id, invoke_async_hook, HookType};
use lexe_utils::env_store::env_store_handle;
use lexe_utils::provider::ProviderType;
use lexe_utils::signals;

use lexe_utils::primordials::{BasePrimordials, Primordial};
pub use lexe_utils::sysinfo;
use lexe_utils::{
    module::ModuleInfo,
    result::ResultExt,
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
static PROCESS_ARGV: OnceLock<Vec<String>> = OnceLock::new();

pub static NO_WARNINGS: AtomicBool = AtomicBool::new(false);
pub static TRACE_WARNINGS: AtomicBool = AtomicBool::new(false);

pub mod lifecycle;
mod stats;

pub use stats::{
    exec_argv, has_exec_flag, set_exec_argv, set_source_maps_default, set_worker_args,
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
    "openStdin",
    "kill",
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

fn tick_id(ctx: Ctx<'_>) -> Result<usize> {
    if !lexe_hooking::is_async_tracking_active(&ctx) {
        return Ok(0);
    }
    let uid = allocate_hook_resource_id();
    invoke_async_hook(&ctx, HookType::Init, ProviderType::TickObject, uid)?;
    Ok(uid)
}

fn queue_tick<'js>(ctx: Ctx<'js>, cb: Function<'js>) -> Result<()> {
    lexe_utils::ctx::enqueue_host_job(ctx, cb, false)
}

fn fatal_exit<'js>(ctx: Ctx<'js>, message: String, error: Value<'js>) -> Result<()> {
    if let Some(worker) = lifecycle::WorkerExit::current(&ctx) {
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
    exit(ctx.clone(), Opt(Some(Value::new_int(ctx, 1))))
}

fn cwd(ctx: Ctx<'_>) -> Result<String> {
    env::current_dir()
        .or_throw(&ctx)
        .map(|path| path.to_string_lossy().to_string())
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
    let Some(value) = path.0 else {
        return Err(Exception::throw_type(
            &ctx,
            "The \"directory\" argument must be of type string",
        ));
    };

    let Some(js_string) = value.as_string() else {
        return Err(Exception::throw_type(
            &ctx,
            "The \"directory\" argument must be of type string",
        ));
    };

    let path = js_string.to_string()?;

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
            "The value of 'code' must be a safe integer",
        ));
    }
    Ok(Some(number as i64 as i32))
}

/// Synchronously emit `process` `"exit"` without terminating the process.
pub(crate) fn emit_exit<'js>(ctx: &Ctx<'js>, process: &Object<'js>, code: i32) -> Result<()> {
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

    let process: Object = ctx.globals().get("process")?;
    let _ = lifecycle::run_finalization_phase(&ctx, "exit");
    let _ = emit_exit(&ctx, &process, code);
    std::process::exit(code)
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
    let process: Object = ctx.globals().get("process")?;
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
    let Ok(process) = ctx.globals().get::<_, Object>("process") else {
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
    let env_set = Function::new(ctx.clone(), move |key: String, val: String| {
        let map = h_set.0.read().unwrap().clone();
        map.write().unwrap().insert(key, val);
        Ok::<(), Error>(())
    })?;
    let env_has = Function::new(ctx.clone(), move |key: String| {
        let map = h_has.0.read().unwrap().clone();
        let guard = map.read().unwrap();
        Ok::<bool, Error>(guard.contains_key(&key))
    })?;
    let env_del = Function::new(ctx.clone(), move |key: String| {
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
          return new Proxy({}, {
            get(t, p) { return typeof p === "string" ? getFn(p) : Reflect.get(t, p); },
            set(_t, p, v) { if (typeof p === "string") setFn(p, String(v)); return true; },
            has(t, p) { return typeof p === "string" ? hasFn(p) : Reflect.has(t, p); },
            deleteProperty(t, p) { if (typeof p === "string") delFn(p); else return Reflect.deleteProperty(t, p); return true; },
            ownKeys() { return keysFn(); },
            getOwnPropertyDescriptor(t, p) {
              if (typeof p !== "string") return Reflect.getOwnPropertyDescriptor(t, p);
              const v = getFn(p);
              return v === undefined ? undefined : { value: v, writable: true, enumerable: true, configurable: true };
            },
            defineProperty(t, p, desc) {
              if (typeof p !== "string") return Reflect.defineProperty(t, p, desc);
              if (!Object.hasOwn(desc, "value") || !desc.configurable || !desc.enumerable || !desc.writable) {
                const reason = Object.hasOwn(desc, "get") || Object.hasOwn(desc, "set")
                  ? "does not accept an accessor(getter/setter) descriptor"
                  : "only accepts a configurable, writable, and enumerable data descriptor";
                throw Object.assign(new TypeError("'process.env' " + reason), {
                  code: "ERR_INVALID_OBJECT_DEFINE_PROPERTY"
                });
              }
              setFn(p, String(desc.value));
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
fn setuid(id: u32) -> i32 {
    unsafe { libc::setuid(id) }
}

#[cfg(unix)]
fn setgid(id: u32) -> i32 {
    unsafe { libc::setgid(id) }
}

#[cfg(unix)]
fn seteuid(id: u32) -> i32 {
    unsafe { libc::seteuid(id) }
}

#[cfg(unix)]
fn setegid(id: u32) -> i32 {
    unsafe { libc::setegid(id) }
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

#[cfg(unix)]
fn resolve_gid(ctx: &Ctx<'_>, val: Value<'_>) -> Result<libc::gid_t> {
    if let Some(n) = val.as_int() {
        return Ok(n as libc::gid_t);
    }
    if let Some(f) = val.as_number() {
        if f.is_finite() && f >= 0.0 {
            return Ok(f as libc::gid_t);
        }
    }
    if let Some(s) = val.as_string() {
        let name = s.to_string()?;
        let cname = std::ffi::CString::new(name.as_str())
            .map_err(|_| Exception::throw_type(ctx, "group name contains NUL bytes"))?;
        let grp = unsafe { libc::getgrnam(cname.as_ptr()) };
        if grp.is_null() {
            return Err(Exception::throw_message(
                ctx,
                &format!("setgroups: group '{name}' does not exist"),
            ));
        }
        return Ok(unsafe { (*grp).gr_gid });
    }
    Err(Exception::throw_type(
        ctx,
        "group argument must be a number or string",
    ))
}

#[cfg(unix)]
fn setgroups<'js>(ctx: Ctx<'js>, groups: Array<'js>) -> Result<()> {
    let mut gids = Vec::with_capacity(groups.len());
    for item in groups.iter::<Value>() {
        gids.push(resolve_gid(&ctx, item?)?);
    }
    let rc = unsafe { libc::setgroups(gids.len() as _, gids.as_ptr()) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(Exception::throw_message(&ctx, &format!("setgroups: {err}")));
    }
    Ok(())
}

#[cfg(unix)]
fn initgroups<'js>(ctx: Ctx<'js>, user: Value<'js>, extra_group: Value<'js>) -> Result<()> {
    let gid = resolve_gid(&ctx, extra_group)?;
    let uname = if let Some(s) = user.as_string() {
        s.to_string()?
    } else if let Some(uid) = user.as_int() {
        let pw = unsafe { libc::getpwuid(uid as libc::uid_t) };
        if pw.is_null() {
            return Err(Exception::throw_message(
                &ctx,
                &format!("initgroups: uid {uid} not found"),
            ));
        }
        unsafe { std::ffi::CStr::from_ptr((*pw).pw_name) }
            .to_string_lossy()
            .into_owned()
    } else {
        return Err(Exception::throw_type(
            &ctx,
            "user argument must be a string or number",
        ));
    };
    let cuser = std::ffi::CString::new(uname.as_str())
        .map_err(|_| Exception::throw_type(&ctx, "user contains NUL bytes"))?;
    let rc = unsafe { libc::initgroups(cuser.as_ptr(), gid as _) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(Exception::throw_message(
            &ctx,
            &format!("initgroups: {err}"),
        ));
    }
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
    process_versions.set("lexe", VERSION)?;
    process_versions.set("node", NODE_COMPAT_VERSION)?;
    process_versions.set("sqlite", "3.50.1")?;

    let hr_time = Function::new(ctx.clone(), hr_time)?;
    hr_time.set("bigint", Func::from(hr_time_big_int))?;

    let release = Object::new(ctx.clone())?;
    release.prop("name", Property::from("lexe").enumerable())?;

    let mut args: Vec<String> = argv();
    let is_worker = stats::worker_argv().is_some();

    if let Some(arg) = args.get(1) {
        if !is_worker && args.len() >= 3 && (arg == "-e" || arg == "--eval") {
            args.remove(1);
            args.remove(1);
        }
    }

    let env_proxy = build_env_proxy(ctx)?;

    let initial_argv0 = args.first().cloned().unwrap_or_default();
    stats::init_title(initial_argv0.clone());

    process.set("env", env_proxy)?;
    process.set("cwd", Func::from(cwd))?;
    process.set("chdir", Func::from(chdir))?;
    process.set("argv0", initial_argv0.clone())?;
    process.set("execPath", stats::exec_path(&initial_argv0))?;
    process.set("execArgv", stats::exec_argv())?;
    if is_worker {
        process.set(
            "execve",
            Func::from(|ctx: Ctx<'_>| -> Result<()> {
                Err(stats::throw_coded(
                    &ctx,
                    true,
                    "ERR_WORKER_UNSUPPORTED_OPERATION",
                    "process.execve() is not supported in workers",
                ))
            }),
        )?;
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
    process.set("release", release)?;
    process.set("version", format!("v{NODE_COMPAT_VERSION}"))?;
    process.set("versions", process_versions)?;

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
                stats::set_title(value.0);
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
        .configurable()
        .enumerable(),
    )?;
    process.set("exit", Func::from(exit))?;
    process.set("reallyExit", Func::from(really_exit))?;
    process.set("openStdin", Func::from(open_stdin))?;
    let warning: Function = ctx.eval(
        r#"
        ((proc, silent, trace) => function emitWarning(warning, type, code) {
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
            proc.nextTick(() => {
                if (!silent && proc.env.NODE_NO_WARNINGS !== "1" && !(deprecated && proc.noDeprecation)) {
                    const code = error.code == null ? "" : "[" + error.code + "] ";
                    let text = "(node:" + proc.pid + ") " + code + error.name + ": " + error.message;
                    if (trace && typeof error.stack === "string") {
                        const frames = error.stack.split("\n").filter(line =>
                            /^\s+at /.test(line) && !/^\s+at emitWarning /.test(line));
                        for (const frame of frames) {
                            text += "\n" + frame.replace(/at <anonymous> \((.+\.c?js:\d+:\d+)\)/, "at Object.<anonymous> ($1)");
                        }
                    }
                    proc.stderr.write(text + "\n");
                }
                proc.emit("warning", error);
            });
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
    let emit_warning: Function = warning.call((process.clone(), silent, trace))?;
    process.set("emitWarning", emit_warning)?;
    process.set(
        "kill",
        Func::from(|ctx, pid, signal| signals::kill(&ctx, pid, signal)),
    )?;

    #[cfg(unix)]
    {
        process.set("getuid", Func::from(getuid))?;
        process.set("getgid", Func::from(getgid))?;
        process.set("geteuid", Func::from(geteuid))?;
        process.set("getegid", Func::from(getegid))?;
        process.set("setuid", Func::from(setuid))?;
        process.set("setgid", Func::from(setgid))?;
        process.set("seteuid", Func::from(seteuid))?;
        process.set("setegid", Func::from(setegid))?;
        process.set("getgroups", Func::from(getgroups))?;
        process.set("setgroups", Func::from(setgroups))?;
        process.set("initgroups", Func::from(initgroups))?;
    }

    let install_ticks: Function = ctx.eval(include_str!("next_tick.js"))?;
    install_ticks.call::<_, ()>((
        process.clone(),
        Func::from(queue_tick),
        Func::from(tick_id),
        Func::from(fatal_exit),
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
    process.set("stdout", lexe_tty::WriteStream::new(ctx.clone(), 1)?)?;
    process.set("stderr", lexe_tty::WriteStream::new(ctx.clone(), 2)?)?;

    globals.set("process", process)?;

    Ok(())
}

pub struct ProcessModule;

const PROCESS_EXTRAS_JS: &str = r#"(function () {
  return function installProcessExtras(proc, initialSourceMapsEnabled, writeReportHost, startMs, glibcVersionRuntime) {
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
    proc.setUncaughtExceptionCaptureCallback = function setUncaughtExceptionCaptureCallback(fn) {
      if (fn === null || fn === undefined) {
        captureCallback = null;
        return;
      }
      if (typeof fn !== "function") {
        const err = new TypeError('The "fn" argument must be of type function or null');
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
      if (captureCallback !== null) {
        const err = new Error(
          "process.setUncaughtExceptionCaptureCallback() called while a capture callback is already active"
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
    proc.ref = function ref(maybeRefable) {
      if (maybeRefable && typeof maybeRefable.ref === "function") {
        maybeRefable.ref();
      }
    };
    proc.unref = function unref(maybeRefable) {
      if (maybeRefable && typeof maybeRefable.unref === "function") {
        maybeRefable.unref();
      }
    };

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
        let globals = ctx.globals();
        let process: Object = globals.get("process")?;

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
