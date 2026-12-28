#[cfg(target_os = "macos")]
pub const PLATFORM: &str = "darwin";
#[cfg(target_os = "windows")]
pub const PLATFORM: &str = "win32";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub const PLATFORM: &str = std::env::consts::OS;

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
pub const ARCH: &str = "x64";
#[cfg(target_arch = "aarch64")]
pub const ARCH: &str = "arm64";
#[cfg(not(any(target_arch = "x86_64", target_arch = "x86", target_arch = "aarch64")))]
pub const ARCH: &str = std::env::consts::ARCH;

/// Report heap and backing stores separately, without changing the engine's
/// serialized-bytecode counters. QuickJS includes every backing store in
/// memory_used_size but only allocator-owned ones in malloc_size.
pub fn heap_usage(ctx: &rquickjs::Ctx<'_>) -> (rquickjs::qjs::JSMemoryUsage, i64) {
    unsafe { runtime_heap_usage(rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr())) }
}

/// # Safety
/// The runtime must be live, on its owning thread, outside a GC traversal.
pub(crate) unsafe fn runtime_heap_usage(
    rt: *mut rquickjs::qjs::JSRuntime,
) -> (rquickjs::qjs::JSMemoryUsage, i64) {
    use std::{collections::HashSet, ffi::c_void};

    #[derive(Default)]
    struct Buffers {
        reported: i64,
        managed: i64,
        live: i64,
        shared: HashSet<*const u8>,
    }
    unsafe extern "C" fn count(
        opaque: *mut c_void,
        data: *const u8,
        length: i64,
        shared: bool,
        managed: bool,
    ) {
        // The visitor is called synchronously while `buffers` is borrowed below.
        let buffers = unsafe { &mut *opaque.cast::<Buffers>() };
        buffers.reported += length;
        // Several cloned SAB wrappers can point at a single allocation.
        if !shared || buffers.shared.insert(data) {
            buffers.live += length;
            if managed {
                buffers.managed += length;
            }
        }
    }

    let mut buffers = Buffers::default();
    let mut usage = unsafe {
        let mut usage = std::mem::zeroed();
        rquickjs::qjs::JS_ComputeMemoryUsageWithBuffers(
            rt,
            &mut usage,
            Some(count),
            std::ptr::addr_of_mut!(buffers).cast(),
        );
        usage
    };
    usage.memory_used_size = usage.memory_used_size.saturating_sub(buffers.reported);
    usage.malloc_size = usage.malloc_size.saturating_sub(buffers.managed);
    (usage, buffers.live)
}

#[cfg(windows)]
pub fn working_set_bytes() -> Option<usize> {
    use windows_sys::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    unsafe {
        let mut info: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        let size = std::mem::size_of_val(&info) as u32;
        info.cb = size;
        (GetProcessMemoryInfo(GetCurrentProcess(), &mut info, size) != 0)
            .then_some(info.WorkingSetSize)
    }
}
