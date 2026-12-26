// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//
// Process-wide SharedArrayBuffer backing store for QuickJS worker isolates.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use rquickjs::qjs::{self, JSSharedArrayBufferFunctions};
use rquickjs::{ArrayBuffer, Ctx, Error, Exception, Function, Result, Value};

use crate::clone_wire::{register_native_codec, NativeCloneCodec};

type SabPtr = *mut std::ffi::c_void;

struct Block {
    ptr: usize,
    len: usize,
    refs: usize,
    _owner: Box<dyn Send>,
}

#[derive(Default)]
struct Registry {
    next_id: u64,
    blocks: HashMap<u64, Block>,
    by_ptr: HashMap<usize, u64>,
}

static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();

fn registry() -> &'static Mutex<Registry> {
    REGISTRY.get_or_init(Default::default)
}

fn registry_ptr() -> SabPtr {
    std::ptr::from_ref(registry()).cast_mut().cast()
}

// A growing Wasm memory can have multiple fixed-length wrappers pointing
// at the same base. Keep the allocation alive until the last wrapper and
// every pending structured clone has released its own reference.
fn register(ptr: usize, len: usize, owner: Box<dyn Send>) {
    let mut registry = registry().lock().unwrap();
    if let Some(&id) = registry.by_ptr.get(&ptr) {
        let block = registry.blocks.get_mut(&id).unwrap();
        block.refs += 1;
        block.len = block.len.max(len);
    } else {
        registry.next_id += 1;
        let id = registry.next_id;
        registry.by_ptr.insert(ptr, id);
        registry.blocks.insert(
            id,
            Block {
                ptr,
                len,
                refs: 1,
                _owner: owner,
            },
        );
    }
}

unsafe extern "C" fn sab_alloc(_opaque: SabPtr, size: u64) -> SabPtr {
    let len = size as usize;
    let mut data = vec![0u8; len.max(1)];
    let ptr = data.as_mut_ptr() as SabPtr;
    register(ptr as usize, len, Box::new(data));
    ptr
}

unsafe extern "C" fn sab_free(_opaque: SabPtr, ptr: SabPtr) {
    let ptr = ptr as usize;
    let mut registry = registry().lock().unwrap();
    if let Some(&id) = registry.by_ptr.get(&ptr) {
        let block = registry.blocks.get_mut(&id).unwrap();
        block.refs -= 1;
        if block.refs == 0 {
            registry.by_ptr.remove(&ptr);
            let block = registry.blocks.remove(&id);
            drop(registry);
            drop(block);
        }
    }
}

unsafe extern "C" fn sab_dup(_opaque: SabPtr, ptr: SabPtr) {
    let mut registry = registry().lock().unwrap();
    if let Some(&id) = registry.by_ptr.get(&(ptr as usize)) {
        registry.blocks.get_mut(&id).unwrap().refs += 1;
    }
}

/// Expose shared native storage as a fixed-length SharedArrayBuffer.
///
/// # Safety
/// The region must support concurrent shared-memory access and remain valid
/// at the same address for the lifetime of the owner, even across growth.
/// Repeated registrations of one pointer must keep the same allocation
/// alive, including any additional bytes made accessible by growth.
pub unsafe fn shared_buffer_from_owner<'js>(
    ctx: &Ctx<'js>,
    ptr: *mut u8,
    len: usize,
    owner: impl Send + 'static,
) -> Result<Value<'js>> {
    let ptr = if len == 0 {
        sab_alloc(registry_ptr(), 1) as usize
    } else {
        if ptr.is_null() {
            return Err(Exception::throw_type(ctx, "Invalid shared memory"));
        }
        register(ptr as usize, len, Box::new(owner));
        ptr as usize
    };
    WireSabHandle { ptr, len }.rebuild(ctx)
}

