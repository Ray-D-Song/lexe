// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//! The synchronous fd family: `openSync`, `writeSync`, `readSync`, `closeSync`,
//! `fstatSync`, `fchmodSync`, `fchownSync`, `fdatasyncSync`, `fsyncSync`,
//! `ftruncateSync`, `futimesSync`, `readvSync`, `writevSync`.
//!
//! Node hands out real OS file descriptors, and every fd-based API — sync or
//! async — operates on that same descriptor, so they share one file offset.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    io::{Read, Write},
    path::PathBuf,
    sync::Arc,
    thread::{self, ThreadId},
};

#[cfg(not(unix))]
use std::io::{Seek, SeekFrom};

use lexe_buffer::ArrayBufferView;
use rquickjs::{function::Opt, Ctx, Exception, FromJs, Function, Result, Value};

use crate::errors::throw_fs_error;
use crate::read::{prepare_read, ReadApi};
use crate::stats::{metadata_to_stats, parse_stat_options};
use crate::validate::MAX_SAFE_INTEGER;

/// One open descriptor, as the sync API sees it.
pub(crate) struct FdEntry {
    /// Raw descriptor or a FileHandle clone sharing the same offset.
    pub(crate) file: std::fs::File,
    pub(crate) path: PathBuf,
    /// Only unmanaged descriptors belong to the opening worker. Managed
    /// FileHandles own the underlying fd themselves.
    owner: Option<ThreadId>,
}

/// Descriptor number → entry, keyed by the real OS fd like Node.
static FDS: std::sync::Mutex<Option<HashMap<i32, Arc<FdEntry>>>> = std::sync::Mutex::new(None);

thread_local! {
    static TRACKED: RefCell<Option<HashSet<i32>>> = const { RefCell::new(None) };
}

/// One JS isolate runs on one OS thread. Keep a local set for cross-worker
/// warnings, and verify ownership under the table lock before closing: the
/// parent may have closed the fd and reused its number.
pub fn track_worker_fds() -> impl Drop {
    struct Scope(std::marker::PhantomData<std::rc::Rc<()>>);
    impl Drop for Scope {
        fn drop(&mut self) {
            let Some(tracked) = TRACKED.take() else {
                return;
            };
            let owner = Some(thread::current().id());
            let mut guard = FDS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(table) = guard.as_mut() {
                for fd in tracked {
                    if table.get(&fd).is_some_and(|entry| entry.owner == owner) {
                        if let Some(entry) = table.remove(&fd) {
                            release(fd, entry);
                        }
                    }
                }
            }
        }
    }
    TRACKED.set(Some(HashSet::new()));
    Scope(std::marker::PhantomData)
}

fn track(ctx: &Ctx<'_>, fd: i32, opening: bool) {
    let unexpected = TRACKED.with_borrow_mut(|slot| {
        let Some(fds) = slot else { return false };
        if opening {
            !fds.insert(fd)
        } else {
            !fds.remove(&fd)
        }
    });
    if unexpected {
        let detail = if opening {
            "opened in unmanaged mode twice"
        } else {
            "closed but not opened in unmanaged mode"
        };
        // A custom warning handler must not change ownership of a successful
        // operation or leave a pending QuickJS exception.
        let warn = || -> Result<()> {
            let process: rquickjs::Object = ctx.globals().get("process")?;
            let emit: Function = process.get("emitWarning")?;
            emit.call((
                rquickjs::function::This(process),
                format!("File descriptor {fd} {detail}"),
            ))
        };
        if let Err(rquickjs::Error::Exception) = warn() {
            ctx.catch();
        }
    }
}

/// Register a descriptor opened elsewhere (e.g. `fs.promises.open`) so the sync
/// family can operate on it. `file` must be a clone sharing the offset.
pub fn register(fd: i32, file: std::fs::File, path: PathBuf) {
    let mut guard = FDS.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(HashMap::new).insert(
        fd,
        Arc::new(FdEntry {
            file,
            path,
            owner: None,
        }),
    );
}

/// Remove a descriptor registered by `FileHandle` when the handle closes.
pub fn unregister(fd: i32) -> bool {
    let mut guard = FDS.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_mut().is_some_and(|m| m.remove(&fd).is_some())
}

/// True when `fd` is open in this table.
pub fn is_open(fd: i32) -> bool {
    let guard = FDS.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().is_some_and(|m| m.contains_key(&fd))
}

/// Numeric `code` on an exception, the way Node reports these.
pub(crate) fn throw_with_code<'js>(
    ctx: &Ctx<'js>,
    code: &str,
    name: &str,
    message: &str,
) -> rquickjs::Error {
    let constructor: rquickjs::Function = match ctx.eval(name) {
        Ok(f) => f,
        Err(err) => return err,
    };
    let Ok(value): std::result::Result<Value, _> = constructor.call((message,)) else {
        return Exception::throw_message(ctx, message);
    };
    if let Some(obj) = value.as_object() {
        let _ = obj.set("code", code);
    }
    match Exception::from_value(value) {
        Ok(exception) => exception.throw(),
        Err(err) => err,
    }
}

/// `EBADF` carrying the failing syscall, matching Node's shape.
pub(crate) fn throw_ebadf<'js>(ctx: &Ctx<'js>, fd: i32, syscall: &str) -> rquickjs::Error {
    let message = format!("EBADF: bad file descriptor, {syscall}");
    match Exception::from_message(ctx.clone(), &message) {
        Ok(exception) => {
            let obj = exception.as_object();
            let _ = obj.set("code", "EBADF");
            let _ = obj.set("errno", -9_i32);
            let _ = obj.set("syscall", syscall);
            let _ = obj.set("fd", fd);
            exception.throw()
        },
        Err(err) => err,
    }
}

