// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//
// Structured-clone wire encoding for cross-isolate worker IPC (binary, not JSON).

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use rquickjs::{
    atom::PredefinedAtom,
    function::{Opt, This},
    qjs::JS_VALUE_GET_PTR,
    Array, ArrayBuffer, Ctx, Exception, Function, IntoJs, Null, Object, Result, Type, Undefined,
    Value,
};

use crate::clone::structured_clone;
use crate::primordials::{BasePrimordials, Primordial};
use crate::shared_array_buffer;

pub const MAGIC: &[u8; 4] = b"RSC1";

#[derive(Clone, Debug)]
enum WireNode {
    Ref(u32),
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    BigInt(String),
    Array(Vec<u32>),
    Object(Vec<(String, u32)>),
    Date(f64),
    RegExp {
        source: String,
        flags: String,
    },
    Error(String),
    ArrayBufferCopy(Vec<u8>),
    ArrayBufferView {
        bytes: Vec<u8>,
        view_name: String,
    },
    SharedArrayBuffer {
        id: u64,
    },
    SharedView {
        id: u64,
        byte_offset: u32,
        byte_length: u32,
        view_name: String,
    },
    Map(Vec<(u32, u32)>),
    Set(Vec<u32>),
    SharedHandle(u32),
}

#[derive(Clone, Copy)]
pub struct NativeCloneCodec {
    pub name: &'static str,
    /// When true, `structuredClone` rejects this type unless it is in `transfer`.
    pub transfer_only: bool,
    pub try_extract:
        for<'js> fn(&Ctx<'js>, &Value<'js>, bool) -> Result<Option<Arc<dyn Any + Send + Sync>>>,
    pub try_rebuild:
        for<'js> fn(&Ctx<'js>, &Arc<dyn Any + Send + Sync>) -> Result<Option<Value<'js>>>,
}

#[derive(Clone, Copy)]
pub struct NativeTransferCodec {
    pub name: &'static str,
    pub try_transfer: for<'js> fn(&Ctx<'js>, &Value<'js>) -> Result<Option<Value<'js>>>,
}

static NATIVE_CLONE_CODECS: OnceLock<Mutex<Vec<NativeCloneCodec>>> = OnceLock::new();
static NATIVE_TRANSFER_CODECS: OnceLock<Mutex<Vec<NativeTransferCodec>>> = OnceLock::new();

pub fn register_native_codec(codec: NativeCloneCodec) {
    let lock = NATIVE_CLONE_CODECS.get_or_init(|| Mutex::new(Vec::new()));
    let mut codecs = lock.lock().unwrap();
    if !codecs.iter().any(|c| c.name == codec.name) {
        codecs.push(codec);
    }
}

pub fn register_native_transfer_codec(codec: NativeTransferCodec) {
    let lock = NATIVE_TRANSFER_CODECS.get_or_init(|| Mutex::new(Vec::new()));
    let mut codecs = lock.lock().unwrap();
    if !codecs.iter().any(|c| c.name == codec.name) {
        codecs.push(codec);
    }
}

fn clone_codecs_snapshot() -> Vec<NativeCloneCodec> {
    NATIVE_CLONE_CODECS
        .get()
        .map(|lock| lock.lock().unwrap().clone())
        .unwrap_or_default()
}

pub(crate) fn throw_data_clone_error<'js>(ctx: &Ctx<'js>, msg: &str) -> rquickjs::Error {
    if let Ok(dom_ctor) = ctx
        .globals()
        .get::<_, rquickjs::function::Constructor>("DOMException")
    {
        if let Ok(obj) = dom_ctor.construct::<_, Object<'js>>((msg, "DataCloneError")) {
            return ctx.throw(obj.into_value());
        }
    }
    Exception::throw_type(ctx, msg)
}

