//! Linux exposes the original argv byte range through /proc/<pid>/cmdline.
//! PR_SET_NAME only updates the much shorter per-thread comm name.
//!
//! Only the glibc CLI has the init-array argc/argv ABI. Embedded users and
//! other targets keep their own argument storage.
use std::sync::Mutex;

static TITLE: Mutex<()> = Mutex::new(());

#[used]
#[link_section = ".init_array"]
static SAVE_ARGV: unsafe extern "C" fn(
    libc::c_int,
    *mut *mut libc::c_char,
    *mut *mut libc::c_char,
) = save_argv;

unsafe extern "C" fn save_argv(
    argc: libc::c_int,
    argv: *mut *mut libc::c_char,
    _env: *mut *mut libc::c_char,
) {
    if argc <= 0 || argv.is_null() {
        return;
    }
    // glibc supplies the mutable process argument vector before main and
    // before any application threads exist. Only reuse contiguous argument
    // bytes. Never overwrite envp or depend on the layout after argv.
    let args = unsafe { std::slice::from_raw_parts_mut(argv, argc as usize) };
    let base = args[0];
    if base.is_null() {
        return;
    }
    let mut len = 0;
    for &arg in args.iter() {
        if arg != base.wrapping_add(len) {
            return;
        }
        len += unsafe { libc::strlen(arg) } + 1;
    }
    // Rust's std::env::args reads the pointers on each call. Keep the
    // original strings available for the lifetime of this process.
    let saved = unsafe { libc::malloc(len) }.cast::<libc::c_char>();
    if saved.is_null() {
        return;
    }
    unsafe { std::ptr::copy_nonoverlapping(base, saved, len) };
    for arg in args.iter_mut() {
        *arg = saved.wrapping_add(*arg as usize - base as usize);
    }
    // glibc may still retain pointers to argv[0], so avoid creating a
    // mutable Rust slice over this range until the title is actually set.
    let _ = TITLE_RANGE.set((base as usize, len));
}

static TITLE_RANGE: std::sync::OnceLock<(usize, usize)> = std::sync::OnceLock::new();

pub fn set(text: &str) {
    let Some(&(addr, len)) = TITLE_RANGE.get() else {
        return;
    };
    let _guard = TITLE.lock().unwrap();
    let mut n = text.len().min(len - 1);
    while !text.is_char_boundary(n) {
        n -= 1;
    }
    // Only this code writes the captured range after startup.
    unsafe {
        let base = addr as *mut u8;
        std::ptr::copy_nonoverlapping(text.as_ptr(), base, n);
        std::ptr::write_bytes(base.add(n), 0, len - n);
    }
}