/// `EINVAL` with the failing syscall, matching Node's wording
/// (`EINVAL: invalid argument, read`).
pub(crate) fn throw_einval<'js>(ctx: &Ctx<'js>, syscall: &str) -> rquickjs::Error {
    let message = format!("EINVAL: invalid argument, {syscall}");
    match Exception::from_message(ctx.clone(), &message) {
        Ok(exception) => {
            let obj = exception.as_object();
            let _ = obj.set("code", "EINVAL");
            let _ = obj.set("errno", -22_i32);
            let _ = obj.set("syscall", syscall);
            exception.throw()
        },
        Err(err) => err,
    }
}

pub(crate) fn throw_out_of_range<'js>(ctx: &Ctx<'js>, message: &str) -> rquickjs::Error {
    throw_with_code(ctx, "ERR_OUT_OF_RANGE", "RangeError", message)
}

pub(crate) fn throw_invalid_arg_type<'js>(ctx: &Ctx<'js>, message: &str) -> rquickjs::Error {
    throw_with_code(ctx, "ERR_INVALID_ARG_TYPE", "TypeError", message)
}

pub(crate) fn throw_invalid_arg_value<'js>(ctx: &Ctx<'js>, message: &str) -> rquickjs::Error {
    throw_with_code(ctx, "ERR_INVALID_ARG_VALUE", "TypeError", message)
}

/// Single-buffer reads accept an exact BigInt position. Reserve room for
/// the entire read before converting to the signed offset used by the OS.
pub(crate) fn parse_read_position<'js>(
    ctx: &Ctx<'js>,
    value: Option<&Value<'js>>,
    length: usize,
) -> Result<Option<i64>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() || value.is_undefined() {
        return Ok(None);
    }
    if let Some(big) = value.as_big_int() {
        // JS_ToBigInt64 wraps modulo 2^64. Reject aliases of valid offsets.
        let n = big.clone().to_i64()?;
        let exact = rquickjs::BigInt::from_i64(ctx.clone(), n)?;
        let same = unsafe {
            rquickjs::qjs::JS_IsStrictEqual(
                ctx.as_raw().as_ptr(),
                value.as_raw(),
                exact.as_value().as_raw(),
            )
        };
        let max = i64::MAX - length as i64;
        if !same || !(-1..=max).contains(&n) {
            return Err(throw_out_of_range(
                ctx,
                &format!("The value of \"position\" is out of range. It must be >= -1 && <= {max}"),
            ));
        }
        return Ok((n >= 0).then_some(n));
    }
    if let Some(n) = value.as_number() {
        if !n.is_finite() || n.fract() != 0.0 {
            return Err(throw_out_of_range(
                ctx,
                &format!("The value of \"position\" is out of range. It must be an integer. Received {n}"),
            ));
        }
        if !(-1.0..=MAX_SAFE_INTEGER).contains(&n) {
            return Err(throw_out_of_range(
                ctx,
                &format!("The value of \"position\" is out of range. It must be >= -1 && <= {MAX_SAFE_INTEGER}. Received {n}"),
            ));
        }
        return Ok((n >= 0.0).then_some(n as i64));
    }
    Err(throw_invalid_arg_type(
        ctx,
        &format!(
            "The \"position\" argument must be of type bigint or integer. Received {}",
            lexe_utils::error::describe_argument(Some(value))
        ),
    ))
}

/// Node uses the shared cursor for a write or vector I/O whose file
/// position is not a safe JS integer. This does not apply to view offsets.
pub(crate) fn parse_position_lenient(value: Option<&Value<'_>>) -> Option<i64> {
    let n = value?.as_number()?;
    (n.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(&n)).then_some(n as i64)
}

/// Convert JS `number | Date | string` timestamp to seconds since UNIX epoch.
pub(crate) fn utimes_value_to_secs<'js>(ctx: &Ctx<'js>, t: Value<'js>) -> Result<f64> {
    use lexe_utils::primordials::{BasePrimordials, Primordial};
    // Only negative numbers mean "now". Dates and numeric strings may
    // represent times before 1970. Never call getTime on an arbitrary object.
    if let Some(n) = t.as_number().filter(|n| n.is_finite()) {
        if n < 0.0 {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            return Ok(now.as_millis() as f64 / 1000.0);
        }
        return Ok(n);
    }
    if t.is_string() {
        let n = rquickjs::Coerced::<f64>::from_js(ctx, t.clone())?.0;
        if n.is_finite() {
            return Ok(n);
        }
    }
    // SAFETY: t remains rooted in this context for the class check.
    if unsafe { rquickjs::qjs::JS_IsDate(t.as_raw()) } {
        let get_time = BasePrimordials::get(ctx)?.function_date_get_time.clone();
        let ms: f64 = get_time.call((rquickjs::prelude::This(t),))?;
        return Ok(ms / 1000.0);
    }
    Err(lexe_utils::error::invalid_arg(
        ctx,
        "time",
        "Date or Time in seconds",
        Some(&t),
    ))
}

#[cfg(unix)]
pub(crate) fn file_timespec(secs: f64) -> std::io::Result<libc::timespec> {
    if secs.is_nan() {
        return Ok(libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_OMIT as _,
        });
    }
    let whole = secs.floor();
    if whole < libc::time_t::MIN as f64 || whole >= libc::time_t::MAX as f64 {
        return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
    }
    Ok(libc::timespec {
        tv_sec: whole as _,
        tv_nsec: ((secs - whole) * 1_000_000_000.0).min(999_999_999.0) as _,
    })
}