pub(crate) fn try_clone_native<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<Option<Value<'js>>> {
    for codec in clone_codecs_snapshot() {
        if let Some(handle) = (codec.try_extract)(ctx, value, false)? {
            if codec.transfer_only {
                return Err(throw_data_clone_error(
                    ctx,
                    &format!("{} could not be cloned.", codec.name),
                ));
            }
            if let Some(rebuilt) = (codec.try_rebuild)(ctx, &handle)? {
                return Ok(Some(rebuilt));
            }
        }
    }
    Ok(None)
}

pub(crate) fn try_transfer_native<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<Option<Value<'js>>> {
    let codecs = NATIVE_TRANSFER_CODECS
        .get()
        .map(|lock| lock.lock().unwrap().clone())
        .unwrap_or_default();
    for codec in codecs {
        if let Some(transferred) = (codec.try_transfer)(ctx, value)? {
            return Ok(Some(transferred));
        }
    }
    Ok(None)
}

#[derive(Debug, Default, Clone)]
pub struct CloneWirePayload {
    pub body: Vec<u8>,
    pub transfers: Vec<Vec<u8>>,
    pub handles: Vec<Arc<dyn Any + Send + Sync>>,
}

impl CloneWirePayload {
    pub fn from_wire(body: Vec<u8>, transfers: Vec<Vec<u8>>) -> Self {
        Self {
            body,
            transfers,
            handles: Vec::new(),
        }
    }
}

pub fn serialize<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
    transfer: Opt<Object<'js>>,
) -> Result<CloneWirePayload> {
    let cloned = structured_clone(ctx, value, transfer)?;
    let nodes: RefCell<Vec<WireNode>> = RefCell::new(Vec::new());
    let mut memo: HashMap<usize, u32> = HashMap::new();
    let mut transfers = Vec::new();
    let mut handles = Vec::new();
    let root = encode_index(
        ctx,
        &cloned,
        &nodes,
        &mut memo,
        &mut transfers,
        &mut handles,
    )?;
    let nodes = nodes.into_inner();
    let mut body = Vec::new();
    body.extend_from_slice(MAGIC);
    write_u32(&mut body, root);
    write_u32(&mut body, nodes.len() as u32);
    for node in &nodes {
        write_node(&mut body, node);
    }
    Ok(CloneWirePayload {
        body,
        transfers,
        handles,
    })
}

pub fn deserialize<'js>(ctx: &Ctx<'js>, payload: &CloneWirePayload) -> Result<Value<'js>> {
    if payload.body.len() < 4 || &payload.body[0..4] != MAGIC {
        return Err(Exception::throw_type(
            ctx,
            "Invalid structured-clone wire payload",
        ));
    }
    let mut pos = 4;
    let root = read_u32(&payload.body, &mut pos)?;
    let count = read_u32(&payload.body, &mut pos)? as usize;
    let mut nodes = Vec::with_capacity(count);
    for _ in 0..count {
        nodes.push(read_node(&payload.body, &mut pos)?);
    }
    decode_index(ctx, &nodes, &payload.transfers, &payload.handles, root)
}

fn object_ptr(value: &Value<'_>) -> Option<usize> {
    if !matches!(value.type_of(), Type::Object | Type::Array) {
        return None;
    }
    Some(unsafe { JS_VALUE_GET_PTR(value.as_raw()) as usize })
}

fn encode_index<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    nodes: &RefCell<Vec<WireNode>>,
    memo: &mut HashMap<usize, u32>,
    transfers: &mut Vec<Vec<u8>>,
    handles: &mut Vec<Arc<dyn Any + Send + Sync>>,
) -> Result<u32> {
    if let Some(ptr) = object_ptr(value) {
        if let Some(id) = memo.get(&ptr) {
            return Ok(*id);
        }
        let idx = nodes.borrow().len() as u32;
        memo.insert(ptr, idx);
        nodes.borrow_mut().push(WireNode::Null); // placeholder for cycles
        let node = encode_node_inner(ctx, value, nodes, memo, transfers, handles)?;
        nodes.borrow_mut()[idx as usize] = node;
        return Ok(idx);
    }
    let idx = nodes.borrow().len() as u32;
    nodes.borrow_mut().push(encode_node_inner(
        ctx, value, nodes, memo, transfers, handles,
    )?);
    Ok(idx)
}

