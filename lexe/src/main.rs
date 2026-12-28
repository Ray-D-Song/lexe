// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#![allow(clippy::uninlined_format_args)]

use std::{
    env,
    error::Error,
    path::{Path, PathBuf},
    process::{exit, ExitCode},
    string::String,
    sync::atomic::Ordering,
    time::Instant,
};

mod base;
#[cfg(feature = "base")]
mod diagnostics_cli;
mod drain;
#[cfg(unix)]
mod fork_child;
#[cfg(all(feature = "base", not(target_family = "wasm")))]
mod inspector;
mod internals;
mod minimal_tracer;
mod node_cli;
#[cfg(not(target_family = "wasm"))]
mod profiler;
#[cfg(not(target_family = "wasm"))]
mod repl;
#[cfg(not(target_family = "wasm"))]
mod signal_bridge;
#[cfg(not(target_family = "wasm"))]
mod snapshot;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod title;
#[cfg(not(target_family = "wasm"))]
mod watch;
mod worker_isolate;

#[cfg(not(target_family = "wasm"))]
use std::io::{IsTerminal, Read};

use constcat::concat;
#[cfg(not(target_family = "wasm"))]
use lexe::{executable, upgrade};
use lexe_core::modules::{
    module_builder::{ModuleBuilder, ModuleBuilderConfig},
    process::{
        argv, set_argv, set_exec_argv, set_source_maps_default, EXIT_CODE, NO_WARNINGS,
        TRACE_WARNINGS,
    },
};
#[cfg(all(feature = "napi", feature = "v8-compat"))]
use lexe_core::vm::{run_final_context_gc, shutdown_context_userdata, shutdown_module_state};
use lexe_core::vm::{Vm, VmOptions};
use minimal_tracer::MinimalTracer;
use tracing::trace;

use crate::base::compiler::compile_file;
use crate::base::{
    bytecode::BYTECODE_EXT,
    libs::utils::{
        fs::DirectoryWalker,
        io::{is_supported_ext, SUPPORTED_EXTENSIONS},
        sysinfo::{ARCH, PLATFORM},
    },
    modules::path::name_extname,
    VERSION,
};

// snmalloc 0.7 uses C++ thread_local destructors via __cxa_thread_atexit_impl
// which is unavailable in musl static builds. This fallback uses a pthread TLS
// key to run registered destructors when a thread exits.
#[cfg(target_env = "musl")]
#[no_mangle]
pub unsafe extern "C" fn __cxa_thread_atexit_impl(
    dtor: unsafe extern "C" fn(*mut std::ffi::c_void),
    obj: *mut std::ffi::c_void,
    _dso_symbol: *mut std::ffi::c_void,
) -> std::ffi::c_int {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::Once;

    type Dtor = unsafe extern "C" fn(*mut c_void);
    type DtorList = Vec<(Dtor, *mut c_void)>;

    static INIT: Once = Once::new();
    static mut KEY: libc::pthread_key_t = 0;

    unsafe extern "C" fn run_dtors(ptr: *mut c_void) {
        let mut current = ptr;

        // required by POSIX: destructors may re-register new ones
        while !current.is_null() {
            let list = Box::from_raw(current as *mut DtorList);

            libc::pthread_setspecific(KEY, ptr::null_mut());

            for &(dtor, obj) in list.iter().rev() {
                dtor(obj);
            }

            current = libc::pthread_getspecific(KEY);
        }
    }

    INIT.call_once(|| unsafe {
        let rc = libc::pthread_key_create(&raw mut KEY, Some(run_dtors));
        if rc != 0 {
            std::process::abort();
        }
    });

    let ptr = libc::pthread_getspecific(KEY);

    let mut list: Box<DtorList> = if ptr.is_null() {
        Box::new(Vec::new())
    } else {
        Box::from_raw(ptr as *mut DtorList)
    };

    list.push((dtor, obj));

    let rc = libc::pthread_setspecific(KEY, Box::into_raw(list) as *mut c_void);

    if rc != 0 {
        // if this fails, we must not leak the list but we no longer own the pointer after into_raw. Best recovery is abort (matches libc fatal behavior).
        std::process::abort();
    }

    0
}