#[cfg(not(unix))]
fn filetime_from_secs(secs: f64) -> std::io::Result<std::time::SystemTime> {
    use std::time::{Duration, UNIX_EPOCH};
    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
    let offset = Duration::try_from_secs_f64(secs.abs()).map_err(|_| invalid())?;
    if secs < 0.0 {
        UNIX_EPOCH.checked_sub(offset)
    } else {
        UNIX_EPOCH.checked_add(offset)
    }
    .ok_or_else(invalid)
}

/// Set access and modification timestamps on an open raw Unix fd.
#[cfg(unix)]
pub(crate) fn set_file_times_raw_fd(
    raw: libc::c_int,
    atime_secs: f64,
    mtime_secs: f64,
) -> std::io::Result<()> {
    let times = [file_timespec(atime_secs)?, file_timespec(mtime_secs)?];
    let rc = unsafe { libc::futimens(raw, times.as_ptr()) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Set access and modification timestamps on an open descriptor.
pub(crate) fn set_file_times_fd(
    file: &std::fs::File,
    atime_secs: f64,
    mtime_secs: f64,
) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        set_file_times_raw_fd(file.as_raw_fd(), atime_secs, mtime_secs)
    }
    #[cfg(not(unix))]
    {
        let mut times = std::fs::FileTimes::new();
        if !atime_secs.is_nan() {
            times = times.set_accessed(filetime_from_secs(atime_secs)?);
        }
        if !mtime_secs.is_nan() {
            times = times.set_modified(filetime_from_secs(mtime_secs)?);
        }
        file.set_times(times)
    }
}

/// Collect an array of `ArrayBufferView` items (used by `readv`/`writev`).
pub(crate) fn collect_views<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<Vec<ArrayBufferView<'js>>> {
    let Some(array) = value.as_array() else {
        return Err(throw_invalid_arg_type(
            ctx,
            "The \"buffers\" argument must be an ArrayBufferView[]. Received an instance of Object",
        ));
    };
    // A sparse array can have an enormous length and an invalid first item.
    let mut views = Vec::with_capacity(array.len().min(64));
    for item in array.iter::<Value>() {
        let item = item?;
        let view = ArrayBufferView::from_js(ctx, item).ok().filter(ArrayBufferView::is_view).ok_or_else(|| {
            throw_invalid_arg_type(
                ctx,
                "The \"buffers\" argument must be an ArrayBufferView[]. Received an instance of Array",
            )
        })?;
        views.push(view);
    }
    // A later array getter can detach an earlier element. Check the entire
    // list after JS has run and before touching the first byte or cursor.
    if views.iter().any(|view| view.as_bytes().is_none()) {
        return Err(throw_invalid_arg_type(ctx, "Buffer is detached"));
    }
    Ok(views)
}

/// Borrow inherited standard streams via a short-lived duplicate. The original
/// descriptor stays with the process, and a pipe read never holds the FDS lock.
#[cfg(any(unix, windows))]
fn duplicate_stdio(fd: i32) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        let owned = match fd {
            0 => std::io::stdin().as_fd().try_clone_to_owned(),
            1 => std::io::stdout().as_fd().try_clone_to_owned(),
            2 => std::io::stderr().as_fd().try_clone_to_owned(),
            _ => unreachable!(),
        }?;
        Ok(owned.into())
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle;
        let owned = match fd {
            0 => std::io::stdin().as_handle().try_clone_to_owned(),
            1 => std::io::stdout().as_handle().try_clone_to_owned(),
            2 => std::io::stderr().as_handle().try_clone_to_owned(),
            _ => unreachable!(),
        }?;
        Ok(owned.into())
    }
}

/// Pin the file at submission. A concurrent close may remove its table entry,
/// but cannot redirect pending I/O to a reused fd. Never hold the global table
/// lock across a potentially blocking syscall (e.g. the other end of a FIFO).
#[derive(Clone)]
pub(crate) struct FdRef {
    fd: i32,
    entry: Option<Arc<FdEntry>>,
}

/// A path-based flush borrows a registered descriptor so that the public
/// fsync hook sees a real, usable fd. Release only our own registration even
/// if that hook closes the file and opens another one at the same number.
pub(crate) struct FlushFile<'js> {
    ctx: Ctx<'js>,
    handle: FdRef,
}

impl<'js> FlushFile<'js> {
    pub(crate) fn register(
        ctx: &Ctx<'js>,
        file: std::fs::File,
        path: PathBuf,
        crt: i32,
    ) -> Result<Self> {
        let fd = register_raw(ctx, file, path, crt)?;
        Ok(Self {
            ctx: ctx.clone(),
            handle: FdRef::new(fd, "fsync"),
        })
    }

    pub(crate) fn fd(&self) -> i32 {
        self.handle.fd
    }
}

impl Drop for FlushFile<'_> {
    fn drop(&mut self) {
        let fd = self.fd();
        let removed = {
            let mut fds = FDS.lock().unwrap_or_else(|e| e.into_inner());
            let Some(table) = fds.as_mut() else {
                return;
            };
            if !table
                .get(&fd)
                .zip(self.handle.entry.as_ref())
                .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
            {
                return;
            }
            table.remove(&fd)
        };
        if let Some(entry) = removed {
            release(fd, entry);
            track(&self.ctx, fd, false);
        }
    }
}