fn encode_node_inner<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    nodes: &RefCell<Vec<WireNode>>,
    memo: &mut HashMap<usize, u32>,
    transfers: &mut Vec<Vec<u8>>,
    handles: &mut Vec<Arc<dyn Any + Send + Sync>>,
) -> Result<WireNode> {
    let primordials = BasePrimordials::get(ctx)?;
    match value.type_of() {
        Type::Undefined => Ok(WireNode::Undefined),
        Type::Null => Ok(WireNode::Null),
        Type::Bool => Ok(WireNode::Bool(value.as_bool().unwrap_or(false))),
        Type::Int | Type::Float => Ok(WireNode::Number(value.as_number().unwrap_or(f64::NAN))),
        Type::String => Ok(WireNode::String(value.as_string().unwrap().to_string()?)),
        Type::BigInt => {
            let s = ctx
                .globals()
                .get::<_, Function>("String")?
                .call::<_, String>((value.clone(),))?;
            Ok(WireNode::BigInt(s))
        },
        Type::Array => {
            let array = unsafe { value.as_array().unwrap_unchecked() };
            let mut items = Vec::with_capacity(array.len());
            for i in 0..array.len() {
                let child = array.get(i)?;
                let id = encode_index(ctx, &child, nodes, memo, transfers, handles)?;
                items.push(id);
            }
            Ok(WireNode::Array(items))
        },
        Type::Object => {
            let object = unsafe { value.as_object().unwrap_unchecked() };
            if object.is_instance_of(&primordials.constructor_date) {
                let get_time: Function = object.get("getTime")?;
                let time: f64 = get_time.call::<_, f64>((This(object.clone()),))?;
                return Ok(WireNode::Date(time));
            }
            if object.is_instance_of(&primordials.constructor_regexp) {
                return Ok(WireNode::RegExp {
                    source: object.get("source")?,
                    flags: object.get("flags")?,
                });
            }
            for codec in clone_codecs_snapshot() {
                if let Some(handle) = (codec.try_extract)(ctx, value, true)? {
                    let id = handles.len() as u32;
                    handles.push(handle);
                    return Ok(WireNode::SharedHandle(id));
                }
            }
            if object.is_instance_of(&primordials.constructor_error) {
                let message: String = object
                    .get(PredefinedAtom::Message)
                    .unwrap_or_else(|_| String::new());
                return Ok(WireNode::Error(message));
            }
            if let Some(ab) = ArrayBuffer::from_value(value.clone()) {
                if is_shared_array_buffer(ctx, &ab)? {
                    let id = sab_id_from_array_buffer(ctx, &ab)?;
                    return Ok(WireNode::SharedArrayBuffer { id });
                }
                let slice: Function = ab.get("slice")?;
                let sliced: Value = slice.call::<_, Value>((This(ab.clone()),))?;
                let bytes_obj = sliced
                    .as_object()
                    .ok_or_else(|| Exception::throw_type(ctx, "Invalid ArrayBuffer"))?;
                let bytes_obj = ArrayBuffer::from_object(bytes_obj.clone())
                    .ok_or_else(|| Exception::throw_type(ctx, "Invalid ArrayBuffer"))?;
                let bytes = read_array_buffer_bytes(ctx, &bytes_obj)?;
                transfers.push(bytes.clone());
                return Ok(WireNode::ArrayBufferCopy(bytes));
            }
            if object.is_instance_of(&primordials.constructor_map) {
                let entries: Array = primordials.function_array_from.call((object.clone(),))?;
                let mut pairs = Vec::new();
                for entry in entries.iter::<Array>() {
                    let entry = entry?;
                    let k = encode_index(ctx, &entry.get(0)?, nodes, memo, transfers, handles)?;
                    let v = encode_index(ctx, &entry.get(1)?, nodes, memo, transfers, handles)?;
                    pairs.push((k, v));
                }
                return Ok(WireNode::Map(pairs));
            }
            if object.is_instance_of(&primordials.constructor_set) {
                let entries: Array = primordials.function_array_from.call((object.clone(),))?;
                let mut items = Vec::new();
                for item in entries.iter::<Value>() {
                    items.push(encode_index(ctx, &item?, nodes, memo, transfers, handles)?);
                }
                return Ok(WireNode::Set(items));
            }
            if primordials
                .function_array_buffer_is_view
                .call::<_, bool>((value.clone(),))?
            {
                let bytes: Object = object.get("buffer")?;
                let ab = ArrayBuffer::from_object(bytes)
                    .ok_or_else(|| Exception::throw_type(ctx, "Invalid typed array"))?;
                if is_shared_array_buffer(ctx, &ab)? {
                    let id = sab_id_from_array_buffer(ctx, &ab)?;
                    let byte_offset: u32 = object.get("byteOffset")?;
                    let byte_length: u32 = object.get("byteLength")?;
                    let ctor: Object = object.get(PredefinedAtom::Constructor)?;
                    let view_name: String = ctor.get(PredefinedAtom::Name)?;
                    return Ok(WireNode::SharedView {
                        id,
                        byte_offset,
                        byte_length,
                        view_name,
                    });
                }
                let ab_bytes = read_array_buffer_bytes(ctx, &ab)?;
                let byte_offset = object.get::<_, u32>("byteOffset").unwrap_or(0) as usize;
                let byte_length = object
                    .get::<_, u32>("byteLength")
                    .unwrap_or(ab_bytes.len() as u32) as usize;
                let end = byte_offset.saturating_add(byte_length).min(ab_bytes.len());
                let slice = ab_bytes.get(byte_offset..end).unwrap_or(&[]).to_vec();
                let view_name = object
                    .get::<_, Object>(PredefinedAtom::Constructor)
                    .and_then(|c| c.get::<_, String>(PredefinedAtom::Name))
                    .unwrap_or_else(|_| String::from("Uint8Array"));
                transfers.push(slice.clone());
                return Ok(WireNode::ArrayBufferView {
                    bytes: slice,
                    view_name,
                });
            }
            let keys: Vec<String> = object.keys().collect::<Result<_>>()?;
            let mut props = Vec::with_capacity(keys.len());
            for key in keys {
                let v: Value = object.get(&key)?;
                props.push((key, encode_index(ctx, &v, nodes, memo, transfers, handles)?));
            }
            Ok(WireNode::Object(props))
        },
        Type::Function | Type::Constructor | Type::Proxy => Err(throw_data_clone_error(
            ctx,
            "The object could not be cloned.",
        )),
        _ => Ok(WireNode::Undefined),
    }
}

