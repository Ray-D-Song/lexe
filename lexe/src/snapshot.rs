//! Startup snapshots contain trusted application source and a graph of values.
//! Never pass bytes read from a blob to JS_ReadObject. The optional bootstrap
//! cache must match the bytes embedded in this executable exactly.
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use lexe_core::{startup::DEFAULT, vm::Vm};
use rquickjs::{qjs, Ctx, Function, Value};
use sha2::{Digest, Sha256};

const MAGIC: &[u8] = b"LEXE-STARTUP\x01";

pub enum Plan {
    Build {
        entry: String,
        source: String,
        path: PathBuf,
        compact: bool,
    },
    Load {
        entry: String,
        source: String,
        state: String,
    },
}

fn check(access: &str, path: &Path) -> io::Result<()> {
    if !lexe_utils::permissions::has(access, Some(&path.to_string_lossy())) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("ERR_ACCESS_DENIED: {access} {}", path.display()),
        ));
    }
    Ok(())
}

fn write(path: &Path, parts: &[&[u8]]) -> io::Result<()> {
    check("fs.write", path)?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    // Publish a complete image, without following an existing destination
    // symlink, truncating a hard link, or clobbering the previous image on error.
    let scratch = path.with_file_name(format!(".lexe-snapshot-{}.tmp", std::process::id()));
    let mut file = opts.open(&scratch)?;
    let result = parts.iter().try_for_each(|bytes| file.write_all(bytes));
    drop(file);
    let result = result.and_then(|_| fs::rename(&scratch, path));
    if result.is_err() {
        let _ = fs::remove_file(&scratch);
    }
    result
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Startup snapshot does not match this Lexe build",
    )
}

fn load(bytes: &[u8]) -> io::Result<Plan> {
    let data = bytes.strip_prefix(MAGIC).ok_or_else(invalid)?;
    let data = data.strip_prefix(DEFAULT).unwrap_or(data);
    let (digest, data) = data.split_at_checked(32).ok_or_else(invalid)?;
    let mut hash = Sha256::new();
    hash.update(DEFAULT);
    hash.update(data);
    if hash.finalize().as_slice() != digest {
        return Err(invalid());
    }
    let mut rest = data;
    let mut field = || {
        let (len, buf) = rest.split_at_checked(8).ok_or_else(invalid)?;
        let len =
            usize::try_from(u64::from_le_bytes(len.try_into().unwrap())).map_err(|_| invalid())?;
        let (value, buf) = buf.split_at_checked(len).ok_or_else(invalid)?;
        rest = buf;
        Ok::<_, io::Error>(
            std::str::from_utf8(value)
                .map_err(|_| invalid())?
                .to_owned(),
        )
    };
    let plan = Plan::Load {
        entry: field()?,
        source: field()?,
        state: field()?,
    };
    if !rest.is_empty() {
        return Err(invalid());
    }
    Ok(plan)
}

fn save(path: &Path, entry: &str, source: &str, state: &str, compact: bool) -> io::Result<()> {
    let fields = [entry.as_bytes(), source.as_bytes(), state.as_bytes()];
    let lengths = fields.map(|field| (field.len() as u64).to_le_bytes());
    let mut hash = Sha256::new();
    hash.update(DEFAULT);
    for (len, bytes) in lengths.iter().zip(&fields) {
        hash.update(len);
        hash.update(bytes);
    }
    let digest = hash.finalize();
    let cache = if compact { &[] } else { DEFAULT };
    write(
        path,
        &[
            MAGIC,
            cache,
            digest.as_slice(),
            &lengths[0],
            fields[0],
            &lengths[1],
            fields[1],
            &lengths[2],
            fields[2],
        ],
    )
}

