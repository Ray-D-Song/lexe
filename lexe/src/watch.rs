//! Watch the script in a separate process. The supervisor never loads user
//! code, so a blocked event loop can be replaced and preloads run only once.
use crate::node_cli::NodeCliFlags;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::HashSet,
    env,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    sync::mpsc,
};
type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Default)]
pub struct Options {
    pub enabled: bool,
    pub paths: Vec<PathBuf>,
    pub env_files: Vec<PathBuf>,
    pub loaded_env: Vec<String>,
    pub preserve: bool,
}

fn loaded_path(name: &str) -> Option<std::borrow::Cow<'_, str>> {
    if name.starts_with("file:") {
        let file = url::Url::parse(name).ok()?.to_file_path().ok()?;
        Some(file.to_string_lossy().into_owned().into())
    } else if Path::new(name).is_absolute() && !name.contains('\0') {
        Some(name.into())
    } else {
        None
    }
}

/// Send both ESM and CommonJS dependencies over the existing test event
/// channel. require.cache alone misses dynamic imports and ESM dependencies.
pub fn observe_test_dependencies() {
    use std::{io::Write, sync::OnceLock};
    static PREFIX: OnceLock<String> = OnceLock::new();
    let Ok(context) = env::var("LEXE_TEST_CONTEXT") else {
        return;
    };
    let Ok(options) = serde_json::from_str::<serde_json::Value>(&context) else {
        return;
    };
    if options["watch"] != true {
        return;
    }
    let Some(prefix) = options["prefix"].as_str() else {
        return;
    };
    if !prefix.starts_with("\x1elexe-") || !prefix.ends_with(':') {
        return;
    }
    let _ = PREFIX.set(prefix.to_owned());
    lexe_core::modules::module::observe_loaded_files(|name| {
        let Some(file) = loaded_path(name) else {
            return;
        };
        let record = serde_json::json!({"type": "dependency", "data": {"file": file}});
        let _ = writeln!(io::stdout().lock(), "{}{record}", PREFIX.get().unwrap());
    });
}

#[cfg(unix)]
mod dependencies {
    use std::{
        env,
        io::{self, Write},
        os::unix::{
            io::{AsRawFd, FromRawFd},
            net::UnixStream,
        },
        sync::{Mutex, OnceLock},
    };
    use tokio::process::Command;
    const FD: &str = "LEXE_WATCH_FD";
    static CHANNEL: OnceLock<Mutex<UnixStream>> = OnceLock::new();