fn decode_index<'js>(
    ctx: &Ctx<'js>,
    nodes: &[WireNode],
    transfers: &[Vec<u8>],
    handles: &[Arc<dyn Any + Send + Sync>],
    idx: u32,
) -> Result<Value<'js>> {
    let mut cache: Vec<Option<Value<'js>>> = vec![None; nodes.len()];
    decode_at(ctx, nodes, transfers, handles, idx as usize, &mut cache)
}

fn decode_at<'js>(
    ctx: &Ctx<'js>,
    nodes: &[WireNode],
    transfers: &[Vec<u8>],
    handles: &[Arc<dyn Any + Send + Sync>],
    idx: usize,
    cache: &mut [Option<Value<'js>>],
) -> Result<Value<'js>> {
    if let Some(v) = &cache[idx] {
        return Ok(v.clone());
    }
    let value = match &nodes[idx] {
        WireNode::Ref(id) => return decode_at(ctx, nodes, transfers, handles, *id as usize, cache),
        WireNode::Undefined => Undefined.into_value(ctx.clone()),
        WireNode::Null => Null.into_value(ctx.clone()),
        WireNode::Bool(b) => b.into_js(ctx)?,
        WireNode::Number(n) => n.into_js(ctx)?,
        WireNode::String(s) => s.clone().into_js(ctx)?,
        WireNode::BigInt(s) => {
            let s = s.replace('\\', "\\\\").replace('\'', "\\'");
            let code = format!("BigInt('{s}')");
            ctx.eval(code)?
        },
        WireNode::Date(time) => {
            let primordials = BasePrimordials::get(ctx)?;
            let obj: Object = primordials.constructor_date.construct((*time,))?;
            obj.into_js(ctx)?
        },
        WireNode::RegExp { source, flags } => {
            let primordials = BasePrimordials::get(ctx)?;
            let obj: Object = primordials
                .constructor_regexp
                .construct((source.clone(), flags.clone()))?;
            obj.into_js(ctx)?
        },
        WireNode::Error(message) => {
            let primordials = BasePrimordials::get(ctx)?;
            let obj: Object = primordials
                .constructor_error
                .construct((message.clone(),))?;
            obj.into_js(ctx)?
        },
        WireNode::ArrayBufferCopy(bytes) => {
            ArrayBuffer::new_copy(ctx.clone(), bytes)?.into_js(ctx)?
        },
        WireNode::ArrayBufferView { bytes, view_name } => {
            let ab = ArrayBuffer::new_copy(ctx.clone(), bytes)?;
            if view_name == "Buffer" {
                if let Ok(buf_fn) = ctx.globals().get::<_, Object>("Buffer") {
                    if let Ok(from_fn) = buf_fn.get::<_, Function>("from") {
                        return Ok(from_fn.call::<_, Value>((ab,))?);
                    }
                }
            }
            if let Ok(ctor) = ctx
                .globals()
                .get::<_, rquickjs::function::Constructor>(view_name.as_str())
            {
                let obj: Object = ctor.construct((ab,))?;
                obj.into_js(ctx)?
            } else {
                ab.into_js(ctx)?
            }
        },
        WireNode::SharedArrayBuffer { id } => {
            shared_array_buffer::new_shared_array_buffer_value(ctx, *id)?
        },
        WireNode::SharedView {
            id,
            byte_offset,
            byte_length,
            view_name,
        } => shared_array_buffer::new_shared_typed_array_value(
            ctx,
            *id,
            *byte_offset,
            *byte_length,
            view_name,
        )?,
        WireNode::Array(indices) => {
            let array = Array::new(ctx.clone())?;
            cache[idx] = Some(array.clone().into_js(ctx)?);
            for (i, child) in indices.iter().enumerate() {
                let v = decode_at(ctx, nodes, transfers, handles, *child as usize, cache)?;
                array.set(i, v)?;
            }
            array.into_js(ctx)?
        },
        WireNode::Object(props) => {
            let object = Object::new(ctx.clone())?;
            cache[idx] = Some(object.clone().into_js(ctx)?);
            for (key, child) in props {
                let v = decode_at(ctx, nodes, transfers, handles, *child as usize, cache)?;
                object.set(key.clone(), v)?;
            }
            object.into_js(ctx)?
        },
        WireNode::Map(pairs) => {
            let primordials = BasePrimordials::get(ctx)?;
            let entries = Array::new(ctx.clone())?;
            for (k, v) in pairs {
                let pair = Array::new(ctx.clone())?;
                pair.set(
                    0,
                    decode_at(ctx, nodes, transfers, handles, *k as usize, cache)?,
                )?;
                pair.set(
                    1,
                    decode_at(ctx, nodes, transfers, handles, *v as usize, cache)?,
                )?;
                entries.set(entries.len(), pair)?;
            }
            let obj: Object = primordials.constructor_map.construct((entries,))?;
            obj.into_js(ctx)?
        },
        WireNode::Set(items) => {
            let primordials = BasePrimordials::get(ctx)?;
            let entries = Array::new(ctx.clone())?;
            for child in items {
                entries.set(
                    entries.len(),
                    decode_at(ctx, nodes, transfers, handles, *child as usize, cache)?,
                )?;
            }
            let obj: Object = primordials.constructor_set.construct((entries,))?;
            obj.into_js(ctx)?
        },
        WireNode::SharedHandle(handle_idx) => {
            let handle = handles.get(*handle_idx as usize).ok_or_else(|| {
                Exception::throw_type(ctx, "Missing shared handle in structured-clone payload")
            })?;
            let mut rebuilt_val = None;
            for codec in clone_codecs_snapshot() {
                if let Some(val) = (codec.try_rebuild)(ctx, handle)? {
                    rebuilt_val = Some(val);
                    break;
                }
            }
            rebuilt_val.ok_or_else(|| {
                Exception::throw_type(ctx, "Native structured clone codec unavailable")
            })?
        },
    };
    if cache[idx].is_none() {
        cache[idx] = Some(value.clone());
    }
    Ok(value)
}

