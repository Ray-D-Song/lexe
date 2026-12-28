//! Parse launch options once, before creating the runtime. Arguments after
//! the script, eval source or "--" must never affect runtime policy.
use lexe_utils::permissions::PermissionConfig;
use std::{collections::HashMap, env, process::exit};

#[derive(Default)]
pub struct Options {
    #[cfg(all(feature = "base", not(target_family = "wasm")))]
    pub inspect: bool,
    #[cfg(all(feature = "base", not(target_family = "wasm")))]
    pub inspect_port: Option<u16>,
    pub imports: Vec<String>,
    pub loaders: Vec<String>,
    pub requires: Vec<String>,
    pub interactive: bool,
    pub check: bool,
    pub print: bool,
    pub test: bool,
    pub test_in_process: bool,
    #[cfg(not(target_family = "wasm"))]
    pub snapshot: Option<crate::snapshot::Plan>,
    pub input_type: Option<String>,
    pub entry_url: bool,
    pub stack: Option<usize>,
    pub title: Option<String>,
    pub heap_limit: Option<usize>,
    secure_heap: Option<usize>,
    secure_heap_min: Option<usize>,
    pub sea_config: Option<String>,
    pub tls_min_13: bool,
    pub tls_max_12: bool,
    tls_min_12: bool,
    tls_max_13: bool,
    bundled_ca: bool,
    openssl_ca: bool,
}

impl Options {
    pub fn input_mode(&self) -> Option<&str> {
        self.input_type.as_deref().or_else(|| {
            lexe_process::has_exec_flag("--no-experimental-detect-module").then_some("commonjs")
        })
    }
}

#[derive(Default)]
pub struct NodeCliFlags {
    #[cfg(not(target_family = "wasm"))]
    pub watch: crate::watch::Options,
    pub argv: Vec<String>,
    pub exec_argv: Vec<String>,
    pub env_flags: Vec<String>,
    pub options: Options,
    pub sqlite_enabled: bool,
    pub no_warnings: bool,
    pub trace_warnings: bool,
    pub source_maps_enabled: bool,
    pub permission_enabled: bool,
    pub permission_config: PermissionConfig,
}

#[cfg(not(target_family = "wasm"))]
pub(crate) fn initialize_isolate(ctx: &rquickjs::Ctx<'_>, thread: u64) -> rquickjs::Result<()> {
    lexe_process::configure_proto(ctx)?;
    // Engine flags belong to the process. The main isolate is initialized
    // before any Worker and even a Worker with execArgv: [] inherits them.
    struct Diagnostics {
        expose_gc: bool,
        trace_gc: bool,
        natives: bool,
    }
    static DIAGNOSTICS: std::sync::OnceLock<Diagnostics> = std::sync::OnceLock::new();
    let diagnostics = DIAGNOSTICS.get_or_init(|| Diagnostics {
        expose_gc: lexe_process::has_exec_flag("--expose-gc"),
        trace_gc: lexe_process::has_exec_flag("--trace-gc"),
        natives: lexe_process::has_exec_flag("--allow-natives-syntax"),
    });
    if diagnostics.expose_gc {
        crate::internals::expose_gc(ctx)?;
    }
    lexe_utils::perf::set_gc_tracing(ctx, diagnostics.trace_gc);
    #[cfg(feature = "base")]
    {
        use lexe_core::modules::{dns, net};
        use rquickjs::IntoJs;
        let mut auto = true;
        let mut timeout = None;
        let mut order = None;
        let mut websocket = true;
        let mut event_source = false;
        let mut context_frames = true;
        lexe_process::visit_exec_options(|name, value| match name {
            "--network-family-autoselection" | "--enable-network-family-autoselection" => {
                auto = true
            },
            "--no-network-family-autoselection" => auto = false,
            "--network-family-autoselection-attempt-timeout" => {
                timeout = value.and_then(|v| v.parse().ok())
            },
            "--dns-result-order" => order = value.map(str::to_owned),
            "--async-context-frame" => context_frames = true,
            "--no-async-context-frame" => context_frames = false,
            "--experimental-eventsource" => event_source = true,
            "--no-experimental-eventsource" => event_source = false,
            "--experimental-websocket" => websocket = true,
            "--no-experimental-websocket" => websocket = false,
            _ => {},
        });
        net::configure_auto_select_family(auto, timeout);
        if let Some(order) = order {
            dns::set_default_result_order(ctx.clone(), order.into_js(ctx)?)?;
        }
        lexe_core::modules::async_hooks::configure_context_frames(ctx, context_frames)?;
        if event_source {
            lexe_core::modules::fetch::install_event_source(ctx)?;
        }
        if !websocket {
            ctx.globals().remove("WebSocket")?;
            ctx.globals().remove("CloseEvent")?;
        }
    }
    if lexe_process::has_exec_flag("--harmony-struct") {
        lexe_utils::shared_array::install(ctx)?;
    }
    if diagnostics.natives {
        unsafe {
            rquickjs::qjs::JS_AllowNativesSyntax(
                rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()),
                true,
            );
        }
    }
    // Reproducible JS computations must not affect cryptographic randomness.
    let seed = lexe_process::exec_option("--random-seed")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&n| n != 0)
        .or_else(|| lexe_process::has_exec_flag("--predictable").then_some(1));
    if let Some(seed) = seed {
        unsafe { rquickjs::qjs::JS_SetMathRandomSeed(ctx.as_raw().as_ptr(), seed as u64) };
    }
    if lexe_process::has_exec_flag("--trace-env")
        || lexe_process::has_exec_flag("--trace-env-js-stack")
        || lexe_process::has_exec_flag("--trace-env-native-stack")
    {
        // Some startup configuration is consumed before there is a JS
        // context. Include the effective environment in the trace, keeping
        // the native reads distinct from subsequent application access.
        let mut options = rquickjs::context::EvalOptions::default();
        options.filename = Some("node:internal/process/pre_execution".into());
        ctx.eval_with_options::<(), _>(include_str!("trace_env.js"), options)?;
    }
    if thread == 0 {
        lexe_process::trace_events::initialize(ctx)?;
    }
    crate::profiler::initialize(ctx, thread)
}