impl FdRef {
    pub(crate) fn is_current(&self) -> bool {
        FDS.lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|table| table.get(&self.fd))
            .zip(self.entry.as_ref())
            .is_some_and(|(a, b)| Arc::ptr_eq(a, b))
    }
    pub(crate) fn number(&self) -> i32 {
        self.fd
    }

    pub(crate) fn new(fd: i32, syscall: &str) -> Self {
        let entry = FDS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|table| table.get(&fd))
            .cloned();
        #[cfg(any(unix, windows))]
        if entry.is_none() && (0..=2).contains(&fd) && matches!(syscall, "fstat" | "read" | "write")
        {
            let entry = duplicate_stdio(fd).ok().map(|file| {
                Arc::new(FdEntry {
                    file,
                    path: PathBuf::new(),
                    owner: None,
                })
            });
            return Self { fd, entry };
        }
        Self { fd, entry }
    }

    pub(crate) fn with<T>(
        self,
        ctx: &Ctx<'_>,
        syscall: &str,
        f: impl FnOnce(&FdEntry) -> std::io::Result<T>,
    ) -> Result<T> {
        let entry = self
            .entry
            .filter(|_| !stdio_closed(ctx, self.fd))
            .ok_or_else(|| throw_ebadf(ctx, self.fd, syscall))?;
        f(&entry).map_err(|err| throw_fs_error(ctx, err, syscall, &entry.path.to_string_lossy()))
    }

    pub(crate) async fn blocking<T: Send + 'static>(
        self,
        ctx: &Ctx<'_>,
        syscall: &str,
        f: impl FnOnce(&std::fs::File) -> std::io::Result<T> + Send + 'static,
    ) -> Result<T> {
        let entry = self
            .entry
            .filter(|_| !stdio_closed(ctx, self.fd))
            .ok_or_else(|| throw_ebadf(ctx, self.fd, syscall))?;
        let owned = entry.clone();
        tokio::task::spawn_blocking(move || f(&owned.file))
            .await
            .unwrap_or_else(|err| Err(std::io::Error::other(err)))
            .map_err(|err| throw_fs_error(ctx, err, syscall, &entry.path.to_string_lossy()))
    }
}

pub(crate) fn with_fd<T>(
    ctx: &Ctx<'_>,
    fd: i32,
    syscall: &str,
    f: impl FnOnce(&FdEntry) -> std::io::Result<T>,
) -> Result<T> {
    FdRef::new(fd, syscall).with(ctx, syscall, f)
}

/// `fs.openSync(path[, flags[, mode]])` → descriptor number.
pub fn open_sync<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    flags: Opt<Value<'js>>,
    mode: Opt<Value<'js>>,
) -> Result<i32> {
    let _event = crate::trace::sync("fs.sync.open");
    let path = crate::realpath::file_path(&ctx, path)?;
    let (options, _crt) = crate::open::build_std_open_options(&ctx, &path, flags, mode)?;

    let file = options
        .open(&path)
        .map_err(|err| throw_fs_error(&ctx, err, "open", &path.to_string_lossy()))?;

    register_raw(&ctx, file, path, _crt)
}

pub(crate) fn register_raw(
    ctx: &Ctx<'_>,
    file: std::fs::File,
    path: PathBuf,
    _crt: i32,
) -> Result<i32> {
    #[cfg(unix)]
    let fd = std::os::fd::AsRawFd::as_raw_fd(&file);
    #[cfg(windows)]
    let (fd, file) = {
        use std::os::windows::io::{AsRawHandle, IntoRawHandle};
        let shared = file
            .try_clone()
            .map_err(|err| throw_fs_error(ctx, err, "open", &path.to_string_lossy()))?;
        let raw = unsafe { libc::open_osfhandle(file.as_raw_handle() as isize, _crt) };
        if raw < 0 {
            return Err(throw_fs_error(
                ctx,
                std::io::Error::other("_open_osfhandle failed"),
                "open",
                &path.to_string_lossy(),
            ));
        }
        let _ = file.into_raw_handle();
        (raw, shared)
    };
    #[cfg(not(any(unix, windows)))]
    let fd = 0;
    let entry = FdEntry {
        file,
        path,
        owner: Some(thread::current().id()),
    };
    FDS.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(fd, Arc::new(entry));
    track(ctx, fd, true);
    Ok(fd)
}

fn release(_fd: i32, entry: Arc<FdEntry>) {
    #[cfg(windows)]
    if entry.owner.is_some() {
        // The CRT owns the original HANDLE on Windows. The table owns its clone.
        unsafe {
            libc::close(_fd);
        }
    }
    drop(entry);
}

// Inherited streams belong to the host. Account for their closure per
// isolate without allowing unrelated I/O to reuse descriptor 0, 1 or 2.
#[derive(rquickjs::JsLifetime)]
struct ClosedStdio(std::cell::Cell<u8>);

fn stdio_closed(ctx: &Ctx<'_>, fd: i32) -> bool {
    (0..=2).contains(&fd)
        && ctx
            .userdata::<ClosedStdio>()
            .is_some_and(|m| m.0.get() & (1 << fd) != 0)
}

/// `fs.closeSync(fd)`.
pub fn close_sync(ctx: Ctx<'_>, fd: Value<'_>) -> Result<()> {
    let _event = crate::trace::sync("fs.sync.close");
    close_fd(ctx, fd)
}

pub(crate) fn close_callback(ctx: Ctx<'_>, fd: Value<'_>) -> Result<()> {
    let _event = crate::trace::request("close");
    close_fd(ctx, fd)
}