fn read_array_buffer_bytes<'js>(_ctx: &Ctx<'js>, ab: &ArrayBuffer<'js>) -> Result<Vec<u8>> {
    Ok(unsafe { ab.as_bytes() }.map(|s| s.to_vec()).unwrap_or_default())
}

fn sab_id_from_array_buffer<'js>(ctx: &Ctx<'js>, ab: &ArrayBuffer<'js>) -> Result<u64> {
    let ptr = array_buffer_data_ptr(ctx, ab)?;
    shared_array_buffer::id_for_data_ptr(ptr as *const u8).ok_or_else(|| {
        Exception::throw_type(
            ctx,
            "SharedArrayBuffer is not registered for cross-thread clone",
        )
    })
}

fn array_buffer_data_ptr<'js>(ctx: &Ctx<'js>, ab: &ArrayBuffer<'js>) -> Result<*mut u8> {
    unsafe {
        let mut len = 0u64;
        let ptr = rquickjs::qjs::JS_GetArrayBuffer(
            ctx.as_raw().as_ptr(),
            &mut len,
            ab.as_value().as_raw(),
        );
        if ptr.is_null() {
            return Err(Exception::throw_type(ctx, "Invalid ArrayBuffer"));
        }
        Ok(ptr)
    }
}

fn is_shared_array_buffer<'js>(_ctx: &Ctx<'js>, ab: &ArrayBuffer<'js>) -> Result<bool> {
    let ctor: Object = ab.get(PredefinedAtom::Constructor)?;
    let name: String = ctor.get(PredefinedAtom::Name)?;
    Ok(name == "SharedArrayBuffer")
}