// Request transparent huge pages for the executable's code mapping. Do not
// remap running code or change page permissions if the OS declines the hint.
#[cfg(target_os = "linux")]
fn advise_large_pages() -> std::io::Result<()> {
    let address = advise_large_pages as *const () as usize;
    for line in std::fs::read_to_string("/proc/self/maps")?.lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some((lo, hi)) = fields.next().and_then(|r| r.split_once('-')) else {
            continue;
        };
        if fields.next() != Some("r-xp") {
            continue;
        }
        let (Ok(lo), Ok(hi)) = (usize::from_str_radix(lo, 16), usize::from_str_radix(hi, 16))
        else {
            continue;
        };
        if (lo..hi).contains(&address) {
            // SAFETY: these are the page-aligned bounds of this function's
            // live private executable mapping as supplied by the kernel.
            let rc = unsafe { libc::madvise(lo as *mut _, hi - lo, libc::MADV_HUGEPAGE) };
            return if rc == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            };
        }
    }
    Err(std::io::ErrorKind::NotFound.into())
}

#[cfg(not(target_os = "linux"))]
fn advise_large_pages() -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

fn usage_error(message: impl std::fmt::Display) -> ! {
    eprintln!("{}: {message}", env::args().next().unwrap_or_default());
    exit(9)
}

use lexe_process::needs_value;
fn eval(flag: &str) -> bool {
    matches!(flag, "-e" | "--eval" | "-p" | "--print" | "-ep" | "-pe")
}

/// Scan only runtime arguments for .env files. Real environment values take
/// precedence and later files can override values from earlier files.
fn load_env(args: &[String]) -> Vec<String> {
    let mut loaded = Vec::new();
    let mut values = HashMap::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(a, b)| (a, Some(b)));
        if matches!(name, "-p" | "--print") {
            // A following flag is still a runtime option. An expression
            // ends this scan on the next iteration, like a script name.
            continue;
        }
        if !name.starts_with('-') || matches!(name, "--" | "-") || eval(name) {
            break;
        }
        if !needs_value(name) {
            continue;
        }
        let Some(value) = inline.or_else(|| iter.next().map(String::as_str)) else {
            break;
        };
        if !matches!(name, "--env-file" | "--env-file-if-exists") {
            continue;
        }
        match std::fs::read_to_string(value) {
            Ok(src) => values.extend(lexe_process::parse_env_content(&src)),
            Err(err)
                if name == "--env-file-if-exists" && err.kind() == std::io::ErrorKind::NotFound =>
            {
                eprintln!("{value} not found. Continuing without it.");
            },
            Err(err) => usage_error(format!("{value}: {err}")),
        }
    }
    for (key, value) in values {
        if !key.is_empty()
            && !key.contains(['=', '\0'])
            && !value.contains('\0')
            && env::var_os(&key).is_none()
        {
            // Only called by the synchronous CLI before Tokio or workers start.
            unsafe {
                env::set_var(&key, value);
            }
            loaded.push(key)
        }
    }
    loaded
}

