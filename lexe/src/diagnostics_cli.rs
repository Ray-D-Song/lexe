//! Memory-only startup options. Embedded applications receive their arguments intact.
use rquickjs::{function::This, Ctx, Function, Object, Result};
use std::{env, sync::OnceLock};

#[derive(Default)]
struct Options {
    sampling: bool,
    interval: Option<u64>,
    directory: Option<String>,
    name: Option<String>,
    signal: bool,
}
static OPTIONS: OnceLock<Options> = OnceLock::new();

pub fn arguments(raw: Vec<String>, embedded: bool) -> std::result::Result<Vec<String>, String> {
    let mut options = Options::default();
    let env_args = shlex::split(&env::var("LEXE_OPTIONS").unwrap_or_default())
        .ok_or("invalid quotes in LEXE_OPTIONS")?;
    let mut args = env_args;
    let env_count = args.len();
    if !embedded {
        args.extend(raw.iter().skip(1).cloned());
    }
    let mut output = raw.first().cloned().into_iter().collect::<Vec<_>>();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(a, b)| (a, Some(b)));
        match flag {
            "--heap-prof" if inline.is_none() => options.sampling = true,
            "--heap-prof-interval"
            | "--heap-prof-dir"
            | "--heap-prof-name"
            | "--diagnostic-dir"
            | "--heapsnapshot-signal" => {
                let value = match inline {
                    Some(v) => v.to_string(),
                    None => {
                        if i < env_count && i + 1 == env_count {
                            return Err(format!("missing value for {flag} in LEXE_OPTIONS"));
                        }
                        i += 1;
                        args.get(i)
                            .cloned()
                            .ok_or_else(|| format!("missing value for {flag}"))?
                    },
                };
                if value.is_empty() {
                    return Err(format!("empty value for {flag}"));
                }
                match flag {
                    "--heap-prof-interval" => {
                        let n = value
                            .parse::<u64>()
                            .map_err(|_| "invalid sampling interval")?;
                        if n == 0 || n > 1 << 40 {
                            return Err("invalid sampling interval".into());
                        }
                        options.interval = Some(n);
                    },
                    "--heap-prof-name" => {
                        if std::path::Path::new(&value).components().count() != 1
                            || value == "."
                            || value == ".."
                        {
                            return Err("heap profile name must be a filename".into());
                        }
                        options.name = Some(value);
                    },
                    "--heapsnapshot-signal" => {
                        if !cfg!(unix) || value != "SIGUSR2" {
                            return Err(
                                "heap snapshot signal currently supports SIGUSR2 on Unix".into()
                            );
                        }
                        options.signal = true;
                    },
                    _ => options.directory = Some(value),
                }
            },
            _ => {
                if i < env_count {
                    return Err(format!("unsupported LEXE_OPTIONS option: {arg}"));
                }
                // Stop parsing at the script/eval/subcommand. Its flags belong to it.
                output.extend(args[i..].iter().cloned());
                break;
            },
        }
        i += 1;
    }
    if embedded {
        output = raw;
    }
    OPTIONS
        .set(options)
        .map_err(|_| "diagnostic options already initialized")?;
    Ok(output)
}
// The threshold is computed from the per-isolate allocator limit.
pub fn configure_near_limit(ctx: &Ctx<'_>) {
    if let Some(count) = lexe_process::exec_option("--heapsnapshot-near-heap-limit")
        .and_then(|n| n.parse::<u32>().ok())
    {
        lexe_core::modules::v8::heap::set_near_limit(ctx.clone(), count);
    }
}

pub fn initialize(ctx: &Ctx<'_>) -> Result<()> {
    configure_near_limit(ctx);
    let Some(options) = OPTIONS.get() else {
        return Ok(());
    };
    if options.signal {
        let process: Object = ctx.globals().get("process")?;
        let on: Function = process.get("on")?;
        let listener = Function::new(ctx.clone(), |ctx: Ctx| snapshot(&ctx))?;
        on.call::<_, ()>((This(process), "SIGUSR2", listener))?;
        #[cfg(unix)]
        lexe_process::route_self_signal(libc::SIGUSR2, crate::signal_bridge::queue_snapshot_signal);
    }
    if !options.sampling {
        return Ok(());
    }
    let config = Object::new(ctx.clone())?;
    config.set("sampling", options.sampling)?;
    config.set("interval", options.interval)?;
    config.set(
        "directory",
        options.directory.clone().unwrap_or_else(|| ".".into()),
    )?;
    config.set("name", options.name.clone())?;
    let setup: rquickjs::Function = ctx.eval(r#"config => {
      const d = require('lexe:diagnostics');
      const fs = require('node:fs');
      const path = require('node:path');
      if (!config.sampling) return;
      d.startHeapSampling({ samplingInterval: config.interval || 524288 });
      process.once('exit', () => {
        try {
          const data = d.stopHeapSampling();
          const filename = path.join(config.directory, config.name || `Heap.${Date.now()}.${process.pid}.heapprofile`);
          const temp = filename + '.tmp';
          let created = false;
          try {
            fs.writeFileSync(temp, JSON.stringify(data), { mode: 0o600, flag: 'wx' });
            created = true;
            fs.renameSync(temp, filename);
          } catch (error) { if (created) { try { fs.unlinkSync(temp); } catch {} } throw error; }
        } catch (error) { console.error('heap profile:', error); }
      });
    }"#)?;
    setup.call((config,))
}

fn snapshot(ctx: &Ctx<'_>) {
    let directory = OPTIONS
        .get()
        .and_then(|o| o.directory.as_deref())
        .unwrap_or(".");
    let filename = std::path::Path::new(directory).join(format!(
        "Heap.{}.{}.heapsnapshot",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    match lexe_core::modules::v8::heap::write_heap_snapshot(
        ctx.clone(),
        rquickjs::function::Opt(Some(filename.to_string_lossy().into_owned())),
    ) {
        Ok(file) => eprintln!("Heap snapshot written to {file}"),
        Err(error) => {
            let exception = ctx.catch();
            eprintln!("heap snapshot failed: {error}: {exception:?}");
        },
    }
}