fn close_fd(ctx: Ctx<'_>, fd: Value<'_>) -> Result<()> {
    let fd = crate::validate::fd(&ctx, &fd)?;
    let removed = FDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|table| table.remove(&fd));
    if let Some(entry) = removed {
        let unmanaged = entry.owner.is_some();
        release(fd, entry);
        if unmanaged {
            track(&ctx, fd, false);
        }
        Ok(())
    } else if cfg!(unix) && (0..=2).contains(&fd) && !stdio_closed(&ctx, fd) {
        if ctx.userdata::<ClosedStdio>().is_none() {
            ctx.store_userdata(ClosedStdio(std::cell::Cell::new(0)))
                .map_err(|_| Exception::throw_message(&ctx, "Cannot close standard descriptor"))?;
        }
        let mask = ctx.userdata::<ClosedStdio>().unwrap();
        mask.0.set(mask.0.get() | (1 << fd));
        Ok(())
    } else {
        Err(throw_ebadf(&ctx, fd, "close"))
    }
}

/// `fs.writeSync(fd, string[, position[, encoding]])` /
/// `fs.writeSync(fd, buffer[, offset[, length[, position]]])` /
/// `fs.writeSync(fd, buffer, options)`. Returns bytes written.
pub fn write_sync<'js>(
    ctx: Ctx<'js>,
    fd: Value<'js>,
    data: Opt<Value<'js>>,
    arg2: Opt<Value<'js>>,
    arg3: Opt<Value<'js>>,
    position: Opt<Value<'js>>,
) -> Result<i64> {
    let _event = crate::trace::sync("fs.sync.write");
    let fd = crate::validate::fd(&ctx, &fd)?;
    let data = data.0.unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    let (bytes, pos) = prepare_fd_write(&ctx, &data, arg2.0, arg3.0, position.0)?;
    with_fd(&ctx, fd, "write", |entry| {
        write_at(&entry.file, &bytes, pos)
    })
    .map(|n| n as i64)
}

pub(crate) fn prepare_fd_write<'js>(
    ctx: &Ctx<'js>,
    data: &Value<'js>,
    offset: Option<Value<'js>>,
    length: Option<Value<'js>>,
    position: Option<Value<'js>>,
) -> Result<(Vec<u8>, Option<i64>)> {
    if let Some(s) = data.as_string() {
        let pos = parse_position_lenient(offset.as_ref());
        let encoding = length
            .as_ref()
            .and_then(Value::as_string)
            .map(|s| s.to_string())
            .transpose()?;
        let bytes = encode_string_bytes(ctx, s, encoding.as_deref())?;
        return Ok((bytes, pos));
    }
    let view = write_view(ctx, data)?;
    prepare_view_write(ctx, &view, offset, length, position)
}

pub(crate) fn write_view<'js>(ctx: &Ctx<'js>, data: &Value<'js>) -> Result<ArrayBufferView<'js>> {
    // ArrayBufferView::from_js also accepts bare backing stores. fs.write
    // accepts only a view, never an ArrayBuffer or an array-like object.
    let invalid = || {
        throw_invalid_arg_type(
            ctx,
            "The \"buffer\" argument must be of type string or an instance of Buffer, TypedArray, or DataView",
        )
    };
    ArrayBufferView::from_js(ctx, data.clone())
        .ok()
        .filter(ArrayBufferView::is_view)
        .ok_or_else(invalid)
}

/// Validate the original JS numbers before any integer conversion, allocation
/// or I/O. The source byte offset and the file position have different rules.
pub(crate) fn prepare_view_write<'js>(
    ctx: &Ctx<'js>,
    view: &ArrayBufferView<'js>,
    offset: Option<Value<'js>>,
    length: Option<Value<'js>>,
    position: Option<Value<'js>>,
) -> Result<(Vec<u8>, Option<i64>)> {
    let (offset, length, position) = match offset {
        Some(v) if v.is_null() => (None, None, None),
        Some(v) if v.is_object() && !v.is_function() => {
            let opts = v.as_object().unwrap();
            (
                opts.get("offset")?,
                opts.get("length")?,
                opts.get("position")?,
            )
        },
        _ => (offset, length, position),
    };
    let range_error = |key: &str, limit: &str, n: f64| {
        let received = match n {
            f64::INFINITY => "Infinity".into(),
            f64::NEG_INFINITY => "-Infinity".into(),
            _ => n.to_string(),
        };
        throw_out_of_range(
            ctx,
            &format!(
                "The value of \"{key}\" is out of range. It must be {limit}. Received {received}"
            ),
        )
    };
    let offset = match offset {
        Some(v) if !v.is_undefined() && !v.is_null() => v.as_number().ok_or_else(|| {
            throw_invalid_arg_type(ctx, "The \"offset\" argument must be of type number")
        })?,
        _ => 0.0,
    };
    if offset.fract() != 0.0 {
        return Err(range_error("offset", "an integer", offset));
    }
    if !(0.0..=MAX_SAFE_INTEGER).contains(&offset) {
        return Err(range_error("offset", ">= 0 && <= 9007199254740991", offset));
    }
    // Option getters can detach or resize a view. Take its range only after
    // reading all properties, and copy only the selected bytes for async I/O.
    let bytes = view
        .as_bytes()
        .ok_or_else(|| throw_invalid_arg_type(ctx, "Buffer is detached"))?;
    if offset > bytes.len() as f64 {
        return Err(range_error(
            "offset",
            &format!("<= {}", bytes.len()),
            offset,
        ));
    }
    let offset = offset as usize;
    let remaining = bytes.len() - offset;
    let length = length
        .and_then(|v| v.as_number())
        .unwrap_or(remaining as f64);
    if length > remaining as f64 {
        return Err(range_error("length", &format!("<= {remaining}"), length));
    }
    if length < 0.0 {
        return Err(range_error("length", ">= 0", length));
    }
    if length.fract() != 0.0 {
        return Err(range_error("length", "an integer", length));
    }
    if length > i32::MAX as f64 {
        return Err(range_error("length", ">= 0 && <= 2147483647", length));
    }
    let pos = parse_position_lenient(position.as_ref());
    Ok((bytes[offset..offset + length as usize].to_vec(), pos))
}