pub fn parse(raw: Vec<String>) -> NodeCliFlags {
    let mut cli = NodeCliFlags {
        sqlite_enabled: true,
        ..Default::default()
    };
    cli.argv.push(raw[0].clone());
    let args = &raw[1..];
    let _loaded = load_env(args);
    #[cfg(not(target_family = "wasm"))]
    {
        cli.watch.loaded_env = _loaded;
    }
    if let Ok(text) = env::var("NODE_OPTIONS") {
        let flags =
            shlex::split(&text).unwrap_or_else(|| usage_error("invalid quotes in NODE_OPTIONS"));
        cli.read(&flags, true);
    }
    cli.read(args, false);
    #[cfg(not(target_family = "wasm"))]
    if cli.options.test && cli.watch.enabled {
        // The test runner owns a long-lived global setup and a set of
        // replaceable test processes, unlike a single-script watch.
        cli.watch.enabled = false;
        cli.exec_argv.insert(0, "--watch".into());
    }
    if cli.options.test
        && (cli.options.check
            || cli.options.interactive
            || cli.options.print
            || cli.argv.get(1).is_some_and(|a| eval(a)))
    {
        usage_error("--test cannot be used with --eval, --print, --check, or --interactive");
    }
    if cli.options.secure_heap.is_some() || cli.options.secure_heap_min.is_some() {
        let total = cli.options.secure_heap.unwrap_or_default();
        let min = cli.options.secure_heap_min.unwrap_or(2);
        let mut errors = Vec::new();
        if total != 0 && !total.is_power_of_two() {
            errors.push("--secure-heap must be a power of 2");
        }
        if !min.is_power_of_two() {
            errors.push("--secure-heap-min must be a power of 2");
        }
        if !errors.is_empty() {
            usage_error(errors.join("\n"));
        }
        #[cfg(all(
            feature = "base",
            any(
                feature = "crypto-rust",
                feature = "crypto-ring-rust",
                feature = "crypto-graviola-rust"
            )
        ))]
        lexe_core::modules::crypto::configure_secure_heap(total, min)
            .unwrap_or_else(|err| usage_error(err));
        #[cfg(not(all(
            feature = "base",
            any(
                feature = "crypto-rust",
                feature = "crypto-ring-rust",
                feature = "crypto-graviola-rust"
            )
        )))]
        usage_error("Secure heap unavailable in this build");
    }
    if cli.options.tls_min_13 && cli.options.tls_max_12 {
        usage_error("either --tls-min-v1.3 or --tls-max-v1.2 can be used, not both");
    }
    // Node gives the wider defaults precedence if both switches for
    // the same end of the range are present.
    cli.options.tls_min_13 &= !cli.options.tls_min_12;
    cli.options.tls_max_12 &= !cli.options.tls_max_13;
    if cli.options.bundled_ca && cli.options.openssl_ca {
        usage_error("either --use-openssl-ca or --use-bundled-ca can be used, not both");
    }
    if !cli.permission_enabled
        && (!cli.permission_config.fs_read.is_empty() || !cli.permission_config.fs_write.is_empty())
    {
        eprintln!("--permission is required when using --allow-fs-read or --allow-fs-write");
        exit(1)
    }
    if cli.permission_enabled {
        let files = &mut cli.permission_config.entry_files;
        if let Some(main) = cli.argv.get(1).filter(|s| !eval(s) && s.as_str() != "-") {
            files.push(main.clone());
        }
        files.extend(
            cli.options
                .requires
                .iter()
                .filter(|s| std::path::Path::new(s).is_absolute() || s.starts_with('.'))
                .cloned(),
        );
    }
    cli
}

