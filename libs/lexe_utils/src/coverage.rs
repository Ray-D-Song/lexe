// SPDX-License-Identifier: Apache-2.0
//! Opt-in function coverage. QuickJS owns one recorder per runtime and
//! supplies source byte offsets at compile time. No JS references or source
//! bodies survive registration, and no counter is added to normal bytecode.

use rquickjs::{qjs, Ctx, Result};
use serde_json::json;
use std::{
    collections::HashMap,
    ffi::{c_char, c_void, CStr},
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

struct Function {
    name: String,
    start: usize,
    end: usize,
    calls: u64,
}

struct Script {
    url: String,
    functions: Vec<Function>,
}

// Convert the compiler's UTF-8 byte positions to JS UTF-16 code units.
// Store one correction per non-ASCII character only for the current script.
#[derive(Default)]
struct Positions {
    prefix: usize,
    length: usize,
    corrections: Vec<(usize, usize)>,
}

impl Positions {
    fn new(source: &str, prefix: usize) -> Self {
        let body = if prefix == 0 {
            source
        } else {
            let wrapped = source.get(prefix..).unwrap_or(source);
            wrapped.strip_suffix("\n});").unwrap_or(wrapped)
        };
        let mut corrections = Vec::new();
        if !body.is_ascii() {
            let mut delta = 0;
            for (i, c) in body.char_indices().filter(|(_, c)| !c.is_ascii()) {
                delta += c.len_utf8() - c.len_utf16();
                corrections.push((i + c.len_utf8(), delta));
            }
        }
        Self {
            prefix,
            length: body.len(),
            corrections,
        }
    }

    fn utf16(&self, offset: usize) -> usize {
        let offset = offset.saturating_sub(self.prefix).min(self.length);
        let i = self
            .corrections
            .partition_point(|&(byte, _)| byte <= offset);
        if i == 0 {
            offset
        } else {
            offset - self.corrections[i - 1].1
        }
    }
}

struct Coverage {
    directory: PathBuf,
    thread: u64,
    scripts: Vec<Script>,
    current: Option<Positions>,
    live: HashMap<usize, (usize, usize)>,
}

impl Coverage {
    fn begin(&mut self, file: &str, source: &[u8], prefix: usize) {
        self.current = None;
        let url = if file.starts_with("file:") {
            file.to_owned()
        } else if Path::new(file).is_absolute() {
            let Ok(url) = url::Url::from_file_path(file) else {
                return;
            };
            url.to_string()
        } else if matches!(file, "[eval]" | "[stdin]" | "[worker eval]") {
            file.to_owned()
        } else {
            return;
        };
        let Ok(text) = std::str::from_utf8(source) else {
            return;
        };
        self.current = Some(Positions::new(text, prefix));
        self.scripts.push(Script {
            url,
            functions: Vec::new(),
        });
    }

    fn register(&mut self, code: usize, name: &str, offset: usize, len: usize) {
        let Some(pos) = &self.current else { return };
        let end = pos.prefix.saturating_add(pos.length);
        if offset > end {
            return;
        }
        // The outer evaluation of Module.wrap creates a function. Only
        // execution of that function counts as running the module body.
        if pos.prefix != 0 && len == 0 {
            return;
        }
        let start = pos.utf16(offset);
        let end = pos.utf16(if len == 0 {
            end
        } else {
            offset.saturating_add(len)
        });
        let id = self.scripts.len() - 1;
        let functions = &mut self.scripts[id].functions;
        self.live.insert(code, (id, functions.len()));
        functions.push(Function {
            name: name.to_owned(),
            start,
            end,
            calls: 0,
        });
    }

    fn write(&mut self) -> io::Result<()> {
        let mut results = Vec::new();
        for (id, script) in self.scripts.iter().enumerate() {
            if !script.functions.iter().any(|f| f.calls > 0) {
                continue;
            }
            let mut functions: Vec<_> = script.functions.iter().collect();
            functions.sort_by_key(|f| (f.start, std::cmp::Reverse(f.end)));
            let entries: Vec<_> = functions
                .into_iter()
                .map(|f| {
                    json!({"functionName": f.name, "isBlockCoverage": false, "ranges": [{
                        "startOffset": f.start, "endOffset": f.end, "count": f.calls
                    }]})
                })
                .collect();
            results.push(
                json!({"scriptId": (id+1).to_string(), "url": script.url, "functions": entries}),
            );
        }
        let data = json!({"result": results, "timestamp": crate::time::monotonic_elapsed_ms() / 1000.0, "lexe": {"engine": "quickjs", "granularity": "function"}});
        let mut timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let pid = std::process::id();
        fs::create_dir_all(&self.directory)?;
        loop {
            let file = self
                .directory
                .join(format!("coverage-{pid}-{timestamp}-{}.json", self.thread));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&file) {
                Ok(mut f) => {
                    let bytes = serde_json::to_vec(&data)?;
                    if let Err(e) = f.write_all(&bytes) {
                        let _ = fs::remove_file(&file);
                        return Err(e);
                    }
                    break;
                },
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => timestamp += 1,
                Err(e) => return Err(e),
            }
        }
        for script in &mut self.scripts {
            for f in &mut script.functions {
                f.calls = 0;
            }
        }
        Ok(())
    }

    fn flush(&mut self) {
        if let Err(e) = self.write() {
            let _ = writeln!(io::stderr().lock(), "Cannot write coverage data: {e}");
        }
    }
}