fn encode_string_bytes(
    ctx: &Ctx<'_>,
    text: &rquickjs::String<'_>,
    encoding: Option<&str>,
) -> Result<Vec<u8>> {
    use lexe_encoding::NodeEncoding;
    // The fd overload validates hex length before writing. Buffer.from
    // and writeFile instead truncate an unmatched final nibble.
    let label = encoding.unwrap_or("utf8");
    let enc = NodeEncoding::parse(label).unwrap_or(NodeEncoding::Utf8);
    if enc == NodeEncoding::Utf8 {
        return lexe_buffer::encode_string(text, None);
    }
    let units = lexe_buffer::string_units(text)?;
    if enc == NodeEncoding::Hex && units.len() % 2 != 0 {
        return Err(throw_invalid_arg_value(
            ctx,
            &format!(
                "The argument 'encoding' is invalid for data of length {}. Received '{label}'",
                units.len()
            ),
        ));
    }
    Ok(enc.encode_units(&units))
}

/// `fs.readSync(fd, buffer[, offset[, length[, position]]])` /
/// `fs.readSync(fd, buffer[, options])`. Returns bytes read, `0` at EOF.
pub fn read_sync<'js>(
    ctx: Ctx<'js>,
    fd: Value<'js>,
    buffer: Value<'js>,
    args: rquickjs::function::Rest<Value<'js>>,
) -> Result<i64> {
    let _event = crate::trace::sync("fs.sync.read");
    let fd = crate::validate::fd(&ctx, &fd)?;
    let mut request = prepare_read(&ctx, ReadApi::Sync, Some(&buffer), &args.0)?;
    if request.length == 0 {
        return Ok(0);
    }
    let dst = read_target(&ctx, &mut request.buffer, request.offset, request.length)?;
    with_fd(&ctx, fd, "read", |entry| {
        read_at(&entry.file, dst, request.position)
    })
    .map(|read| read as i64)
}

pub(crate) fn validate_read_buffer(
    ctx: &Ctx<'_>,
    buffer: &ArrayBufferView<'_>,
    length: usize,
) -> Result<()> {
    if !buffer.is_view() {
        return Err(throw_invalid_arg_type(
            ctx,
            "The \"buffer\" argument must be an instance of Buffer, TypedArray, or DataView",
        ));
    }
    if length != 0 && buffer.is_empty() {
        let name = buffer.class_name()?;
        let received = if name == "Buffer" {
            "<Buffer >".to_owned()
        } else {
            format!("{name}(0) []")
        };
        return Err(throw_invalid_arg_value(
            ctx,
            &format!("The argument 'buffer' is empty and cannot be written. Received {received}"),
        ));
    }
    Ok(())
}

// Recheck the live view after option getters or asynchronous I/O. Only
// access its backing memory on the JS thread while the runtime is locked.
pub(crate) fn read_target<'a>(
    ctx: &Ctx<'_>,
    buffer: &'a mut ArrayBufferView<'_>,
    offset: usize,
    length: usize,
) -> Result<&'a mut [u8]> {
    validate_read_buffer(ctx, buffer, length)?;
    let dst = buffer
        .as_bytes_mut()
        .ok_or_else(|| throw_invalid_arg_type(ctx, "Buffer is detached"))?;
    let available = dst.len().saturating_sub(offset);
    dst.get_mut(offset..)
        .and_then(|tail| tail.get_mut(..length))
        .ok_or_else(|| {
            throw_out_of_range(
                ctx,
                &format!(
                    "The value of \"length\" is out of range. It must be <= {available}. Received {length}",
                ),
            )
        })
}

/// `fs.fstatSync(fd[, options])`.
pub fn fstat_sync<'js>(
    ctx: Ctx<'js>,
    fd: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let _event = crate::trace::sync("fs.sync.fstat");
    let fd = crate::validate::fd(&ctx, &fd)?;
    let opts = parse_stat_options(options.0);
    let metadata = with_fd(&ctx, fd, "fstat", |entry| entry.file.metadata())?;
    metadata_to_stats(&ctx, metadata, opts.bigint)
}

/// `fs.fchmodSync(fd, mode)`.
pub fn fchmod_sync(ctx: Ctx<'_>, fd: Value<'_>, mode: Value<'_>) -> Result<()> {
    let _event = crate::trace::sync("fs.sync.fchmod");
    let fd = crate::validate::fd(&ctx, &fd)?;
    let mode = crate::validate::mode(&ctx, &mode)?;
    fchmod(&ctx, fd, mode)
}

pub(crate) fn ensure_fd_metadata(ctx: &Ctx<'_>, api: &str) -> Result<()> {
    if lexe_utils::permissions::is_enabled() {
        let message = format!("{api} API is disabled when Permission Model is enabled.");
        return Err(lexe_utils::error::with_code(
            ctx,
            rquickjs::Exception::throw_message(ctx, &message),
            "ERR_ACCESS_DENIED",
        ));
    }
    Ok(())
}