impl NodeCliFlags {
    fn read(&mut self, args: &[String], from_env: bool) {
        let mut index = 0;
        while let Some(arg) = args.get(index) {
            let start = index;
            index += 1;
            let (name, inline) = arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(a, b)| (a, Some(b)));
            let normalized = name.replace('_', "-");
            let flag = normalized.as_str();
            if from_env && !lexe_process::allowed_env_flags().iter().any(|f| f == flag) {
                usage_error(format!("{name} is not allowed in NODE_OPTIONS"))
            }
            if flag == "--" {
                self.argv.extend_from_slice(&args[index..]);
                break;
            }
            if !arg.starts_with('-') || matches!(flag, "-" | "-h" | "-v" | "--help" | "--version") {
                self.argv.extend_from_slice(&args[start..]);
                break;
            }
            if matches!(flag, "--debug" | "--debug-brk") {
                usage_error("[DEP0062]: `node --debug` and `node --debug-brk` are invalid. Please use `node --inspect` and `node --inspect-brk` instead.")
            }
            #[cfg(all(feature = "base", not(target_family = "wasm")))]
            if matches!(
                flag,
                "--inspect" | "--no-inspect" | "--inspect-port" | "--debug-port"
            ) {
                let endpoint = match flag {
                    "--no-inspect" => {
                        self.options.inspect = false;
                        None
                    },
                    "--inspect" => {
                        self.options.inspect = true;
                        inline
                    },
                    _ => Some(inline.unwrap_or_else(|| {
                        index += 1;
                        args.get(index - 1)
                            .map(String::as_str)
                            .unwrap_or_else(|| usage_error(format!("{flag} requires an argument")))
                    })),
                };
                if let Some(endpoint) = endpoint {
                    let port = endpoint
                        .strip_prefix("127.0.0.1:")
                        .or_else(|| endpoint.strip_prefix("localhost:"))
                        .unwrap_or(endpoint);
                    self.options.inspect_port = Some(port.parse::<u16>()
                        .ok().filter(|port| *port == 0 || *port >= 1024)
                        .unwrap_or_else(|| usage_error(format!("{flag} requires a loopback address and port 0 or 1024 to 65535"))));
                }
                self.exec_argv.extend_from_slice(&args[start..index]);
                continue;
            }
            if eval(flag) {
                if inline.is_some() && !flag.starts_with("--") {
                    usage_error(format!("bad option: {arg}"))
                }
                let print_only = matches!(flag, "-p" | "--print");
                self.options.print |= print_only || matches!(flag, "-ep" | "-pe");
                // --print alone also applies to stdin and a separate -e.
                // Only consume an immediately following expression.
                let next = args.get(index).filter(|s| !s.starts_with('-'));
                if print_only && next.is_none_or(|s| s.is_empty()) {
                    self.exec_argv.push(arg.clone());
                    continue;
                }
                if self.options.check {
                    usage_error("either --check or --eval can be used, not both")
                }
                let source = match (flag, inline, next) {
                    ("--eval", Some(code), _) => code,
                    (_, _, Some(code)) => {
                        index += 1;
                        code.as_str()
                    },
                    _ => usage_error(format!("{flag} requires an argument")),
                };
                let source = if source.starts_with("\\-") {
                    &source[1..]
                } else {
                    source
                };
                if self.argv.get(1).is_some_and(|a| eval(a)) {
                    self.argv.truncate(1);
                }
                self.argv.extend([flag.to_owned(), source.to_string()]);
                self.exec_argv.extend_from_slice(&args[start..index]);
                continue;
            }
            #[cfg(not(target_family = "wasm"))]
            if flag == "--watch" || flag == "--no-watch" {
                cli_watch(&mut self.watch, flag, inline);
                continue;
            }
            let value = if needs_value(flag) {
                let value = inline
                    .or_else(|| {
                        let val = args.get(index)?;
                        index += 1;
                        Some(val.as_str())
                    })
                    .unwrap_or_default();
                if value.is_empty() {
                    usage_error(format!("{flag} requires an argument"))
                }
                value
            } else {
                if inline.is_some() {
                    usage_error(format!("bad option: {arg}"))
                }
                ""
            };
            let opts = &mut self.options;
            match flag {
                "--env-file" | "--env-file-if-exists" => {
                    #[cfg(not(target_family = "wasm"))]
                    self.watch.env_files.push(value.into());
                },
                #[cfg(not(target_family = "wasm"))]
                "--watch-path" => {
                    self.watch.enabled = true;
                    self.watch.paths.push(value.into());
                    continue;
                },
                #[cfg(not(target_family = "wasm"))]
                "--watch-preserve-output" | "--no-watch-preserve-output" => {
                    self.watch.preserve = flag == "--watch-preserve-output";
                    continue;
                },
                #[cfg(feature = "base")]
                "--experimental-eventsource"
                | "--no-experimental-eventsource"
                | "--experimental-websocket"
                | "--no-experimental-websocket"
                | "--network-family-autoselection"
                | "--enable-network-family-autoselection"
                | "--no-network-family-autoselection" => {},
                #[cfg(feature = "base")]
                "--network-family-autoselection-attempt-timeout" => {
                    if value.parse::<u32>().is_err() {
                        usage_error(format!("invalid value for {flag}"))
                    }
                },
                #[cfg(feature = "base")]
                "--dns-result-order" => {
                    if !matches!(value, "verbatim" | "ipv4first" | "ipv6first") {
                        usage_error(format!("invalid value for {flag}"))
                    }
                },
                "--disable-proto" => {
                    if !matches!(value, "throw" | "delete") {
                        usage_error("invalid mode passed to --disable-proto")
                    }
                },
                "--import" => opts.imports.push(value.to_string()),
                "--loader" | "--experimental-loader" => opts.loaders.push(value.to_string()),
                "-r" | "--require" => opts.requires.push(value.to_string()),
                "-c" | "--check" => {
                    if self.argv.get(1).is_some_and(|a| eval(a)) {
                        usage_error("either --check or --eval can be used, not both")
                    }
                    opts.check = true;
                },
                "-i" | "--interactive" => opts.interactive = true,
                "--input-type" => {
                    if !matches!(
                        value,
                        "module" | "commonjs" | "module-typescript" | "commonjs-typescript"
                    ) {
                        usage_error("--input-type must be 'module', 'commonjs', 'module-typescript' or 'commonjs-typescript'")
                    }
                    opts.input_type = Some(value.to_string());
                },
                "--completion-bash" => completion(),
                #[cfg(not(target_family = "wasm"))]
                "--experimental-sea-config" => opts.sea_config = Some(value.to_string()),
                "--entry-url" => opts.entry_url = true,
                "--tls-cipher-list" => {},
                "--tls-min-v1.2" | "--no-tls-min-v1.2" => {
                    opts.tls_min_12 = flag == "--tls-min-v1.2"
                },
                "--tls-min-v1.3" | "--no-tls-min-v1.3" => {
                    opts.tls_min_13 = flag == "--tls-min-v1.3"
                },
                "--tls-max-v1.2" | "--no-tls-max-v1.2" => {
                    opts.tls_max_12 = flag == "--tls-max-v1.2"
                },
                "--tls-max-v1.3" | "--no-tls-max-v1.3" => {
                    opts.tls_max_13 = flag == "--tls-max-v1.3"
                },
                "--use-bundled-ca" | "--no-use-bundled-ca" => {
                    opts.bundled_ca = flag == "--use-bundled-ca"
                },
                "--use-openssl-ca" | "--no-use-openssl-ca" => {
                    opts.openssl_ca = flag == "--use-openssl-ca"
                },
                "--use-system-ca"
                | "--no-use-system-ca"
                | "--trace-sync-io"
                | "--no-trace-sync-io"
                | "--trace-tls"
                | "--no-trace-tls"
                | "--trace-uncaught"
                | "--no-trace-uncaught"
                | "--disallow-code-generation-from-strings"
                | "--no-disallow-code-generation-from-strings" => {},
                "--stack-trace-limit" => {
                    value
                        .parse::<i32>()
                        .unwrap_or_else(|_| usage_error(format!("invalid value for {flag}")));
                },
                "--heapsnapshot-near-heap-limit" => {
                    value
                        .parse::<u32>()
                        .unwrap_or_else(|_| usage_error(format!("invalid value for {flag}")));
                },
                "--secure-heap" | "--secure-heap-min" => {
                    let size = value
                        .parse()
                        .unwrap_or_else(|_| usage_error(format!("invalid value for {flag}")));
                    if flag == "--secure-heap" {
                        opts.secure_heap = Some(size)
                    } else {
                        opts.secure_heap_min = Some(size)
                    }
                },
                "--max-old-space-size" | "--max-semi-space-size" | "--v8-pool-size" => {
                    let n = value
                        .parse::<usize>()
                        .unwrap_or_else(|_| usage_error(format!("invalid value for {flag}")));
                    if flag == "--max-old-space-size" {
                        opts.heap_limit = if n == 0 {
                            None
                        } else {
                            Some(
                                n.checked_mul(1024 * 1024)
                                    .unwrap_or_else(|| usage_error("heap limit too large")),
                            )
                        };
                    }
                },
                // QuickJS is an interpreter with zero-initialized buffers,
                // a single heap, and no V8 native frames or JIT code map.
                "--zero-fill-buffers"
                | "--no-zero-fill-buffers"
                | "--jitless"
                | "--interpreted-frames-native-stack"
                | "--perf-basic-prof-path"
                | "--perf-basic-prof"
                | "--perf-basic-prof-only-functions"
                | "--perf-prof"
                | "--perf-prof-unwinding-info"
                | "--no-extra-info-on-fatal-exception"
                | "--extra-info-on-fatal-exception"
                | "--track-heap-objects"
                | "--no-track-heap-objects"
                | "--trace-env"
                | "--trace-env-js-stack"
                | "--trace-env-native-stack"
                | "--no-trace-env"
                | "--no-trace-env-js-stack"
                | "--no-trace-env-native-stack"
                | "--trace-events-enabled"
                | "--trace-event-categories"
                | "--trace-event-file-pattern" => {},
                #[cfg(not(target_family = "wasm"))]
                "--prof"
                | "--no-prof"
                | "--prof-process"
                | "--prof-sampling-interval"
                | "--harmony-import-attributes"
                | "--harmony-struct"
                | "--predictable"
                | "--node-snapshot"
                | "--no-node-snapshot"
                | "--build-snapshot"
                | "--build-snapshot-config"
                | "--snapshot-blob" => {},
                #[cfg(not(target_family = "wasm"))]
                "--random-seed" => {
                    value
                        .parse::<i64>()
                        .unwrap_or_else(|_| usage_error("invalid --random-seed"));
                },
                #[cfg(not(target_family = "wasm"))]
                "--preprocess" if self.exec_argv.iter().any(|arg| arg == "--prof-process") => {},
                "--expose-internals" | "--no-expose-internals" => {},
                "--expose-gc" | "--no-expose-gc" => {},
                "--title" => opts.title = Some(value.to_string()),
                "--stack-size" => {
                    let n = value
                        .parse::<usize>()
                        .ok()
                        .and_then(|v| v.checked_mul(1024))
                        .filter(|v| *v >= 64 * 1024)
                        .unwrap_or_else(|| usage_error("invalid value for --stack-size"));
                    opts.stack = Some(n);
                },
                "--trace-require-module" => {
                    if !matches!(value, "all" | "no-node-modules") {
                        usage_error("invalid value for --trace-require-module")
                    }
                },
                "--unhandled-rejections" => {
                    if !matches!(
                        value,
                        "strict" | "throw" | "warn" | "none" | "warn-with-error-code"
                    ) {
                        usage_error("invalid value for --unhandled-rejections")
                    }
                },
                #[cfg(feature = "sqlite")]
                "--experimental-webstorage"
                | "--no-experimental-webstorage"
                | "--localstorage-file" => {},
                "--no-experimental-sqlite" | "--experimental-sqlite" => {
                    self.sqlite_enabled = flag == "--experimental-sqlite"
                },
                "--warnings" | "--no-warnings" => self.no_warnings = flag == "--no-warnings",
                "--trace-warnings" | "--no-trace-warnings" => {
                    self.trace_warnings = flag == "--trace-warnings"
                },
                "--enable-source-maps" | "--no-enable-source-maps" => {
                    self.source_maps_enabled = flag == "--enable-source-maps"
                },
                "--permission" | "--no-permission" => {
                    self.permission_enabled = flag == "--permission"
                },
                "--allow-child-process" | "--no-allow-child-process" => {
                    self.permission_config.allow_child = flag == "--allow-child-process"
                },
                "--allow-worker" | "--no-allow-worker" => {
                    self.permission_config.allow_worker = flag == "--allow-worker"
                },
                "--allow-addons" | "--no-allow-addons" => {
                    self.permission_config.allow_addon = flag == "--allow-addons"
                },
                "--allow-wasi" | "--no-allow-wasi" => {
                    self.permission_config.allow_wasi = flag == "--allow-wasi"
                },
                "--allow-fs-read" | "--allow-fs-write" => {
                    if value.contains(',') && !self.no_warnings {
                        eprintln!(
                            "Warning: The {flag} CLI flag has changed. Use one flag per path."
                        );
                    }
                    let list = if flag == "--allow-fs-read" {
                        &mut self.permission_config.fs_read
                    } else {
                        &mut self.permission_config.fs_write
                    };
                    list.push(value.to_string());
                },
                #[cfg(any(feature = "base", feature = "http"))]
                "--max-http-header-size" => {
                    let size = value.parse::<u32>().unwrap_or_else(|_| {
                        usage_error("invalid value for --max-http-header-size")
                    });
                    lexe_http::set_default_max_header_size(size);
                },
                "--security-revert" => {
                    eprintln!(
                        "{}: Error: Attempt to revert an unknown CVE [{value}]",
                        self.argv[0]
                    );
                    exit(12)
                },
                "--experimental-transform-types" | "--no-experimental-transform-types" => {
                    self.source_maps_enabled = flag == "--experimental-transform-types"
                },
                "--allow-natives-syntax" | "--trace-gc" | "--no-trace-gc" => {},
                "--use-largepages" => match value {
                    "off" => {},
                    "silent" | "on" => {
                        if let Err(error) = advise_large_pages() {
                            if value == "on" {
                                eprintln!("Warning: could not enable large pages: {error}");
                            }
                        }
                    },
                    _ => usage_error("invalid value for --use-largepages"),
                },
                "--test" => opts.test = true,
                "--test-isolation" | "--experimental-test-isolation" => {
                    opts.test_in_process = value == "none";
                    if !matches!(value, "none" | "process") {
                        usage_error(format!("invalid value for {flag}"));
                    }
                },
                "--test-concurrency" | "--test-timeout" => {
                    if value.parse::<u32>().is_err() {
                        usage_error(format!("invalid value for {flag}"));
                    }
                },
                "--experimental-strip-types"
                | "--no-experimental-strip-types"
                | "--experimental-detect-module"
                | "--no-experimental-detect-module"
                | "--experimental-import-meta-resolve"
                | "--use-strict"
                | "--no-use-strict"
                | "--conditions"
                | "-C"
                | "--disable-warning"
                | "--experimental-print-required-tla"
                | "--frozen-intrinsics"
                | "--trace-exit"
                | "--experimental-require-module"
                | "--no-experimental-require-module"
                | "--preserve-symlinks-main"
                | "--preserve-symlinks"
                | "--redirect-warnings"
                | "--pending-deprecation"
                | "--no-addons"
                | "--experimental-vm-modules"
                | "--experimental-wasm-modules"
                | "--no-experimental-wasm-modules"
                | "--experimental-shadow-realm"
                | "--no-experimental-shadow-realm"
                | "--test-force-exit"
                | "--experimental-test-module-mocks"
                | "--no-experimental-test-module-mocks" => {},
                // node:test reads these from execArgv when a plan is registered.
                "--test-only"
                | "--test-name-pattern"
                | "--test-skip-pattern"
                | "--test-shard"
                | "--test-global-setup"
                | "--test-reporter"
                | "--test-reporter-destination"
                | "--test-update-snapshots" => {},
                #[cfg(feature = "base")]
                "--async-context-frame" | "--no-async-context-frame" => {},
                "--abort-on-uncaught-exception"
                | "--no-deprecation"
                | "--trace-deprecation"
                | "--throw-deprecation" => {},
                _ if flag
                    .strip_prefix("--no-")
                    .is_some_and(|positive| needs_value(&format!("--{positive}"))) =>
                {
                    usage_error(format!(
                        "{flag} is an invalid negation because it is not a boolean option"
                    ))
                },
                _ => usage_error(format!("bad option: {arg}")),
            }
            if from_env {
                self.env_flags.extend_from_slice(&args[start..index]);
            } else {
                self.exec_argv.extend_from_slice(&args[start..index]);
            }
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn cli_watch(opts: &mut crate::watch::Options, flag: &str, inline: Option<&str>) {
    opts.enabled = match inline {
        Some("true") | None => flag == "--watch",
        Some("false") => flag == "--no-watch",
        _ => usage_error("invalid value for --watch"),
    };
}

fn completion() -> ! {
    let mut flags = lexe_process::allowed_env_flags().to_vec();
    flags.extend(
        [
            "--completion-bash",
            "--entry-url",
            "--eval",
            "--help",
            "--interactive",
            "--print",
            "--version",
            "--check",
            "--expose-internals",
            "--stack-size",
            "-c",
            "-e",
            "-h",
            "-i",
            "-p",
            "-v",
        ]
        .map(String::from),
    );
    flags.sort();
    flags.dedup();
    crate::print_cli(format_args!(
        "{}",
        include_str!("completion.bash")
            .replace("@OPTIONS@", &flags.join(" "))
            .trim_end()
    ));
    exit(0)
}

fn syntax_input() -> Result<(String, String), String> {
    use std::io::Read;
    let args = lexe_process::argv();
    if let Some(file) = args.get(1).filter(|v| v.as_str() != "-") {
        let mut path = std::path::PathBuf::from(file);
        if !path.is_file() && path.extension().is_none() {
            path.set_extension("js");
        }
        let path = path
            .canonicalize()
            .map_err(|_| format!("Error: Cannot find module '{file}'"))?;
        let source = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        Ok((path.to_string_lossy().into_owned(), source))
    } else {
        let mut src = String::new();
        std::io::stdin()
            .read_to_string(&mut src)
            .map_err(|e| e.to_string())?;
        Ok(("[stdin]".into(), src))
    }
}

pub async fn check_syntax(vm: &lexe_core::vm::Vm, opts: &Options) {
    use rquickjs::{Function, Object, Value};
    let (file, source) = syntax_input().unwrap_or_else(|message| {
        eprintln!("{message}");
        exit(1)
    });
    let source = source.strip_prefix('\u{feff}').unwrap_or(&source);
    let source = if source.starts_with("#!") {
        source.find('\n').map_or("", |pos| &source[pos..])
    } else {
        source
    };
    let outcome = vm
        .ctx
        .with(|ctx| {
            let (cjs, esm) = match opts.input_mode() {
                Some(t) => (!t.starts_with("module"), t.starts_with("module")),
                None if file == "[stdin]" => (true, true),
                None => lexe_core::modules::module::extensions::syntax_formats(&ctx, &file)
                    .map_err(|_| format!("Invalid package config for {file}"))?,
            };
            let check = |module: bool| -> Result<(), String> {
                let input = if module {
                    source.as_bytes().to_vec()
                } else {
                    let require: Function =
                        ctx.globals().get("require").map_err(|e| e.to_string())?;
                    let module: Object =
                        require.call(("node:module",)).map_err(|e| e.to_string())?;
                    let wrapper: rquickjs::Array =
                        module.get("wrapper").map_err(|e| e.to_string())?;
                    let prefix: String = wrapper.get(0).map_err(|e| e.to_string())?;
                    let suffix: String = wrapper.get(1).map_err(|e| e.to_string())?;
                    format!("{prefix}{source}{suffix}").into_bytes()
                };
                match lexe_core::modules::module::extensions::compile_syntax(
                    &ctx, &file, input, module,
                ) {
                    Ok(()) => Ok(()),
                    Err(err) if err.is_exception() => {
                        let error: Value = ctx.catch();
                        let mut detail = error
                            .as_exception()
                            .and_then(|e| e.message())
                            .unwrap_or_default();
                        if detail.starts_with("expecting ';'") {
                            detail = "Unexpected identifier".into();
                        }
                        Err(format!("{file}\nSyntaxError: {detail}"))
                    },
                    Err(err) => Err(err.to_string()),
                }
            };
            if cjs {
                let result = check(false);
                if result.is_ok() || !esm {
                    return result;
                }
                if check(true).is_ok() {
                    return Ok(());
                }
                result
            } else {
                check(true)
            }
        })
        .await;
    if let Err(message) = outcome {
        eprintln!("{message}");
        lexe_process::EXIT_CODE.store(1, std::sync::atomic::Ordering::Relaxed);
    }
}