fn write_node(out: &mut Vec<u8>, node: &WireNode) {
    match node {
        WireNode::Ref(id) => {
            out.push(1);
            write_u32(out, *id);
        },
        WireNode::Undefined => out.push(2),
        WireNode::Null => out.push(3),
        WireNode::Bool(b) => {
            out.push(4);
            out.push(u8::from(*b));
        },
        WireNode::Number(n) => {
            out.push(5);
            write_f64(out, *n);
        },
        WireNode::String(s) => {
            out.push(6);
            write_bytes(out, s.as_bytes());
        },
        WireNode::BigInt(s) => {
            out.push(7);
            write_bytes(out, s.as_bytes());
        },
        WireNode::Array(items) => {
            out.push(8);
            write_u32(out, items.len() as u32);
            for id in items {
                write_u32(out, *id);
            }
        },
        WireNode::Object(props) => {
            out.push(9);
            write_u32(out, props.len() as u32);
            for (k, id) in props {
                write_bytes(out, k.as_bytes());
                write_u32(out, *id);
            }
        },
        WireNode::Date(t) => {
            out.push(10);
            write_f64(out, *t);
        },
        WireNode::RegExp { source, flags } => {
            out.push(11);
            write_bytes(out, source.as_bytes());
            write_bytes(out, flags.as_bytes());
        },
        WireNode::Error(msg) => {
            out.push(12);
            write_bytes(out, msg.as_bytes());
        },
        WireNode::ArrayBufferCopy(bytes) => {
            out.push(13);
            write_bytes(out, bytes);
        },
        WireNode::Map(pairs) => {
            out.push(14);
            write_u32(out, pairs.len() as u32);
            for (k, v) in pairs {
                write_u32(out, *k);
                write_u32(out, *v);
            }
        },
        WireNode::Set(items) => {
            out.push(15);
            write_u32(out, items.len() as u32);
            for id in items {
                write_u32(out, *id);
            }
        },
        WireNode::SharedArrayBuffer { id } => {
            out.push(16);
            write_u64(out, *id);
        },
        WireNode::SharedView {
            id,
            byte_offset,
            byte_length,
            view_name,
        } => {
            out.push(17);
            write_u64(out, *id);
            write_u32(out, *byte_offset);
            write_u32(out, *byte_length);
            write_bytes(out, view_name.as_bytes());
        },
        WireNode::SharedHandle(id) => {
            out.push(18);
            write_u32(out, *id);
        },
        WireNode::ArrayBufferView { bytes, view_name } => {
            out.push(19);
            write_bytes(out, bytes);
            write_bytes(out, view_name.as_bytes());
        },
    }
}

