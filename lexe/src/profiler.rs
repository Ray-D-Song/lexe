//! QuickJS function samples. A tick is taken on the JS thread at the
//! first interpreter safe point after the interval, never on a timer thread.
use rquickjs::{qjs, Ctx, Exception, Result};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    ffi::{c_char, c_void, CStr},
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    time::{SystemTime, UNIX_EPOCH},
};

const HEADER: &str = "lexe-prof,1,quickjs";

struct Recorder {
    file: File,
    failed: bool,
}

unsafe extern "C" fn release(ptr: *mut c_void) {
    // The runtime releases its recorder on replacement or destruction.
    unsafe { drop(Box::from_raw(ptr.cast::<Recorder>())) }
}

unsafe extern "C" fn sample(
    ptr: *mut c_void,
    elapsed: u64,
    name: *const c_char,
    file: *const c_char,
    line: i32,
) {
    // QuickJS calls synchronously on this isolate's single JS thread.
    let recorder = unsafe { &mut *ptr.cast::<Recorder>() };
    if recorder.failed {
        return;
    }
    let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
    let file = unsafe { CStr::from_ptr(file) }.to_string_lossy();
    let data = json!({
        "time": elapsed, "name": name, "file": file, "line": line,
    });
    // Write whole records even if JS calls process.exit() without draining.
    let record = format!("tick,{data}\n");
    if let Err(error) = recorder.file.write_all(record.as_bytes()) {
        recorder.failed = true;
        eprintln!("--prof: {error}");
    }
}

pub fn initialize(ctx: &Ctx<'_>, thread: u64) -> Result<()> {
    if !lexe_process::has_exec_flag("--prof") {
        return Ok(());
    }
    let interval = lexe_process::exec_option("--prof-sampling-interval")
        .map(|arg| {
            arg.parse::<u64>()
                .ok()
                .filter(|v| (1..=60_000_000).contains(v))
                .ok_or_else(|| Exception::throw_range(ctx, "Invalid --prof-sampling-interval"))
        })
        .transpose()?
        .unwrap_or(1000);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = format!(
        "isolate-{}-{thread}-{stamp}-quickjs.log",
        std::process::id()
    );
    lexe_utils::permissions::ensure_fs_write(ctx, &path)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    writeln!(file, "{HEADER},{interval},{thread}")?;
    let ptr = Box::into_raw(Box::new(Recorder {
        file,
        failed: false,
    }));
    unsafe {
        qjs::JS_SetTickHandler(
            qjs::JS_GetRuntime(ctx.as_raw().as_ptr()),
            Some(sample),
            Some(release),
            ptr.cast(),
            interval,
        );
    }
    Ok(())
}

fn process<R: BufRead, W: Write>(reader: R, mut out: W, preprocess: bool) -> io::Result<()> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid Lexe profile");
    let mut lines = reader.lines();
    let header = lines.next().transpose()?.ok_or_else(invalid)?;
    let (interval, thread) = header
        .strip_prefix(HEADER)
        .and_then(|s| s.strip_prefix(','))
        .and_then(|s| s.split_once(','))
        .ok_or_else(invalid)?;
    let interval = interval.parse::<u64>().map_err(|_| invalid())?;
    let thread = thread.parse::<u64>().map_err(|_| invalid())?;
    let mut counts = BTreeMap::new();
    let mut ticks = Vec::new();
    let mut total = 0u64;
    for line in lines {
        let line = line?;
        let tick: Value = serde_json::from_str(line.strip_prefix("tick,").ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        let name = tick["name"].as_str().ok_or_else(invalid)?;
        let file = tick["file"].as_str().ok_or_else(invalid)?;
        let line = tick["line"].as_i64().ok_or_else(invalid)?;
        let _time = tick["time"].as_u64().ok_or_else(invalid)?;
        if preprocess {
            ticks.push(tick);
        } else {
            let name = if name.is_empty() { "<anonymous>" } else { name };
            *counts
                .entry(format!("{name} ({file}:{line})"))
                .or_insert(0u64) += 1;
        }
        total += 1;
    }
    if preprocess {
        let report =
            json!({"engine":"quickjs","intervalMicros":interval,"thread":thread,"ticks":ticks});
        serde_json::to_writer(&mut out, &report)?;
        return writeln!(out);
    }
    writeln!(
        out,
        "Lexe QuickJS function profile, thread {thread}, {total} samples, {interval} us interval"
    )?;
    let mut rows = counts.into_iter().collect::<Vec<_>>();
    rows.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    for (name, count) in rows {
        writeln!(
            out,
            "{count:>7} {:>6.2}% {}",
            100.0 * count as f64 / total as f64,
            name.escape_default()
        )?;
    }
    Ok(())
}

pub fn print(ctx: &Ctx<'_>, args: &[String]) -> Result<()> {
    let name = args
        .first()
        .ok_or_else(|| Exception::throw_type(ctx, "--prof-process requires a log file"))?;
    lexe_utils::permissions::ensure_fs_read(ctx, name)?;
    let reader = BufReader::new(File::open(name)?);
    process(
        reader,
        io::stdout().lock(),
        lexe_process::has_exec_flag("--preprocess"),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ticks_are_data_and_bad_input_is_rejected() {
        let line = json!({"time":12,"file":"a,b.js","line":3,"name":"\nentry"});
        let log = format!("{HEADER},1000,7\ntick,{line}\ntick,{line}\n");
        let mut out = Vec::new();
        process(log.as_bytes(), &mut out, true).unwrap();
        let result: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(result["ticks"][1], line);
        out.clear();
        process(log.as_bytes(), &mut out, false).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(r"100.00% \nentry (a,b.js:3)"));
        assert!(process(b"other log\n".as_slice(), io::sink(), true).is_err());
        assert!(process(
            format!("{HEADER},10,1\ntick,{{}}\n").as_bytes(),
            io::sink(),
            true
        )
        .is_err());
    }
}