/// Install process-wide SAB hooks on a QuickJS runtime (call once per `JSRuntime`).
///
/// # Safety
/// The runtime must be live and exclusively held, before any shared buffers
/// have been created on it.
pub unsafe fn install_on_runtime(rt: *mut qjs::JSRuntime) {
    let funcs = JSSharedArrayBufferFunctions {
        sab_alloc: Some(sab_alloc),
        sab_free: Some(sab_free),
        sab_dup: Some(sab_dup),
        sab_opaque: registry_ptr(),
    };
    qjs::JS_SetSharedArrayBufferFunctions(rt, &funcs);
    // The payload must keep the backing store alive between sender teardown
    // and delivery. A numeric block id alone does not own a reference.
    register_native_codec(NativeCloneCodec {
        name: "SharedArrayBuffer",
        transfer_only: false,
        try_extract: |ctx, value, _| {
            if !unsafe { qjs::JS_IsSharedArrayBuffer(value.as_raw()) } {
                return Ok(None);
            }
            let raw = ArrayBuffer::from_value(value.clone())
                .and_then(|ab| ab.as_raw())
                .ok_or_else(|| Exception::throw_type(ctx, "Invalid SharedArrayBuffer"))?;
            let mut handle = id_for_data_ptr(raw.ptr.as_ptr())
                .and_then(WireSabHandle::new)
                .ok_or_else(|| Exception::throw_type(ctx, "Unregistered SharedArrayBuffer"))?;
            // QuickJS allocates at least one byte even for an empty SAB.
            handle.len = raw.len;
            Ok(Some(Arc::new(handle)))
        },
        try_rebuild: |ctx, handle| {
            handle
                .downcast_ref::<WireSabHandle>()
                .map(|handle| handle.rebuild(ctx))
                .transpose()
        },
    });
}

/// Lookup stable id for a SAB data pointer (for structured-clone wire).
pub fn id_for_data_ptr(ptr: *const u8) -> Option<u64> {
    registry()
        .lock()
        .unwrap()
        .by_ptr
        .get(&(ptr as usize))
        .copied()
}

pub fn block_len(id: u64) -> Option<usize> {
    registry().lock().unwrap().blocks.get(&id).map(|b| b.len)
}

pub(crate) struct WireSabHandle {
    ptr: usize,
    len: usize,
}

impl WireSabHandle {
    fn new(id: u64) -> Option<Self> {
        let mut registry = registry().lock().unwrap();
        let block = registry.blocks.get_mut(&id)?;
        block.refs += 1;
        Some(Self {
            ptr: block.ptr,
            len: block.len,
        })
    }

    fn rebuild<'js>(&self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        // Do not lend a pointer to an isolate without our ownership hooks.
        let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        if unsafe { qjs::JS_GetSharedArrayBufferOpaque(rt) } != registry_ptr() {
            return Err(Exception::throw_type(
                ctx,
                "Shared memory hooks are not installed",
            ));
        }
        // JS_NewArrayBuffer calls sab_dup for a shared backing pointer and
        // sab_free when the JS wrapper dies. A separate free callback is
        // ignored by QuickJS when the shared hooks are installed.
        let raw = unsafe {
            qjs::JS_NewArrayBuffer(
                ctx.as_raw().as_ptr(),
                self.ptr as *mut u8,
                self.len as _,
                None,
                std::ptr::null_mut(),
                true,
            )
        };
        let value = unsafe { Value::from_raw(ctx.clone(), raw) };
        if value.is_exception() {
            return Err(Error::Exception);
        }
        Ok(value)
    }
}

impl Drop for WireSabHandle {
    fn drop(&mut self) {
        unsafe { sab_free(std::ptr::null_mut(), self.ptr as SabPtr) }
    }
}

/// Rebuild a shared buffer from a legacy in-process block id.
pub fn new_shared_array_buffer_value<'js>(ctx: &Ctx<'js>, id: u64) -> Result<Value<'js>> {
    WireSabHandle::new(id)
        .ok_or_else(|| Exception::throw_type(ctx, "Invalid SharedArrayBuffer reference"))?
        .rebuild(ctx)
}

pub(crate) fn is_valid_typed_array_name(name: &str) -> bool {
    matches!(
        name,
        "Int8Array"
            | "Uint8Array"
            | "Uint8ClampedArray"
            | "Int16Array"
            | "Uint16Array"
            | "Int32Array"
            | "Uint32Array"
            | "BigInt64Array"
            | "BigUint64Array"
            | "Float16Array"
            | "Float32Array"
            | "Float64Array"
    )
}

/// Reconstruct a typed array view on shared memory in another isolate.
pub fn new_shared_typed_array_value<'js>(
    ctx: &Ctx<'js>,
    id: u64,
    byte_offset: u32,
    byte_length: u32,
    view_name: &str,
) -> Result<Value<'js>> {
    if !is_valid_typed_array_name(view_name) {
        return Err(Exception::throw_type(ctx, "Invalid typed array on wire"));
    }
    let buffer = new_shared_array_buffer_value(ctx, id)?;
    let mk: Function = ctx.eval(format!(
        "(function (b,o,l) {{ return new {view_name}(b,o,l); }})"
    ))?;
    mk.call((buffer, byte_offset, byte_length))
}