// QuickJS checks native stack usage, without reserving this memory. Leave
// at least half the main thread stack to the host and native callbacks.
// Workers and embedded VMs have separate, potentially smaller stacks.
#[cfg(unix)]
fn cli_stack_limit() -> usize {
    let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();
    if unsafe { libc::getrlimit(libc::RLIMIT_STACK, limit.as_mut_ptr()) } == 0 {
        let available = unsafe { limit.assume_init() }.rlim_cur;
        return (available / 2).clamp(1, 4 * 1024 * 1024) as usize;
    }
    2 * 1024 * 1024
}

// Main and Worker isolates use the same native modules. Diagnostics are
// opt-in for the isolate, independently of process-wide engine flags.
fn cli_module_builder(sqlite_enabled: bool, expose_internals: bool) -> ModuleBuilder {
    let mut module_builder = ModuleBuilder::with_config(ModuleBuilderConfig { sqlite_enabled })
        .with_global(lexe_core::modules::embedded::init)
        .with_global(lexe_core::builtins_inspect::init)
        .with_global(lexe_worker_threads::init)
        .with_module(lexe_core::modules::lexe::hex::LexeHexModule)
        .with_module(lexe_core::modules::lexe::qjs::LexeQjsModule)
        .with_module(lexe_core::modules::lexe::util::LexeUtilModule)
        .with_module(lexe_core::modules::lexe::xml::LexeXmlModule);
    if expose_internals {
        module_builder = internals::expose(module_builder);
    }
    module_builder
}

fn main() -> Result<ExitCode, Box<dyn Error + Send + Sync>> {
    #[cfg(feature = "v8-compat")]
    v8_compat::ensure_shim_linked();
    let now = Instant::now();

    #[cfg(all(feature = "base", not(target_family = "wasm")))]
    {
        // This only affects atom table bucket selection. Never reuse the
        // diagnostic seed for random numbers or cryptographic operations.
        let seed = getrandom::u32().map_err(|e| e.to_string())?;
        unsafe {
            rquickjs::qjs::JS_SetDefaultAtomHashSeed(seed);
        }
    }

    MinimalTracer::register().map_err(|err| err.to_string())?;
    trace!("Started runtime");

    worker_isolate::register();
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    lexe_process::set_title_writer(title::set);

    #[cfg(not(target_family = "wasm"))]
    let embedded_bytecode = if let Some(raw_payload) = executable::extract_embedded_bytecode() {
        let payload = lexe_sea::container::decode_embedded_payload(raw_payload)?;
        if payload.is_sea {
            lexe_sea::init_sea(payload.keys, payload.assets);
        }
        #[cfg(feature = "base")]
        let raw_args = diagnostics_cli::arguments(env::args().collect(), true)?;
        #[cfg(not(feature = "base"))]
        let raw_args: Vec<String> = env::args().collect();
        let app_argv = if payload.sea_argv_mode {
            let mut v = Vec::with_capacity(raw_args.len() + 1);
            let exe = raw_args.first().cloned().unwrap_or_default();
            v.push(exe.clone());
            v.push(exe);
            if raw_args.len() > 1 {
                v.extend_from_slice(&raw_args[1..]);
            }
            v
        } else {
            raw_args
        };
        set_argv(app_argv);
        set_exec_argv(Vec::new());
        Some(payload.bytecode)
    } else {
        None
    };

    #[cfg(target_family = "wasm")]
    let embedded_bytecode: Option<&[u8]> = None;

    let mut options = node_cli::Options::default();
    let sqlite_enabled = if embedded_bytecode.is_none() {
        #[cfg(feature = "base")]
        let raw_args = diagnostics_cli::arguments(env::args().collect(), false)?;
        #[cfg(not(feature = "base"))]
        let raw_args = env::args().collect();
        let cli = node_cli::parse(raw_args);
        #[cfg(not(target_family = "wasm"))]
        if cli.watch.enabled {
            return watch::supervise(cli);
        }
        #[cfg(unix)]
        watch::observe_dependencies();
        #[cfg(not(target_family = "wasm"))]
        watch::observe_test_dependencies();
        options = cli.options;
        lexe_process::set_env_flags(cli.env_flags);
        set_argv(cli.argv);
        set_exec_argv(cli.exec_argv);
        #[cfg(any(
            feature = "tls-ring",
            feature = "tls-aws-lc",
            feature = "tls-graviola",
            feature = "tls-openssl"
        ))]
        {
            use lexe_core::modules::tls::{self, TlsVersion};
            if options.tls_min_13 {
                tls::version::restrict_default_version(TlsVersion::V1_3);
            } else if options.tls_max_12 {
                tls::version::restrict_default_version(TlsVersion::V1_2);
            }
            lexe_utils::crypto_constants::configure_ciphers(
                tls::backend::supported_ciphers().join(":"),
                lexe_process::exec_option("--tls-cipher-list"),
            );
        }
        #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
        {
            let bundled = if lexe_process::has_exec_flag("--use-bundled-ca")
                || lexe_process::has_exec_flag("--no-use-openssl-ca")
            {
                Some(true)
            } else if lexe_process::has_exec_flag("--use-openssl-ca")
                || lexe_process::has_exec_flag("--no-use-bundled-ca")
            {
                Some(false)
            } else {
                None
            };
            let system = if lexe_process::has_exec_flag("--use-system-ca") {
                Some(true)
            } else if lexe_process::has_exec_flag("--no-use-system-ca") {
                Some(false)
            } else {
                None
            };
            lexe_core::modules::tls::root_ca::configure_root_sources(bundled, system);
        }
        NO_WARNINGS.store(cli.no_warnings, Ordering::Relaxed);
        TRACE_WARNINGS.store(cli.trace_warnings, Ordering::Relaxed);
        set_source_maps_default(cli.source_maps_enabled);
        if cli.permission_enabled {
            lexe_utils::permissions::init(cli.permission_config);
        }
        cli.sqlite_enabled
    } else {
        true
    };

    #[cfg(not(target_family = "wasm"))]
    if embedded_bytecode.is_none() {
        match snapshot::prepare(&argv()[1..], &mut options.snapshot) {
            Ok(true) => return Ok(ExitCode::SUCCESS),
            Ok(false) => {},
            Err(err) => {
                eprintln!("{err}");
                return Ok(ExitCode::FAILURE);
            },
        }
    }
    let result = run(now, embedded_bytecode, options, sqlite_enabled);
    lexe_utils::trace_events::finish();
    result
}