pub(crate) fn fchmod(ctx: &Ctx<'_>, fd: i32, mode: u32) -> Result<()> {
    ensure_fd_metadata(ctx, "fchmod")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        with_fd(ctx, fd, "fchmod", |entry| {
            entry
                .file
                .set_permissions(std::fs::Permissions::from_mode(mode))
        })
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        with_fd(ctx, fd, "fchmod", |_entry| Ok(()))
    }
}

/// `fs.fchownSync(fd, uid, gid)`.
pub fn fchown_sync<'js>(
    ctx: Ctx<'js>,
    fd: Value<'js>,
    uid: Opt<Value<'js>>,
    gid: Opt<Value<'js>>,
) -> Result<()> {
    let _event = crate::trace::sync("fs.sync.fchown");
    let uid = uid.0.unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    let gid = gid.0.unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    let (uid, gid) = crate::validate::owner(&ctx, &uid, &gid)?;
    let fd = crate::validate::fd(&ctx, &fd)?;
    fchown(ctx, fd, uid, gid)
}

pub(crate) fn fchown(ctx: Ctx<'_>, fd: i32, uid: u32, gid: u32) -> Result<()> {
    ensure_fd_metadata(&ctx, "fchown")?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        with_fd(&ctx, fd, "fchown", |entry| {
            let rc = unsafe { libc::fchown(entry.file.as_raw_fd(), uid, gid) };
            if rc != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (uid, gid);
        with_fd(&ctx, fd, "fchown", |_entry| {
            Err(std::io::Error::from_raw_os_error(38))
        })
    }
}

/// `fs.fdatasyncSync(fd)`.
pub fn fdatasync_sync(ctx: Ctx<'_>, fd: Value<'_>) -> Result<()> {
    let _event = crate::trace::sync("fs.sync.fdatasync");
    let fd = crate::validate::fd(&ctx, &fd)?;
    with_fd(&ctx, fd, "fdatasync", |entry| entry.file.sync_data())
}

/// `fs.fsyncSync(fd)`.
pub fn fsync_sync(ctx: Ctx<'_>, fd: Value<'_>) -> Result<()> {
    let _event = crate::trace::sync("fs.sync.fsync");
    let fd = crate::validate::fd(&ctx, &fd)?;
    with_fd(&ctx, fd, "fsync", |entry| entry.file.sync_all())
}

/// `fs.ftruncateSync(fd[, len])`.
pub fn ftruncate_sync<'js>(ctx: Ctx<'js>, fd: Value<'js>, len: Opt<Value<'js>>) -> Result<()> {
    let _event = crate::trace::sync("fs.sync.ftruncate");
    let fd = crate::validate::fd(&ctx, &fd)?;
    let target_len = crate::validate::length(&ctx, len.0.as_ref())?;
    with_fd(&ctx, fd, "ftruncate", |entry| {
        entry.file.set_len(target_len)
    })
}

/// `fs.futimesSync(fd, atime, mtime)`.
pub fn futimes_sync<'js>(
    ctx: Ctx<'js>,
    fd: Value<'js>,
    atime: Value<'js>,
    mtime: Value<'js>,
) -> Result<()> {
    let _event = crate::trace::sync("fs.sync.futimes");
    let fd = crate::validate::fd(&ctx, &fd)?;
    let atime_secs = utimes_value_to_secs(&ctx, atime)?;
    let mtime_secs = utimes_value_to_secs(&ctx, mtime)?;
    with_fd(&ctx, fd, "futime", |entry| {
        set_file_times_fd(&entry.file, atime_secs, mtime_secs)
    })
}

/// `fs.readvSync(fd, buffers[, position])`.
pub fn readv_sync<'js>(
    ctx: Ctx<'js>,
    fd: Value<'js>,
    buffers: Opt<Value<'js>>,
    position: Opt<Value<'js>>,
) -> Result<usize> {
    let _event = crate::trace::sync("fs.sync.readv");
    let fd = crate::validate::fd(&ctx, &fd)?;
    let buffers = buffers
        .0
        .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    let views = collect_views(&ctx, &buffers)?;
    readv_views(&ctx, fd, views, parse_position_lenient(position.0.as_ref()))
}

pub(crate) fn readv_views(
    ctx: &Ctx<'_>,
    fd: i32,
    views: Vec<ArrayBufferView<'_>>,
    pos: Option<i64>,
) -> Result<usize> {
    if views.is_empty() {
        return Err(throw_einval(ctx, "read"));
    }
    let lengths: Vec<_> = views.iter().map(ArrayBufferView::len).collect();
    let chunks = with_fd(ctx, fd, "read", |entry| {
        read_chunks(&entry.file, &lengths, pos)
    })?;
    fill_views(ctx, views, chunks)
}

/// Use owned buffers for asynchronous operations and overlapping JS views.
/// A pipe may have exactly enough data for the first view. A second read
/// would wait for another write instead of returning the available bytes.
pub(crate) fn read_chunks(
    mut file: &std::fs::File,
    lengths: &[usize],
    position: Option<i64>,
) -> std::io::Result<Vec<Vec<u8>>> {
    if lengths.len() > 1 && position.is_none() {
        let mut chunks: Vec<_> = lengths.iter().map(|&n| vec![0u8; n]).collect();
        let mut dst: Vec<_> = chunks
            .iter_mut()
            .map(|b| std::io::IoSliceMut::new(b))
            .collect();
        let mut remaining = file.read_vectored(&mut dst)?;
        for chunk in &mut chunks {
            chunk.truncate(remaining);
            remaining -= chunk.len();
        }
        return Ok(chunks);
    }
    let mut chunks = Vec::with_capacity(lengths.len());
    let mut total = 0i64;
    for &len in lengths {
        let mut bytes = vec![0; len];
        let pos = position.map(|p| p.saturating_add(total));
        let read = read_at(file, &mut bytes, pos)?;
        bytes.truncate(read);
        chunks.push(bytes);
        total += read as i64;
        if read < len {
            break;
        }
    }
    Ok(chunks)
}