fn read_node(data: &[u8], pos: &mut usize) -> Result<WireNode> {
    let tag = read_u8(data, pos)?;
    Ok(match tag {
        1 => WireNode::Ref(read_u32(data, pos)?),
        2 => WireNode::Undefined,
        3 => WireNode::Null,
        4 => WireNode::Bool(read_u8(data, pos)? != 0),
        5 => WireNode::Number(read_f64(data, pos)?),
        6 => WireNode::String(read_string(data, pos)?),
        7 => WireNode::BigInt(read_string(data, pos)?),
        8 => {
            let n = read_u32(data, pos)? as usize;
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                items.push(read_u32(data, pos)?);
            }
            WireNode::Array(items)
        },
        9 => {
            let n = read_u32(data, pos)? as usize;
            let mut props = Vec::with_capacity(n);
            for _ in 0..n {
                props.push((read_string(data, pos)?, read_u32(data, pos)?));
            }
            WireNode::Object(props)
        },
        10 => WireNode::Date(read_f64(data, pos)?),
        11 => WireNode::RegExp {
            source: read_string(data, pos)?,
            flags: read_string(data, pos)?,
        },
        12 => WireNode::Error(read_string(data, pos)?),
        13 => WireNode::ArrayBufferCopy(read_vec(data, pos)?),
        14 => {
            let n = read_u32(data, pos)? as usize;
            let mut pairs = Vec::with_capacity(n);
            for _ in 0..n {
                pairs.push((read_u32(data, pos)?, read_u32(data, pos)?));
            }
            WireNode::Map(pairs)
        },
        15 => {
            let n = read_u32(data, pos)? as usize;
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                items.push(read_u32(data, pos)?);
            }
            WireNode::Set(items)
        },
        16 => WireNode::SharedArrayBuffer {
            id: read_u64(data, pos)?,
        },
        17 => WireNode::SharedView {
            id: read_u64(data, pos)?,
            byte_offset: read_u32(data, pos)?,
            byte_length: read_u32(data, pos)?,
            view_name: read_string(data, pos)?,
        },
        18 => WireNode::SharedHandle(read_u32(data, pos)?),
        19 => WireNode::ArrayBufferView {
            bytes: read_vec(data, pos)?,
            view_name: read_string(data, pos)?,
        },
        _ => {
            return Err(rquickjs::Error::new_from_js_message(
                "clone_wire",
                "decode",
                "Unknown wire node tag",
            ))
        },
    })
}

