// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//
// Process-wide SharedArrayBuffer backing store for QuickJS worker isolates.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rquickjs::qjs::{self, JSSharedArrayBufferFunctions};
use rquickjs::{ArrayBuffer, Ctx, Error, Exception, Function, Result, Value};

use crate::clone_wire::{register_native_codec, NativeCloneCodec};

type SabPtr = *mut std::ffi::c_void;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct Block {
    data: Vec<u8>,
    refs: AtomicUsize,
}

static BLOCKS: OnceLock<Mutex<HashMap<u64, Block>>> = OnceLock::new();
static PTR_INDEX: OnceLock<Mutex<HashMap<usize, u64>>> = OnceLock::new();

fn blocks() -> &'static Mutex<HashMap<u64, Block>> {
    BLOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn ptr_index() -> &'static Mutex<HashMap<usize, u64>> {
    PTR_INDEX.get_or_init(|| Mutex::new(HashMap::new()))
}

unsafe extern "C" fn sab_alloc(_opaque: *mut std::ffi::c_void, size: u64) -> SabPtr {
    let len = size as usize;
    let mut data = vec![0; len];
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let ptr = data.as_mut_ptr() as SabPtr;
    let key = ptr as usize;
    blocks().lock().unwrap().insert(
        id,
        Block {
            data,
            refs: AtomicUsize::new(1),
        },
    );
    ptr_index().lock().unwrap().insert(key, id);
    ptr
}

unsafe extern "C" fn sab_free(_opaque: *mut std::ffi::c_void, ptr: SabPtr) {
    if ptr.is_null() {
        return;
    }
    let key = ptr as usize;
    let mut index = ptr_index().lock().unwrap();
    if let Some(&id) = index.get(&key) {
        let mut blocks = blocks().lock().unwrap();
        if let Some(block) = blocks.get(&id) {
            if block.refs.fetch_sub(1, Ordering::Relaxed) == 1 {
                index.remove(&key);
                blocks.remove(&id);
            }
        }
    }
}

unsafe extern "C" fn sab_dup(_opaque: *mut std::ffi::c_void, ptr: SabPtr) {
    if ptr.is_null() {
        return;
    }
    let key = ptr as usize;
    if let Some(id) = ptr_index().lock().unwrap().get(&key) {
        if let Some(block) = blocks().lock().unwrap().get(id) {
            block.refs.fetch_add(1, Ordering::Relaxed);
        }
    }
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
        sab_opaque: std::ptr::null_mut(),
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
    ptr_index().lock().unwrap().get(&(ptr as usize)).copied()
}

/// Dup backing block and return data pointer for decode into another isolate.
pub fn dup_block(id: u64) -> Option<*mut u8> {
    let blocks = blocks().lock().unwrap();
    let block = blocks.get(&id)?;
    block.refs.fetch_add(1, Ordering::Relaxed);
    Some(block.data.as_ptr() as *mut u8)
}

pub fn block_len(id: u64) -> Option<usize> {
    blocks().lock().unwrap().get(&id).map(|b| b.data.len())
}

pub(crate) struct WireSabHandle {
    ptr: usize,
    len: usize,
}

impl WireSabHandle {
    fn new(id: u64) -> Option<Self> {
        let len = block_len(id)?;
        let ptr = dup_block(id)?;
        Some(Self {
            ptr: ptr as usize,
            len,
        })
    }

    fn rebuild<'js>(&self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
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