pub(crate) fn fill_views(
    ctx: &Ctx<'_>,
    views: Vec<ArrayBufferView<'_>>,
    chunks: Vec<Vec<u8>>,
) -> Result<usize> {
    let mut total = 0;
    for (mut view, bytes) in views.into_iter().zip(chunks) {
        let dst = read_target(ctx, &mut view, 0, bytes.len())?;
        dst.copy_from_slice(&bytes);
        total += bytes.len();
    }
    Ok(total)
}

/// `fs.writevSync(fd, buffers[, position])`.
pub fn writev_sync<'js>(
    ctx: Ctx<'js>,
    fd: Value<'js>,
    buffers: Opt<Value<'js>>,
    position: Opt<Value<'js>>,
) -> Result<usize> {
    let _event = crate::trace::sync("fs.sync.writev");
    let fd = crate::validate::fd(&ctx, &fd)?;
    let buffers = buffers
        .0
        .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    let pos = parse_position_lenient(position.0.as_ref());
    writev_fd(&ctx, fd, &buffers, pos)
}

pub(crate) fn writev_fd<'js>(
    ctx: &Ctx<'js>,
    fd: i32,
    buffers: &Value<'js>,
    pos: Option<i64>,
) -> Result<usize> {
    let views = collect_views(ctx, buffers)?;
    writev_views(ctx, fd, &views, pos)
}

pub(crate) fn writev_views<'js>(
    ctx: &Ctx<'js>,
    fd: i32,
    views: &[ArrayBufferView<'js>],
    pos: Option<i64>,
) -> Result<usize> {
    if views.is_empty() {
        return Ok(0);
    }
    let slices = views
        .iter()
        .map(|view| {
            view.as_bytes()
                .ok_or_else(|| throw_invalid_arg_type(ctx, "Buffer is detached"))
        })
        .collect::<Result<Vec<_>>>()?;
    with_fd(ctx, fd, "write", |entry| {
        write_chunks(&entry.file, slices, pos)
    })
}

pub(crate) fn write_chunks<'a>(
    mut file: &std::fs::File,
    chunks: impl IntoIterator<Item = &'a [u8]>,
    position: Option<i64>,
) -> std::io::Result<usize> {
    if position.is_none() {
        let src: Vec<_> = chunks.into_iter().map(std::io::IoSlice::new).collect();
        return file.write_vectored(&src);
    }
    let mut total = 0;
    for bytes in chunks {
        let pos = position
            .map(|base| {
                base.checked_add(total as i64)
                    .ok_or(std::io::ErrorKind::InvalidInput)
            })
            .transpose()?;
        let written = write_at(file, bytes, pos)?;
        total += written;
        if written < bytes.len() {
            break;
        }
    }
    Ok(total)
}

/// Use the platform's positional write. In particular, pwrite on an
/// O_APPEND descriptor honors the offset on Darwin and appends on Linux.
pub(crate) fn write_at(
    mut file: &std::fs::File,
    bytes: &[u8],
    position: Option<i64>,
) -> std::io::Result<usize> {
    let Some(pos) = position else {
        return file.write(bytes);
    };
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::write_at(file, bytes, pos as u64)
    }
    #[cfg(not(unix))]
    {
        let current = file.stream_position()?;
        file.seek(SeekFrom::Start(pos as u64))?;
        let result = file.write(bytes);
        file.seek(SeekFrom::Start(current))?;
        result
    }
}

/// Read into `chunk` at `position`, or at the shared offset when `None`.
pub(crate) fn read_at(
    mut file: &std::fs::File,
    chunk: &mut [u8],
    position: Option<i64>,
) -> std::io::Result<usize> {
    let Some(pos) = position else {
        return file.read(chunk);
    };
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::read_at(file, chunk, pos as u64)
    }
    #[cfg(not(unix))]
    {
        let current = file.stream_position()?;
        file.seek(SeekFrom::Start(pos as u64))?;
        let result = file.read(chunk);
        file.seek(SeekFrom::Start(current))?;
        result
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[tokio::test]
    async fn sync_open_uses_crt_descriptors_and_shares_the_read_offset() {
        let path = lexe_test::given_file("crt-sync").await;
        let runtime = rquickjs::Runtime::new().unwrap();
        let context = rquickjs::Context::full(&runtime).unwrap();
        context.with(|ctx| {
            let fd = open_sync(
                ctx.clone(),
                rquickjs::IntoJs::into_js(path.to_string_lossy().as_ref(), &ctx).unwrap(),
                Opt(None),
                Opt(None),
            )
            .unwrap();
            let mut prefix = [0u8; 3];
            assert_eq!(unsafe { libc::read(fd, prefix.as_mut_ptr().cast(), 3) }, 3);
            assert_eq!(&prefix, b"crt");
            let mut suffix = [0u8; 5];
            assert_eq!(
                with_fd(&ctx, fd, "read", |entry| (&entry.file).read(&mut suffix)).unwrap(),
                5
            );
            assert_eq!(&suffix, b"-sync");
            close_sync(ctx.clone(), rquickjs::Value::new_int(ctx, fd)).unwrap();
            assert!(!is_open(fd));
        });
        std::fs::remove_file(path).unwrap();
    }
}