#[cfg_attr(not(target_family = "wasm"), tokio::main)]
#[cfg_attr(target_family = "wasm", tokio::main(flavor = "current_thread"))]
async fn run(
    now: Instant,
    embedded_bytecode: Option<&[u8]>,
    options: node_cli::Options,
    sqlite_enabled: bool,
) -> Result<ExitCode, Box<dyn Error + Send + Sync>> {
    #[cfg(not(target_family = "wasm"))]
    if let Some(path) = &options.sea_config {
        if let Err(error) = executable::emit_sea_blob(std::path::Path::new(path)).await {
            eprintln!("{error}");
            return Ok(ExitCode::FAILURE);
        }
        return Ok(ExitCode::SUCCESS);
    }
    let module_builder = cli_module_builder(
        sqlite_enabled,
        lexe_process::has_exec_flag("--expose-internals"),
    );
    let vm = Vm::from_options(VmOptions {
        #[cfg(unix)]
        max_stack_size: options.stack.unwrap_or(usize::MAX).min(cli_stack_limit()),
        sqlite_enabled,
        module_builder,
        ..VmOptions::default()
    })
    .await?;
    #[cfg(all(feature = "base", not(target_family = "wasm")))]
    inspector::install(&vm, options.inspect, options.inspect_port)
        .await
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    #[cfg(not(target_family = "wasm"))]
    vm.ctx
        .with(|ctx| node_cli::initialize_isolate(&ctx, 0))
        .await?;
    let _environment = lexe_utils::trace_events::environment("Environment");
    #[cfg(target_family = "wasm")]
    if lexe_process::has_exec_flag("--expose-gc") {
        vm.ctx.with(|ctx| internals::expose_gc(&ctx)).await?;
    }
    if let Some(bytes) = options.heap_limit {
        vm.runtime.set_memory_limit(bytes).await;
    }
    if lexe_process::has_exec_flag("--trace-sync-io") {
        vm.ctx
            .with(|ctx| ctx.eval::<(), _>(include_str!("trace_sync_io.js")))
            .await?;
    }
    trace!("Initialized VM in {}ms", now.elapsed().as_millis());

    #[cfg(feature = "napi")]
    {
        vm.ctx
            .with(|ctx| {
                lexe_napi::register_async_context(ctx.as_raw());
            })
            .await;
    }

    #[cfg(feature = "base")]
    vm.ctx.with(|ctx| diagnostics_cli::initialize(&ctx)).await?;

    // An eval or embedded entry can send a signal during its first turn.
    // The interactive REPL handles Ctrl+C itself.
    #[cfg(not(target_family = "wasm"))]
    {
        let interactive =
            embedded_bytecode.is_none() && argv().len() <= 1 && std::io::stdin().is_terminal();
        signal_bridge::install(&vm, interactive).await?;
    }

    #[cfg(unix)]
    let ipc = if env::var("LEXE_FORK_CHILD").ok().as_deref() == Some("1") {
        Some(fork_child::install(&vm).await?)
    } else {
        None
    };

    if let Some(title) = &options.title {
        vm.run_with(|ctx| {
            ctx.globals()
                .get::<_, rquickjs::Object>("process")?
                .set("title", title.as_str())
        })
        .await;
    }
    // The in-process test runner loads user modules in the root suite's
    // async scope after globalSetup. Isolated tests import them in the child.
    if !options.requires.is_empty() && !(options.test && options.test_in_process) {
        vm.run_with(|ctx| lexe_core::modules::module::facade::preload(ctx, &options.requires))
            .await;
    }
    if !options.loaders.is_empty() {
        vm.run_with(|ctx|{
            let process:rquickjs::Object=ctx.globals().get("process")?;
            let warn:rquickjs::Function=process.get("emitWarning")?;
            warn.call((rquickjs::function::This(process),"`--experimental-loader` may be removed in the future; instead use `register()` from node:module.","ExperimentalWarning"))
        }).await;
        vm.run_with(|ctx| {
            lexe_core::modules::module::register_worker::register_cli(ctx, &options.loaders)
        })
        .await;
    }
    let mut ready = true;
    for file in options.imports.iter().filter(|_| !options.test) {
        vm.preload(file).await;
        if !drain::finish_preload(&vm).await? {
            ready = false;
            break;
        }
    }
    if ready && lexe_process::has_exec_flag("--frozen-intrinsics") {
        vm.run_with(|ctx| ctx.eval::<(), _>(include_str!("freeze_intrinsics.js")))
            .await;
    }
    #[cfg(not(target_family = "wasm"))]
    if let Some(plan) = options
        .snapshot
        .as_ref()
        .filter(|_| ready && !options.check)
    {
        ready = !plan.start(&vm).await;
    }
    if ready && options.test {
        vm.run_with(|ctx| {
            ctx.eval::<(), _>(r#"require('node:test').test[Symbol.for('lexe.test.cli')]()"#)
        })
        .await;
    } else if ready && options.check {
        node_cli::check_syntax(&vm, &options).await;
    } else if ready {
        start_cli(&vm, embedded_bytecode, &options).await;
    }

    drain::run_until_process_exit(&vm).await?;
    let _cleanup = lexe_utils::trace_events::environment("RunCleanup");
    #[cfg(unix)]
    if let Some(ipc) = ipc {
        ipc.finish().await?;
    }

    // Stop direct children and let this isolate's event pumps drop their JS
    // callbacks before QuickJS checks the heap during teardown.
    lexe_worker_threads::shutdown_workers();
    {
        let idle = vm.idle();
        tokio::pin!(idle);
        let _ = tokio::time::timeout(std::time::Duration::from_millis(100), idle).await;
    }

    #[cfg(feature = "napi")]
    {
        // Two-phase N-API shutdown with explicit driver wait (no swallowed errors):
        // 1) begin_dispose + return driver Arc
        // 2) idle (run pending JS futures)
        // 3) wait_finished on driver
        // 4) finish_dispose + free Env
        // 5) postcondition: no residual envs/TSFNs
        let driver = vm
            .ctx
            .with(|ctx| lexe_napi::begin_shutdown(&ctx))
            .await
            .map_err(std::io::Error::other)?;

        // Let the driver loop observe sender disconnect and drain TSFN release jobs.
        vm.idle().await?;

        if let Some(ref driver) = driver {
            driver.wait_finished().await;
        }

        // Another idle so any finalizer/GC work scheduled during finish prep runs.
        vm.idle().await?;

        vm.ctx
            .with(|ctx| lexe_napi::finish_shutdown(&ctx))
            .await
            .map_err(std::io::Error::other)?;

        lexe_napi::shutdown_all().map_err(std::io::Error::other)?;
    }

    #[cfg(all(feature = "napi", feature = "v8-compat"))]
    vm.ctx
        .with(|ctx| shutdown_module_state(&ctx).map_err(|err| err.to_string()))
        .await
        .map_err(std::io::Error::other)?;

    #[cfg(all(feature = "napi", feature = "v8-compat"))]
    vm.ctx
        .with(|ctx| shutdown_context_userdata(&ctx).map_err(|err| err.to_string()))
        .await
        .map_err(std::io::Error::other)?;

    #[cfg(all(feature = "napi", feature = "v8-compat"))]
    vm.ctx
        .with(|ctx| unsafe { v8_compat::run_pre_bridge_teardown_gc(ctx.as_raw().as_ptr()) })
        .await
        .map_err(std::io::Error::other)?;

    #[cfg(all(feature = "napi", feature = "v8-compat"))]
    let v8_runtime_addr = vm
        .ctx
        .with(|ctx| lexe_napi::finalize_v8_environment(&ctx))
        .await
        .map_err(std::io::Error::other)?;

    #[cfg(all(feature = "napi", feature = "v8-compat"))]
    vm.ctx
        .with(|ctx| {
            run_final_context_gc(&ctx);
            Ok::<(), String>(())
        })
        .await
        .map_err(std::io::Error::other)?;

    // Release module/context userdata that caches JS roots and drop the
    // context, tear down V8 runtime state while JSRuntime is still live, then
    // free JSRuntime.
    #[cfg(all(feature = "napi", feature = "v8-compat"))]
    vm.shutdown_with(|| unsafe { v8_compat::shutdown_runtime_addr(v8_runtime_addr) })
        .await
        .map_err(std::io::Error::other)?;

    #[cfg(not(all(feature = "napi", feature = "v8-compat")))]
    vm.shutdown().await;

    Ok(ExitCode::from(EXIT_CODE.load(Ordering::Relaxed)))
}

pub const VERSION_STRING: &str = concat!("lexe v", VERSION, " (", PLATFORM, ", ", ARCH, ")");

// A consumer such as `head` can finish before the CLI has printed the
// whole message. Rust's println! would panic on that normal pipe close.
fn print_cli(args: std::fmt::Arguments<'_>) {
    use std::io::{self, Write};
    if let Err(error) = writeln!(io::stdout().lock(), "{args}") {
        if error.kind() != io::ErrorKind::BrokenPipe {
            let _ = writeln!(io::stderr().lock(), "lexe: {error}");
            exit(1);
        }
    }
}

fn print_version() {
    print_cli(format_args!("{VERSION_STRING}"));
}

fn usage() {
    print_cli(format_args!(
        r#"{VERSION_STRING}

Usage:
  lexe <filename>
  lexe -v | --version
  lexe -h | --help
  lexe -e | --eval <source>
  lexe - [arguments]   Read the program from stdin
  lexe --import <file> [--import <file> ...] <main.js>
  lexe compile <input.js> [output] [options]
  lexe test <test_args>
  lexe upgrade [options]

Options:
  -v, --version     Print version information
  -h, --help        Print this help message
  -e, --eval        Evaluate the provided source code
  -p, --print       Print the result of an expression or stdin

  --prof            Sample QuickJS functions in a log per isolate
  --prof-process [--preprocess] <log>
                    Print sample counts, or JSON with --preprocess
  --build-snapshot <script>
                    Save startup state, or use node:generate_default_snapshot
  --build-snapshot-config <path>
                    Read a JSON builder configuration
  --snapshot-blob <path>
                    Read or write a snapshot for this build (trusted code only)

  --import <file>   Load and execute the module before running the main script.
                    This can be used to register module hooks or modify global
                    behavior. Multiple --import options may be provided and are
                    executed in order.

  compile           Compile JS to bytecode (.lbt) or a standalone executable:
                      if [output] is omitted in bytecode mode, <input>.lbt is used.
                      lbt file is expected to be executed by the lexe version
                      that created it.
                      --executable           Create a self-contained executable
                      --sea                  Enable node:sea asset/argv mode for executable
                      --sea-config <json>    Load SEA main/output/assets from a JSON config
                      --asset <key>=<path>   Embed an asset (repeatable with --executable)
                      --assets-dir <dir>     Embed all files in directory recursively
                      -o, --output <name>    Output path or base filename
                      -d, --outdir <dir>     Output directory (default: ./dist with -p)
                      -p, --platform <list>  Comma-separated target platforms:
                                             linux-x64,linux-arm64,linux-x64-musl,linux-arm64-musl,
                                             darwin-x64,darwin-arm64,
                                             windows-x64,windows-arm64
                      --runtime-dir <dir>    Directory containing prebuilt lexe binaries
                                             (or set LEXE_BIN_DIR)

  test              Run tests with provided arguments:
                      <test_args> -d <directory> <test-filter>

  upgrade           Upgrade Lexe in place from GitHub Releases:
                      --version <ver>        Install a specific version (e.g. 0.2.0)
                      --dry-run              Check target version without replacing binary
                      -f, --force            Reinstall even if already on target version
                      -h, --help             Show upgrade options

"#
    ));
}

#[cfg(not(target_family = "wasm"))]
async fn run_stdin(vm: &Vm, options: &node_cli::Options) {
    let mut source = Vec::new();
    if let Err(err) = std::io::stdin().read_to_end(&mut source) {
        eprintln!("Failed to read stdin: {err}");
        EXIT_CODE.store(1, Ordering::Relaxed);
        return;
    }
    if source.is_empty() && !options.print {
        return;
    }
    vm.run_with(|ctx| {
        let globals = ctx.globals();
        globals.set("__filename", "[stdin]")?;
        globals.set("__dirname", ".")?;
        if let Some(module) = globals.get::<_, rquickjs::Value>("module")?.as_object() {
            module.set("id", "[stdin]")?;
            module.set("path", ".")?;
            if let Ok(cwd) = std::env::current_dir() {
                module.set("filename", cwd.join("[stdin]").to_string_lossy().as_ref())?;
            }
        }
        Ok(())
    })
    .await;
    vm.eval_input(
        &String::from_utf8_lossy(&source),
        options.input_mode(),
        options.print,
        true,
    )
    .await;
}

async fn start_cli(vm: &Vm, embedded_bytecode: Option<&[u8]>, options: &node_cli::Options) {
    if let Some(module) = embedded_bytecode {
        let exe = std::env::current_exe().ok();
        return vm.run_bytecode(module, exe.as_deref()).await;
    }

    let args: Vec<String> = argv();
    #[cfg(not(target_family = "wasm"))]
    if lexe_process::has_exec_flag("--prof-process") {
        return vm.run_with(|ctx| profiler::print(ctx, &args[1..])).await;
    }

    if options.input_type.is_some()
        && (options.interactive || (args.len() <= 1 && std::io::stdin().is_terminal()))
    {
        eprintln!("Cannot specify --input-type for REPL");
        exit(1);
    }
    if args.len() <= 1 {
        #[cfg(not(target_family = "wasm"))]
        {
            if options.interactive && !std::io::stdin().is_terminal() {
                if let Err(err) = repl::run_piped(&vm.ctx).await {
                    eprintln!("{err}");
                    EXIT_CODE.store(1, Ordering::Relaxed);
                }
            } else if !std::io::stdin().is_terminal() {
                run_stdin(vm, options).await;
            } else if let Err(err) = repl::run_repl(&vm.ctx).await {
                eprintln!("REPL: {err}");
                EXIT_CODE.store(1, Ordering::Relaxed);
            }
        }
        #[cfg(target_family = "wasm")]
        {
            usage();
        }
        return;
    }

    let i = 1;
    match args[i].as_str() {
        "-v" | "--version" => {
            print_version();
            return;
        },
        "-h" | "--help" => {
            usage();
            return;
        },
        #[cfg(not(target_family = "wasm"))]
        "-" | "" => return run_stdin(vm, options).await,
        "-e" | "--eval" | "-p" | "--print" | "-pe" | "-ep" => {
            if i + 1 >= args.len() {
                eprintln!("-e requires an argument");
                exit(1);
            }
            let source = &args[i + 1];
            #[cfg(not(target_family = "wasm"))]
            if options.interactive && !std::io::stdin().is_terminal() {
                if let Err(err) = repl::run_piped(&vm.ctx).await {
                    eprintln!("{err}");
                    EXIT_CODE.store(1, Ordering::Relaxed);
                    return;
                }
            }
            vm.eval_input(source, options.input_mode(), options.print, false)
                .await;
            return;
        },
        "test" => {
            if let Err(error) = run_tests(vm, &args[i + 1..]).await {
                eprintln!("{error}");
                exit(1);
            }
            return;
        },
        "compile" => {
            #[cfg(not(target_family = "wasm"))]
            {
                let compile_args = match executable::parse_compile_args(&args[i + 1..]) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        eprintln!("{error}");
                        exit(1);
                    },
                };
                if compile_args.create_executable {
                    if let Err(error) = executable::run_compile_executable(&compile_args).await {
                        eprintln!("{error}");
                        exit(1);
                    }
                } else {
                    let output_filename = executable::resolve_bytecode_output_path(&compile_args);
                    if let Some(parent) = output_filename
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                    {
                        if let Err(error) = std::fs::create_dir_all(parent) {
                            eprintln!("{error}");
                            exit(1);
                        }
                    }
                    if let Err(error) = compile_file(&compile_args.input, &output_filename).await {
                        eprintln!("{error}");
                        exit(1);
                    }
                }
                return;
            }
            #[cfg(target_family = "wasm")]
            {
                let rest = &args[i + 1..];
                if rest.iter().any(|a| {
                    a == "--executable"
                        || a == "-p"
                        || a.starts_with("-p=")
                        || a == "--platform"
                        || a.starts_with("--platform=")
                }) {
                    eprintln!("compile --executable is not supported on WASI");
                    exit(1);
                }
                if let Some(filename) = rest.first() {
                    let output_filename = if let Some(out) = rest.get(1) {
                        PathBuf::from(out)
                    } else {
                        let mut buf = PathBuf::from(filename);
                        buf.set_extension("lbt");
                        buf
                    };
                    if let Err(error) = compile_file(Path::new(filename), &output_filename).await {
                        eprintln!("{error}");
                        exit(1);
                    }
                    return;
                } else {
                    eprintln!("compile: input filename is required.");
                    exit(1);
                }
            }
        },
        "upgrade" => {
            #[cfg(not(target_family = "wasm"))]
            {
                let upgrade_args = match upgrade::parse_upgrade_args(&args[i + 1..]) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        eprintln!("{error}");
                        exit(1);
                    },
                };
                if upgrade_args.help {
                    upgrade::print_upgrade_usage();
                    return;
                }
                if let Err(error) = upgrade::run_upgrade(&upgrade_args).await {
                    eprintln!("{error}");
                    exit(1);
                }
                return;
            }
            #[cfg(target_family = "wasm")]
            {
                eprintln!("upgrade is not supported on WASI");
                exit(1);
            }
        },
        _ => {},
    }

    let arg = &args[i];
    if options.input_type.is_some() {
        eprintln!("Error [ERR_INPUT_TYPE_NOT_ALLOWED]: --input-type can only be used with string input via --eval, --print, or STDIN");
        exit(1);
    }
    if options.entry_url {
        if !lexe_process::no_warnings() {
            eprintln!("ExperimentalWarning: --entry-url is an experimental feature and might change at any time");
        }
        let url = url::Url::parse(arg)
            .ok()
            .or_else(|| {
                let cwd = std::env::current_dir().ok()?;
                url::Url::from_directory_path(cwd).ok()?.join(arg).ok()
            })
            .unwrap_or_else(|| {
                eprintln!("TypeError [ERR_INVALID_URL]: Invalid URL");
                exit(1)
            });
        if url.scheme() == "file" {
            let path = url.to_file_path().unwrap_or_else(|_| {
                eprintln!("TypeError [ERR_INVALID_FILE_URL_PATH]: Invalid file URL");
                exit(1)
            });
            if !path.is_file() {
                eprintln!(
                    "Error [ERR_MODULE_NOT_FOUND]: Cannot find module '{}'",
                    path.display()
                );
                exit(1);
            }
        } else if url.scheme() != "data" {
            eprintln!(
                "Error [ERR_UNSUPPORTED_ESM_URL_SCHEME]: Unsupported scheme '{}:'",
                url.scheme()
            );
            exit(1)
        }
        return vm.run_file(url.as_str(), true, false).await;
    }
    let (_, ext) = name_extname(arg);

    let filename = Path::new(arg);
    let file_exists = filename.exists();
    if !file_exists && (!options.loaders.is_empty() || !options.imports.is_empty()) {
        return vm.run_file(arg, true, false).await;
    }
    if !file_exists {
        let js = format!("{arg}.js");
        if Path::new(&js).is_file() {
            return vm.run_file(&js, true, false).await;
        }
    }

    let global = ext == ".cjs";

    if is_supported_ext(ext) {
        if file_exists {
            return vm.run_file(arg, true, global).await;
        } else {
            eprintln!(
                "Error: Cannot find module '{}'\n  code: 'MODULE_NOT_FOUND'",
                arg
            );
            exit(1);
        }
    } else {
        if file_exists {
            return vm.run_file(arg, true, false).await;
        }
        eprintln!("Error: Cannot find module '{arg}'\n  code: 'MODULE_NOT_FOUND'");
        exit(1);
    }
}