// Matches JSCoverageEvent in quickjs.h. QuickJS calls synchronously, under
// its runtime lock. Script source, names and bytecode addresses are borrowed
// only for the duration of a callback. GC can reuse addresses after FREE.
unsafe extern "C" fn event(
    opaque: *mut c_void,
    kind: i32,
    key: *const c_void,
    name: *const c_char,
    offset: usize,
    len: usize,
) {
    let ptr = opaque.cast::<Coverage>();
    if kind == 4 {
        drop(Box::from_raw(ptr));
        return;
    }
    let state = &mut *ptr;
    let label = || {
        if name.is_null() {
            ""
        } else {
            CStr::from_ptr(name).to_str().unwrap_or_default()
        }
    };
    let code = key as usize;
    match kind {
        0 if !key.is_null() => state.begin(
            label(),
            std::slice::from_raw_parts(key.cast::<u8>(), len),
            offset,
        ),
        1 => state.register(code, label(), offset, len),
        2 => {
            if let Some(&(script, function)) = state.live.get(&code) {
                let count = &mut state.scripts[script].functions[function].calls;
                *count = count.saturating_add(1);
            }
        },
        3 => {
            state.live.remove(&code);
        },
        5 => state.flush(),
        _ => {},
    }
}

fn runtime(ctx: &Ctx<'_>) -> *mut qjs::JSRuntime {
    unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) }
}

pub fn active(ctx: &Ctx<'_>) -> bool {
    unsafe { !qjs::JS_GetCoverageOpaque(runtime(ctx)).is_null() }
}

pub fn start(ctx: &Ctx<'_>, thread: u64) -> Result<()> {
    // Startup option handling is native. Going through the JS environment
    // proxy would add synthetic reads and writes to --trace-env.
    let env = crate::env_store::current_env_map(ctx);
    let dir = env.read().unwrap().get("NODE_V8_COVERAGE").cloned();
    let Some(dir) = dir.filter(|d| !d.is_empty()) else {
        return Ok(());
    };
    if active(ctx) {
        return Ok(());
    }
    let Ok(directory) = std::path::absolute(dir) else {
        return Ok(());
    };
    let path = directory.to_string_lossy();
    crate::permissions::ensure_fs_write(ctx, &path)?;
    env.write()
        .unwrap()
        .insert("NODE_V8_COVERAGE".into(), path.into_owned());
    let state = Box::new(Coverage {
        directory,
        thread,
        scripts: Vec::new(),
        live: HashMap::new(),
        current: None,
    });
    // The engine releases this Box on stop or runtime destruction.
    unsafe { qjs::JS_SetCoverageHook(runtime(ctx), Some(event), Box::into_raw(state).cast()) };
    Ok(())
}

pub fn take(ctx: Ctx<'_>) {
    // No JS callbacks during collection, so the runtime cannot replace
    // or release the recorder until this function returns.
    unsafe {
        if let Some(state) = qjs::JS_GetCoverageOpaque(runtime(&ctx))
            .cast::<Coverage>()
            .as_mut()
        {
            state.flush();
        }
    }
}

pub fn stop(ctx: Ctx<'_>) {
    unsafe { qjs::JS_SetCoverageHook(runtime(&ctx), None, std::ptr::null_mut()) }
}