fn read_string(data: &[u8], pos: &mut usize) -> Result<String> {
    let bytes = read_vec(data, pos)?;
    String::from_utf8(bytes)
        .map_err(|_| rquickjs::Error::new_from_js_message("clone_wire", "decode", "Invalid UTF-8"))
}

fn write_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn write_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn write_f64(out: &mut Vec<u8>, v: f64) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn write_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    write_u32(out, bytes.len() as u32);
    out.extend_from_slice(bytes);
}

fn read_u8(data: &[u8], pos: &mut usize) -> Result<u8> {
    if *pos >= data.len() {
        return Err(rquickjs::Error::new_from_js_message(
            "clone_wire",
            "decode",
            "Unexpected end of wire",
        ));
    }
    let b = data[*pos];
    *pos += 1;
    Ok(b)
}

fn read_u32(data: &[u8], pos: &mut usize) -> Result<u32> {
    if *pos + 4 > data.len() {
        return Err(rquickjs::Error::new_from_js_message(
            "clone_wire",
            "decode",
            "Unexpected end of wire",
        ));
    }
    let v = u32::from_be_bytes(data[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(v)
}

fn read_u64(data: &[u8], pos: &mut usize) -> Result<u64> {
    if *pos + 8 > data.len() {
        return Err(rquickjs::Error::new_from_js_message(
            "clone_wire",
            "decode",
            "Unexpected end of wire",
        ));
    }
    let v = u64::from_be_bytes(data[*pos..*pos + 8].try_into().unwrap());
    *pos += 8;
    Ok(v)
}

fn read_f64(data: &[u8], pos: &mut usize) -> Result<f64> {
    if *pos + 8 > data.len() {
        return Err(rquickjs::Error::new_from_js_message(
            "clone_wire",
            "decode",
            "Unexpected end of wire",
        ));
    }
    let v = f64::from_be_bytes(data[*pos..*pos + 8].try_into().unwrap());
    *pos += 8;
    Ok(v)
}

fn read_vec(data: &[u8], pos: &mut usize) -> Result<Vec<u8>> {
    let len = read_u32(data, pos)? as usize;
    if *pos + len > data.len() {
        return Err(rquickjs::Error::new_from_js_message(
            "clone_wire",
            "decode",
            "Unexpected end of wire",
        ));
    }
    let slice = data[*pos..*pos + len].to_vec();
    *pos += len;
    Ok(slice)
}

#[cfg(test)]
mod tests {
    use lexe_test::test_sync_with;
    use rquickjs::{function::Opt, Ctx, Function, Object, Value};

    use crate::primordials::{BasePrimordials, Primordial};

    use super::{deserialize, serialize};
    use crate::shared_array_buffer;

    fn install_sab<'js>(ctx: &Ctx<'js>) {
        unsafe {
            let rt = rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
            shared_array_buffer::install_on_runtime(rt);
        }
    }

    #[tokio::test]
    async fn roundtrip_shared_array_buffer() {
        test_sync_with(|ctx| {
            install_sab(&ctx);
            BasePrimordials::init(&ctx)?;
            let sab: Value = ctx.eval("new SharedArrayBuffer(4)")?;
            let wire = serialize(&ctx, sab.clone(), Opt(None))?;
            let back = deserialize(&ctx, &wire)?;
            let check: Function =
                ctx.eval("(a,b) => { new Uint8Array(a)[0] = 7; return new Uint8Array(b)[0]; }")?;
            let shared: i32 = check.call((sab, back))?;
            assert_eq!(shared, 7);
            Ok(())
        })
        .await;
    }

    #[tokio::test]
    async fn roundtrip_object() {
        test_sync_with(|ctx| {
            BasePrimordials::init(&ctx)?;
            let value: Object = ctx.eval(
                r#"
({ n: 1, nested: { a: "b" }, arr: [1,2,3] })
"#,
            )?;
            let wire = serialize(&ctx, value.into_value(), Opt(None))?;
            let back = deserialize(&ctx, &wire)?;
            let _: Value = back;
            Ok(())
        })
        .await;
    }
}