async fn run_tests(vm: &Vm, args: &[std::string::String]) -> Result<(), String> {
    let mut filters: Vec<&str> = Vec::with_capacity(args.len());

    let mut root = ".";

    let mut skip_next = false;

    for (i, arg) in args.iter().enumerate() {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "-d" {
            if let Some(dir) = args.get(i + 1) {
                if !Path::new(dir).exists() {
                    return Err(["\"", dir.as_str(), "\" does not exist"].concat());
                }
                root = dir;
                skip_next = true;
            }
        } else {
            filters.push(arg)
        }
    }

    let now = Instant::now();

    let mut entries: Vec<String> = Vec::with_capacity(100);
    let has_filters = !filters.is_empty();

    if has_filters {
        trace!("Applying filters: {:?}", filters);
    }

    trace!("Scanning directory \"{}\"", root);

    let mut directory_walker = DirectoryWalker::new(PathBuf::from(root), |name| {
        name != "node_modules" && !name.starts_with('.')
    });
    directory_walker.set_recursive(true);

    let test_js_extensions: Vec<String> = SUPPORTED_EXTENSIONS
        .iter()
        .filter(|&ext| *ext != BYTECODE_EXT)
        .flat_map(|ext| [".test", ".test.lexe"].map(|prefix| [prefix, ext].concat()))
        .collect();

    let pwd = env::current_dir().map_err(|e| e.to_string())?;
    while let Some((entry, _)) = directory_walker.walk().await.map_err(|e| e.to_string())? {
        if let Some(name) = entry.file_name() {
            let name = name.to_string_lossy();
            let name = name.as_ref();
            for ext_name in &test_js_extensions {
                if name.ends_with(ext_name)
                    && (!has_filters || filters.iter().any(|&f| name.contains(f)))
                {
                    let path = if entry.is_absolute() {
                        entry.clone()
                    } else {
                        pwd.join(&entry)
                    };
                    entries.push(path.to_string_lossy().into_owned());
                }
            }
        };
    }

    if entries.is_empty() {
        return Err(format!("No matching tests found in {root}"));
    }
    entries.sort_unstable();

    trace!("Found tests in {}ms", now.elapsed().as_millis());

    vm.run_with(|ctx| {
        ctx.globals().set("__testEntries", entries)?;
        Ok(())
    })
    .await;

    vm.run(
        r#"
        import "lexe:test/index"
    "#,
        false,
        false,
    )
    .await;

    Ok(())
}