    pub fn prepare(cmd: &mut Command) -> io::Result<(tokio::net::UnixStream, UnixStream)> {
        use std::os::unix::process::CommandExt;
        let (reader, writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        let fd = writer.as_raw_fd();
        cmd.env(FD, fd.to_string());
        // Only clear CLOEXEC in the child. The caller owns writer until spawn.
        unsafe {
            cmd.as_std_mut().pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok((tokio::net::UnixStream::from_std(reader)?, writer))
    }

    pub fn install() {
        let Some(raw) = env::var_os(FD) else { return };
        // Before the CLI creates Tokio worker threads or invokes JS.
        unsafe { env::remove_var(FD) };
        let Ok(fd) = raw.to_string_lossy().parse::<i32>() else {
            return;
        };
        if fd < 3 || env::var("NODE_CHANNEL_FD").ok().as_deref() == raw.to_str() {
            return;
        }
        // Validate the inherited endpoint before taking ownership of it.
        let stream = unsafe {
            let mut addr: libc::sockaddr_storage = std::mem::zeroed();
            let mut len = std::mem::size_of_val(&addr) as libc::socklen_t;
            if libc::getpeername(
                fd,
                (&mut addr as *mut libc::sockaddr_storage).cast(),
                &mut len,
            ) != 0
                || addr.ss_family as i32 != libc::AF_UNIX
                || libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0
            {
                return;
            }
            UnixStream::from_raw_fd(fd)
        };
        let _ = CHANNEL.set(Mutex::new(stream));
        lexe_core::modules::module::observe_loaded_files(|name| {
            let Some(name) = super::loaded_path(name) else {
                return;
            };
            if let Ok(mut channel) = CHANNEL.get().unwrap().lock() {
                let _ = channel
                    .write_all(name.as_bytes())
                    .and_then(|_| channel.write_all(&[0]));
            }
        });
    }
}

#[cfg(unix)]
pub use dependencies::install as observe_dependencies;

struct Files {
    watcher: RecommendedWatcher,
    dirs: HashSet<PathBuf>,
    files: HashSet<PathBuf>,
    directories: Vec<PathBuf>,
}

impl Files {
    fn new() -> notify::Result<(Self, mpsc::UnboundedReceiver<notify::Result<Event>>)> {
        let (tx, rx) = mpsc::unbounded_channel();
        let watcher = notify::recommended_watcher(move |event| {
            let _ = tx.send(event);
        })?;
        Ok((
            Self {
                watcher,
                dirs: HashSet::new(),
                files: HashSet::new(),
                directories: Vec::new(),
            },
            rx,
        ))
    }

    fn add(&mut self, path: &Path) -> Result<(), Error> {
        let path = std::path::absolute(path)?;
        if !lexe_utils::permissions::has("fs.read", Some(&path.to_string_lossy())) {
            return Err(format!("Access denied: fs.read {}", path.display()).into());
        }
        if path.is_dir() {
            self.watcher.watch(&path, RecursiveMode::Recursive)?;
            self.directories.push(path);
        } else {
            // Watch the parent to survive atomic editor replacements.
            let dir = path.parent().ok_or("missing parent directory")?;
            if self.dirs.insert(dir.to_owned()) {
                self.watcher.watch(dir, RecursiveMode::NonRecursive)?;
            }
            self.files.insert(path);
        }
        Ok(())
    }
    fn matches(&self, event: &Event) -> bool {
        !matches!(event.kind, EventKind::Access(_))
            && event.paths.iter().any(|path| {
                self.files.contains(path)
                    || self.directories.iter().any(|dir| path.starts_with(dir))
            })
    }
}

async fn stop(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // A still-owned child cannot have its pid reused until it is reaped.
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
        if matches!(
            tokio::time::timeout(Duration::from_millis(500), child.wait()).await,
            Ok(Ok(_))
        ) {
            return;
        }
    }
    let _ = child.kill().await;
}

fn command(cli: &NodeCliFlags) -> Result<Command, Error> {
    let mut cmd = Command::new(env::current_exe()?);
    cmd.kill_on_drop(true).args(&cli.exec_argv);
    if cli.argv[1].starts_with('-') {
        cmd.arg("--");
    }
    cmd.args(&cli.argv[1..]);
    // Do not freeze values read from .env in the supervisor.
    if env::var_os("NODE_OPTIONS").is_some() {
        cmd.env(
            "NODE_OPTIONS",
            shlex::try_join(cli.env_flags.iter().map(String::as_str))?,
        );
    }
    for key in &cli.watch.loaded_env {
        if key != "NODE_OPTIONS" {
            cmd.env_remove(key);
        }
    }
    Ok(cmd)
}

async fn run_one(cli: &NodeCliFlags, display: &str) -> Result<(), Error> {
    let (mut files, mut changes) = Files::new()?;
    let auto = cli.watch.paths.is_empty();
    if auto {
        files.add(Path::new(&cli.argv[1]))?;
        for file in &cli.watch.env_files {
            files.add(file)?;
        }
    } else {
        for file in &cli.watch.paths {
            files.add(file)?;
        }
    }
    let mut cmd = command(cli)?;
    #[cfg(unix)]
    let (reader, writer) = dependencies::prepare(&mut cmd)?;
    #[cfg(not(unix))]
    let reader = tokio::io::empty();
    let mut child = cmd.spawn()?;
    #[cfg(unix)]
    drop(writer);
    let mut dependencies = BufReader::new(reader);
    let mut loaded = Vec::new();
    let mut eof = false;
    let mut running = true;
    loop {
        tokio::select! {
            biased;
            received=dependencies.read_until(0,&mut loaded), if !eof => {
                if received?==0 {eof=true;}
                else if auto {
                    loaded.pop();
                    if let Ok(name)=std::str::from_utf8(&loaded) {
                        let path=Path::new(name);
                        if path.is_file() {files.add(path)?;}
                    }
                }
                loaded.clear();
            }
            status=child.wait(), if running => {
                running=false;
                let verb=if status?.success() {"Completed"} else {"Failed"};
                println!("{verb} running {display}. Waiting for file changes before restarting...");
            }
            change=changes.recv()=>{
                let event=change.ok_or("watcher stopped")??;
                if files.matches(&event){break}
            }
        }
    }
    tokio::time::sleep(Duration::from_millis(35)).await;
    if running {
        stop(&mut child).await
    }
    if !cli.watch.preserve && io::stdout().is_terminal() {
        print!("\x1bc");
    }
    println!("Restarting {display}");
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
pub async fn supervise(mut cli: NodeCliFlags) -> Result<ExitCode, Error> {
    if cli.argv.len() < 2
        || matches!(
            cli.argv[1].as_str(),
            "-" | "-e" | "-p" | "-ep" | "-pe" | "--print" | "--eval"
        )
        || cli.options.check
        || cli.options.interactive
    {
        return Err("--watch requires a script file".into());
    }
    if cli.permission_enabled {
        lexe_utils::permissions::init(std::mem::take(&mut cli.permission_config));
    }
    let args = cli.argv[1..].join(" ");
    let display = if args.contains('\'') && !args.contains('"') {
        format!("\"{args}\"")
    } else {
        format!("'{}'", args.replace('\\', "\\\\").replace('\'', "\\'"))
    };
    #[cfg(unix)]
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let shutdown = async {
        #[cfg(unix)]
        tokio::select! { _=term.recv()=>{}, _=tokio::signal::ctrl_c()=>{} }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    };
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _=&mut shutdown=>return Ok(ExitCode::SUCCESS),
            result=run_one(&cli,&display)=>result?,
        }
    }
}