pub fn prepare(args: &[String], plan: &mut Option<Plan>) -> io::Result<bool> {
    let config = lexe_process::exec_option("--build-snapshot-config");
    let build = config.is_some() || lexe_process::has_exec_flag("--build-snapshot");
    let file = lexe_process::exec_option("--snapshot-blob");
    if !build && file.is_none() {
        return Ok(false);
    }
    if lexe_process::has_exec_flag("--no-node-snapshot") {
        return Err(io::Error::other(
            "--no-node-snapshot conflicts with snapshot options",
        ));
    }
    let path = std::path::absolute(file.as_deref().unwrap_or("snapshot.blob"))?;
    if !build {
        check("fs.read", &path)?;
        let bytes = fs::read(&path).unwrap_or_else(|err| {
            eprintln!("Cannot open {}: {err}", path.display());
            std::process::exit(14)
        });
        if bytes != DEFAULT && !matches!(args.first().map(String::as_str), Some("-h" | "--help")) {
            *plan = Some(load(&bytes)?);
            if std::env::var("NODE_DEBUG_NATIVE").is_ok_and(|flags| {
                flags
                    .split([',', ' '])
                    .any(|item| item == "*" || item.eq_ignore_ascii_case("code_cache"))
            }) {
                // Globals and the rejection handler are the two cached bootstrap scripts.
                let cached = if bytes[MAGIC.len()..].starts_with(DEFAULT) {
                    2
                } else {
                    0
                };
                eprintln!("[code_cache] snapshot contains {cached} code cache entries");
            }
        }
        return Ok(false);
    }
    check("fs.write", &path)?;
    if (args == ["node:generate_default_snapshot"] || args == ["node:embedded_snapshot_main"])
        && config.is_none()
    {
        write(&path, &[DEFAULT])?;
        return Ok(true);
    }
    let (entry, compact) = if let Some(config) = config {
        check("fs.read", Path::new(&config))?;
        let doc: serde_json::Value = fs::read(&config)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or_else(|| {
                io::Error::other(format!("Cannot read snapshot configuration from {config}"))
            })?;
        let builder = doc["builder"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                io::Error::other(format!(
                    "\"builder\" field of {config} is not a non-empty string"
                ))
            })?;
        (
            builder.to_owned(),
            doc["withoutCodeCache"].as_bool().unwrap_or(false),
        )
    } else if let Some(entry) = args.first() {
        (entry.to_owned(), false)
    } else {
        eprintln!("--build-snapshot must be used with an entry point script");
        std::process::exit(9)
    };
    let filename = std::path::absolute(&entry)?;
    check("fs.read", &filename)?;
    let source = fs::read_to_string(&filename)?;
    let entry = filename.to_string_lossy().into_owned();
    *plan = Some(Plan::Build {
        entry,
        source,
        path,
        compact,
    });
    Ok(false)
}

// The codec is scoped to one synchronous traversal. Its entry function and
// all nested function templates stay rooted until the callback returns.
fn with_codec<'js>(
    ctx: Ctx<'js>,
    entry: Function<'js>,
    restore: bool,
    callback: Function<'js>,
) -> rquickjs::Result<Value<'js>> {
    unsafe {
        let v = qjs::JS_WithSnapshotCodec(
            ctx.as_raw().as_ptr(),
            entry.as_raw(),
            restore,
            callback.as_raw(),
        );
        if qjs::JS_IsException(v) {
            return Err(rquickjs::Error::Exception);
        }
        Ok(Value::from_raw(ctx, v))
    }
}

impl Plan {
    // A deserialize main replaces the script/REPL. Without one, deserialize
    // hooks finish before the requested CLI entry point is evaluated.
    pub async fn start(&self, vm: &Vm) -> bool {
        let mut handled = true;
        vm.run_with(|ctx| {
            let run: Function = ctx.eval(include_str!("snapshot.js"))?;
            let codec = Function::new(ctx.clone(), with_codec)?;
            match self {
                Self::Build {
                    entry,
                    source,
                    path,
                    compact,
                } => {
                    let (name, text, target, compact) =
                        (entry.clone(), source.clone(), path.clone(), *compact);
                    let writer = Function::new(ctx.clone(), move |ctx: Ctx<'_>, state: String| {
                        save(&target, &name, &text, &state, compact).map_err(|err| {
                            rquickjs::Exception::throw_message(&ctx, &err.to_string())
                        })
                    })?;
                    run.call::<_, ()>((
                        entry.as_str(),
                        source.as_str(),
                        codec,
                        rquickjs::Null,
                        writer,
                    ))?;
                },
                Self::Load {
                    entry,
                    source,
                    state,
                } => {
                    handled = run.call((entry.as_str(), source.as_str(), codec, state.as_str()))?;
                },
            }
            Ok(())
        })
        .await;
        handled
    }
}
