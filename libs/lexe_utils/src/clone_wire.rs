// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//
// Structured-clone wire encoding for cross-isolate worker IPC (binary, not JSON).

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use rquickjs::{
    atom::PredefinedAtom,
    function::{Opt, This},
    object::Property,
    qjs::JS_VALUE_GET_PTR,
    Array, ArrayBuffer, Ctx, Exception, Function, IntoJs, Null, Object, Result, Type, Undefined,
    Value,
};

use crate::clone::{clone_graph, ErrorData};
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
    Boxed(u32),
    Array(Vec<u32>),
    SparseArray(u32, Vec<(String, u32)>),
    Object(Vec<(String, u32)>),
    Date(f64),
    RegExp {
        source: String,
        flags: String,
    },
    Error(String), // Legacy message-only tag 12.
    ErrorWithDetails(ErrorData, Option<u32>),
    ArrayBufferCopy(Vec<u8>),
    // Older payloads store only the visible bytes (tag 19).
    ArrayBufferView {
        bytes: Vec<u8>,
        view_name: String,
    },
    // New views reference the buffer node, preserving aliases, offsets and
    // the length in elements (bytes for DataView).
    BufferView {
        buffer: u32,
        offset: u32,
        length: u32,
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

pub type TransferCommit = for<'js> fn(&Ctx<'js>, &Value<'js>, &Value<'js>) -> Result<()>;

pub(crate) struct PendingTransfer<'js> {
    pub commit: TransferCommit,
    pub source: Value<'js>,
    pub target: Value<'js>,
}

#[derive(Clone, Copy)]
pub struct NativeTransferCodec {
    pub name: &'static str,
    /// The last argument distinguishes wire delivery (errors on receipt) from local cloning.
    pub try_transfer: for<'js> fn(&Ctx<'js>, &Value<'js>, bool) -> Result<Option<Value<'js>>>,
    /// Resource owners can return an empty destination from try_transfer and
    /// move ownership only after the rest of the graph was cloned successfully.
    pub commit: Option<TransferCommit>,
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

pub fn throw_data_clone_error<'js>(ctx: &Ctx<'js>, msg: &str) -> rquickjs::Error {
    match crate::error::new_dom_exception(ctx, msg, "DataCloneError") {
        Ok(error) => ctx.throw(error),
        Err(error) => error,
    }
}

pub(crate) fn native_transfer_type<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<Option<&'static str>> {
    for codec in clone_codecs_snapshot() {
        if codec.transfer_only && (codec.try_extract)(ctx, value, false)?.is_some() {
            return Ok(Some(codec.name));
        }
    }
    Ok(None)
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
                    "Object that needs transfer was found in message but not listed in transferList",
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
    for_wire: bool,
    pending: &mut Vec<PendingTransfer<'js>>,
) -> Result<Option<Value<'js>>> {
    let codecs = NATIVE_TRANSFER_CODECS
        .get()
        .map(|lock| lock.lock().unwrap().clone())
        .unwrap_or_default();
    for codec in codecs {
        if let Some(transferred) = (codec.try_transfer)(ctx, value, for_wire)? {
            if let Some(commit) = codec.commit {
                pending.push(PendingTransfer {
                    commit,
                    source: value.clone(),
                    target: transferred.clone(),
                });
            }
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
    let cloned = clone_graph(ctx, value, transfer, true)?;
    let mut encoder = Encoder::default();
    // Keep the graph alive while the identity table holds raw object addresses.
    let root = encoder.enqueue(cloned.clone())?;
    let mut body = Vec::new();
    body.extend_from_slice(MAGIC);
    write_u32(&mut body, root);
    let count_offset = body.len();
    write_u32(&mut body, 0);
    while let Some(value) = encoder.queue.pop_front() {
        write_node(&mut body, &encoder.encode(ctx, &value)?);
    }
    drop(cloned);
    body[count_offset..count_offset + 4].copy_from_slice(&encoder.count.to_be_bytes());
    Ok(CloneWirePayload {
        body,
        // RSC1 tag 13 already contains the bytes. Preserve the legacy frame
        // field without sending a second copy of every backing buffer.
        transfers: Vec::new(),
        handles: encoder.handles,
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
    let count = read_count(&payload.body, &mut pos, 1)?;
    let mut nodes = Vec::with_capacity(count);
    for _ in 0..count {
        nodes.push(read_node(&payload.body, &mut pos)?);
    }
    decode_index(ctx, &nodes, &payload.handles, root)
}

fn object_ptr(value: &Value<'_>) -> Option<usize> {
    if !matches!(
        value.type_of(),
        Type::Object | Type::Array | Type::Exception
    ) {
        return None;
    }
    Some(unsafe { JS_VALUE_GET_PTR(value.as_raw()) as usize })
}

// Clone graphs can be much deeper than the native stack. Reserve node
// IDs before visiting children and stream finished nodes into the body.
#[derive(Default)]
struct Encoder<'js> {
    count: u32,
    queue: VecDeque<Value<'js>>,
    memo: HashMap<usize, u32>,
    handles: Vec<Arc<dyn Any + Send + Sync>>,
}

impl<'js> Encoder<'js> {
    fn enqueue(&mut self, value: Value<'js>) -> Result<u32> {
        let idx = self.count;
        if let Some(ptr) = object_ptr(&value) {
            if let Some(id) = self.memo.get(&ptr) {
                return Ok(*id);
            }
            self.memo.insert(ptr, idx);
        }
        self.count = self
            .count
            .checked_add(1)
            .ok_or_else(|| throw_data_clone_error(value.ctx(), "Object graph is too large"))?;
        self.queue.push_back(value);
        Ok(idx)
    }

    fn encode(&mut self, ctx: &Ctx<'js>, value: &Value<'js>) -> Result<WireNode> {
        let primordials = BasePrimordials::get(ctx)?;
        match value.type_of() {
            Type::Undefined => Ok(WireNode::Undefined),
            Type::Null => Ok(WireNode::Null),
            Type::Bool => Ok(WireNode::Bool(value.as_bool().unwrap_or(false))),
            Type::Int | Type::Float => Ok(WireNode::Number(value.as_number().unwrap_or(f64::NAN))),
            Type::String => Ok(WireNode::String(value.as_string().unwrap().to_string()?)),
            Type::BigInt => {
                use rquickjs::{Coerced, FromJs};
                let Coerced(s) = Coerced::<String>::from_js(ctx, value.clone())?;
                Ok(WireNode::BigInt(s))
            },
            Type::Array => {
                let object = value.as_object().unwrap();
                let length = object.get::<_, u32>("length")?;
                // An array with a single key near 2^32 must not cause a walk
                // or allocation proportional to its logical length. Keep the
                // compact legacy representation for ordinary dense arrays.
                let mut dense = Vec::new();
                let mut props = None;
                for key in object.keys::<String>() {
                    let key = key?;
                    let child = self.enqueue(object.get(&key)?)?;
                    if props.is_none()
                        && key.parse::<usize>() == Ok(dense.len())
                        && (key == "0" || !key.starts_with('0'))
                        && !key.starts_with('+')
                    {
                        dense.push(child);
                    } else {
                        let entries = props.get_or_insert_with(|| {
                            dense
                                .drain(..)
                                .enumerate()
                                .map(|(i, id)| (i.to_string(), id))
                                .collect::<Vec<_>>()
                        });
                        entries.push((key, child));
                    }
                }
                if let Some(props) = props {
                    Ok(WireNode::SparseArray(length, props))
                } else if dense.len() == length as usize {
                    Ok(WireNode::Array(dense))
                } else {
                    Ok(WireNode::SparseArray(
                        length,
                        dense
                            .into_iter()
                            .enumerate()
                            .map(|(i, id)| (i.to_string(), id))
                            .collect(),
                    ))
                }
            },
            Type::Object | Type::Exception => {
                let object = value
                    .as_object()
                    .ok_or_else(|| throw_data_clone_error(ctx, "Invalid object"))?;
                if let Some(inner) = crate::clone::boxed_primitive(value) {
                    return Ok(WireNode::Boxed(self.enqueue(inner)?));
                }
                if unsafe { rquickjs::qjs::JS_IsDate(value.as_raw()) } {
                    let time: f64 = primordials
                        .function_date_get_time
                        .call((This(object.clone()),))?;
                    return Ok(WireNode::Date(time));
                }
                if unsafe { rquickjs::qjs::JS_IsRegExp(value.as_raw()) } {
                    let parts: Array = primordials.function_regexp_parts.call((object.clone(),))?;
                    return Ok(WireNode::RegExp {
                        source: parts.get(0)?,
                        flags: parts.get(1)?,
                    });
                }
                for codec in clone_codecs_snapshot() {
                    if let Some(handle) = (codec.try_extract)(ctx, value, true)? {
                        let id = self.handles.len() as u32;
                        self.handles.push(handle);
                        return Ok(WireNode::SharedHandle(id));
                    }
                }
                if object.is_error() {
                    let (data, cause) = ErrorData::capture(&primordials, object)?;
                    let cause = cause.map(|value| self.enqueue(value)).transpose()?;
                    return Ok(WireNode::ErrorWithDetails(data, cause));
                }
                if unsafe { rquickjs::qjs::JS_IsArrayBuffer(value.as_raw()) } {
                    let ab = ArrayBuffer::from_value(value.clone())
                        .ok_or_else(|| throw_data_clone_error(ctx, "Detached ArrayBuffer"))?;
                    let bytes = ab
                        .as_bytes()
                        .ok_or_else(|| throw_data_clone_error(ctx, "Detached ArrayBuffer"))?
                        .to_vec();
                    return Ok(WireNode::ArrayBufferCopy(bytes));
                }
                if unsafe { rquickjs::qjs::JS_IsMap(value.as_raw()) } {
                    let iter: Value = primordials
                        .function_map_entries
                        .call((This(object.clone()),))?;
                    let entries: Array = primordials.function_array_from.call((iter,))?;
                    let mut pairs = Vec::new();
                    for entry in entries.iter::<Array>() {
                        let entry = entry?;
                        let k = self.enqueue(entry.get(0)?)?;
                        let v = self.enqueue(entry.get(1)?)?;
                        pairs.push((k, v));
                    }
                    return Ok(WireNode::Map(pairs));
                }
                if unsafe { rquickjs::qjs::JS_IsSet(value.as_raw()) } {
                    let iter: Value = primordials
                        .function_set_values
                        .call((This(object.clone()),))?;
                    let entries: Array = primordials.function_array_from.call((iter,))?;
                    let mut items = Vec::new();
                    for item in entries.iter::<Value>() {
                        items.push(self.enqueue(item?)?);
                    }
                    return Ok(WireNode::Set(items));
                }
                if primordials
                    .function_array_buffer_is_view
                    .call::<_, bool>((value.clone(),))?
                {
                    let buffer: Value = object.get("buffer")?;
                    let ctor: Object = object.get(PredefinedAtom::Constructor)?;
                    let view_name: String = ctor.get(PredefinedAtom::Name)?;
                    return Ok(WireNode::BufferView {
                        buffer: self.enqueue(buffer)?,
                        offset: object.get("byteOffset")?,
                        length: object.get(if view_name == "DataView" {
                            "byteLength"
                        } else {
                            "length"
                        })?,
                        view_name,
                    });
                }
                let keys: Vec<String> = object.keys().collect::<Result<_>>()?;
                let mut props = Vec::with_capacity(keys.len());
                for key in keys {
                    let v: Value = object.get(&key)?;
                    props.push((key, self.enqueue(v)?));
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
}

fn decode_index<'js>(
    ctx: &Ctx<'js>,
    nodes: &[WireNode],
    handles: &[Arc<dyn Any + Send + Sync>],
    root: u32,
) -> Result<Value<'js>> {
    let mut decoder = Decoder {
        ctx,
        nodes,
        handles,
        cache: vec![None; nodes.len()],
        pending: Vec::new(),
    };
    let value = decoder.get(root as usize)?;
    while let Some(idx) = decoder.pending.pop() {
        decoder.populate(idx)?;
    }
    Ok(value)
}

struct Decoder<'a, 'js> {
    ctx: &'a Ctx<'js>,
    nodes: &'a [WireNode],
    handles: &'a [Arc<dyn Any + Send + Sync>],
    cache: Vec<Option<Value<'js>>>,
    pending: Vec<usize>,
}

impl<'js> Decoder<'_, 'js> {
    // Publish an empty object before resolving its edges. Only a primitive
    // wrapper or view can request another node here, always a validated leaf.
    fn get(&mut self, mut idx: usize) -> Result<Value<'js>> {
        let Self {
            ctx,
            nodes,
            handles,
            ..
        } = *self;
        let mut hops = 0;
        while let Some(WireNode::Ref(id)) = nodes.get(idx) {
            hops += 1;
            if hops > nodes.len() {
                return Err(throw_data_clone_error(ctx, "Circular wire reference"));
            }
            idx = *id as usize;
        }
        if idx >= nodes.len() {
            return Err(throw_data_clone_error(ctx, "Invalid object index on wire"));
        }
        if let Some(v) = &self.cache[idx] {
            return Ok(v.clone());
        }
        let value = match &nodes[idx] {
            WireNode::Ref(_) => unreachable!("references resolved above"),
            WireNode::Undefined => Undefined.into_value(ctx.clone()),
            WireNode::Null => Null.into_value(ctx.clone()),
            WireNode::Bool(b) => b.into_js(ctx)?,
            WireNode::Number(n) => n.into_js(ctx)?,
            WireNode::String(s) => s.clone().into_js(ctx)?,
            WireNode::BigInt(s) => BasePrimordials::get(ctx)?
                .function_bigint
                .call((s.as_str(),))?,
            WireNode::Boxed(id) => {
                if !matches!(
                    nodes.get(*id as usize),
                    Some(
                        WireNode::Bool(_)
                            | WireNode::Number(_)
                            | WireNode::String(_)
                            | WireNode::BigInt(_)
                    )
                ) {
                    return Err(throw_data_clone_error(ctx, "Expected a boxed primitive"));
                }
                let inner = self.get(*id as usize)?;
                BasePrimordials::get(ctx)?
                    .constructor_object
                    .construct((inner,))?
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
            WireNode::ErrorWithDetails(data, cause) => {
                if cause.is_some() {
                    self.pending.push(idx);
                }
                data.restore(&*BasePrimordials::get(ctx)?)?.into_value()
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
                if view_name != "Buffer"
                    && view_name != "DataView"
                    && !shared_array_buffer::is_valid_typed_array_name(view_name)
                {
                    return Err(throw_data_clone_error(ctx, "Invalid view type on wire"));
                }
                let ab = ArrayBuffer::new_copy(ctx.clone(), bytes)?;
                if view_name == "Buffer" {
                    if let Ok(buf_fn) = ctx.globals().get::<_, Object>("Buffer") {
                        if let Ok(from_fn) = buf_fn.get::<_, Function>("from") {
                            return from_fn.call::<_, Value>((ab,));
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
            WireNode::BufferView {
                buffer,
                offset,
                length,
                view_name,
            } => {
                let id = *buffer as usize;
                let is_buffer = match nodes.get(id) {
                    Some(WireNode::ArrayBufferCopy(_) | WireNode::SharedArrayBuffer { .. }) => true,
                    Some(WireNode::SharedHandle(index)) => handles
                        .get(*index as usize)
                        .is_some_and(|h| h.is::<shared_array_buffer::WireSabHandle>()),
                    _ => false,
                };
                if !is_buffer {
                    return Err(throw_data_clone_error(
                        ctx,
                        "Invalid backing buffer on wire",
                    ));
                }
                let ab = self.get(id)?;
                if view_name == "Buffer" {
                    let buffer: Object = ctx.globals().get("Buffer")?;
                    let from: Function = buffer.get("from")?;
                    from.call((This(buffer), ab, *offset, *length))?
                } else {
                    if view_name != "DataView"
                        && !shared_array_buffer::is_valid_typed_array_name(view_name)
                    {
                        return Err(throw_data_clone_error(ctx, "Invalid view type on wire"));
                    }
                    let ctor: rquickjs::function::Constructor =
                        ctx.globals().get(view_name.as_str())?;
                    ctor.construct((ab, *offset, *length))?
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
            WireNode::Array(_) | WireNode::SparseArray(_, _) => {
                let array = Array::new(ctx.clone())?.into_object();
                if let WireNode::SparseArray(length, _) = &nodes[idx] {
                    array.set("length", *length)?;
                }
                self.pending.push(idx);
                array.into_value()
            },
            WireNode::Object(_) => {
                self.pending.push(idx);
                Object::new(ctx.clone())?.into_value()
            },
            WireNode::Map(_) => {
                self.pending.push(idx);
                BasePrimordials::get(ctx)?.constructor_map.construct(())?
            },
            WireNode::Set(_) => {
                self.pending.push(idx);
                BasePrimordials::get(ctx)?.constructor_set.construct(())?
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
        self.cache[idx] = Some(value.clone());
        Ok(value)
    }

    fn populate(&mut self, idx: usize) -> Result<()> {
        let object = self.cache[idx]
            .as_ref()
            .and_then(Value::as_object)
            .cloned()
            .ok_or_else(|| throw_data_clone_error(self.ctx, "Invalid clone target"))?;
        let nodes = self.nodes;
        match &nodes[idx] {
            WireNode::ErrorWithDetails(_, Some(id)) => {
                let cause = self.get(*id as usize)?;
                object.prop("cause", Property::from(cause).writable().configurable())?;
            },
            WireNode::Array(ids) => {
                for (i, id) in ids.iter().enumerate() {
                    let value = self.get(*id as usize)?;
                    object.prop(
                        i as u32,
                        Property::from(value).writable().enumerable().configurable(),
                    )?;
                }
            },
            WireNode::Object(props) | WireNode::SparseArray(_, props) => {
                for (key, id) in props {
                    let value = self.get(*id as usize)?;
                    object.prop(
                        key.clone(),
                        Property::from(value).writable().enumerable().configurable(),
                    )?;
                }
            },
            WireNode::Map(pairs) => {
                let p = BasePrimordials::get(self.ctx)?;
                for (k, v) in pairs {
                    let key = self.get(*k as usize)?;
                    let value = self.get(*v as usize)?;
                    p.function_map_set
                        .call::<_, ()>((This(object.clone()), key, value))?;
                }
            },
            WireNode::Set(items) => {
                let p = BasePrimordials::get(self.ctx)?;
                for id in items {
                    let value = self.get(*id as usize)?;
                    p.function_set_add
                        .call::<_, ()>((This(object.clone()), value))?;
                }
            },
            _ => unreachable!("only collections and errors with causes need populating"),
        }
        Ok(())
    }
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
        WireNode::Boxed(id) => {
            out.push(22);
            write_u32(out, *id);
        },
        WireNode::Object(props) | WireNode::SparseArray(_, props) => {
            if let WireNode::SparseArray(length, _) = node {
                out.push(23);
                write_u32(out, *length);
            } else {
                out.push(9);
            }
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
        WireNode::ErrorWithDetails(data, cause) => {
            out.push(21);
            write_bytes(out, data.name.as_bytes());
            let flags = u8::from(data.message.is_some())
                | (u8::from(data.stack.is_some()) << 1)
                | (u8::from(cause.is_some()) << 2);
            out.push(flags);
            if let Some(message) = &data.message {
                write_bytes(out, message.as_bytes());
            }
            if let Some(stack) = &data.stack {
                write_bytes(out, stack.as_bytes());
            }
            if let Some(cause) = cause {
                write_u32(out, *cause);
            }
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
        WireNode::BufferView {
            buffer,
            offset,
            length,
            view_name,
        } => {
            out.push(20);
            write_u32(out, *buffer);
            write_u32(out, *offset);
            write_u32(out, *length);
            write_bytes(out, view_name.as_bytes());
        },
    }
}

// Check the minimum input size before reserving space for a collection.
fn read_count(data: &[u8], pos: &mut usize, width: usize) -> Result<usize> {
    let count = read_u32(data, pos)? as usize;
    if count > data.len().saturating_sub(*pos) / width {
        return Err(rquickjs::Error::new_from_js_message(
            "clone_wire",
            "decode",
            "Invalid collection length",
        ));
    }
    Ok(count)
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
            let n = read_count(data, pos, 4)?;
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                items.push(read_u32(data, pos)?);
            }
            WireNode::Array(items)
        },
        22 => WireNode::Boxed(read_u32(data, pos)?),
        tag @ (9 | 23) => {
            let length = if tag == 23 {
                Some(read_u32(data, pos)?)
            } else {
                None
            };
            let n = read_count(data, pos, 8)?;
            let mut props = Vec::with_capacity(n);
            for _ in 0..n {
                props.push((read_string(data, pos)?, read_u32(data, pos)?));
            }
            match length {
                Some(len) => WireNode::SparseArray(len, props),
                None => WireNode::Object(props),
            }
        },
        10 => WireNode::Date(read_f64(data, pos)?),
        11 => WireNode::RegExp {
            source: read_string(data, pos)?,
            flags: read_string(data, pos)?,
        },
        12 => WireNode::Error(read_string(data, pos)?),
        13 => WireNode::ArrayBufferCopy(read_vec(data, pos)?),
        14 => {
            let n = read_count(data, pos, 8)?;
            let mut pairs = Vec::with_capacity(n);
            for _ in 0..n {
                pairs.push((read_u32(data, pos)?, read_u32(data, pos)?));
            }
            WireNode::Map(pairs)
        },
        15 => {
            let n = read_count(data, pos, 4)?;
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
        21 => {
            let name = read_string(data, pos)?;
            let flags = read_u8(data, pos)?;
            let message = (flags & 1 != 0)
                .then(|| read_string(data, pos))
                .transpose()?;
            let stack = (flags & 2 != 0)
                .then(|| read_string(data, pos))
                .transpose()?;
            let cause = (flags & 4 != 0).then(|| read_u32(data, pos)).transpose()?;
            WireNode::ErrorWithDetails(
                ErrorData {
                    name,
                    message,
                    stack,
                },
                cause,
            )
        },
        20 => WireNode::BufferView {
            buffer: read_u32(data, pos)?,
            offset: read_u32(data, pos)?,
            length: read_u32(data, pos)?,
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
    if len > data.len().saturating_sub(*pos) {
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

    #[test]
    fn truncated_collections_fail_before_allocating_entries() {
        for tag in [8, 9, 14, 15] {
            let data = [tag, 0, 0, 0, 2, 0, 0, 0, 0];
            let mut pos = 0;
            assert!(super::read_node(&data, &mut pos).is_err());
            assert_eq!(pos, 5);
        }
    }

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
    async fn queued_shared_buffer_owns_one_reference_until_delivery() {
        test_sync_with(|ctx| {
            install_sab(&ctx);
            BasePrimordials::init(&ctx)?;
            let source: Value = ctx.eval("new SharedArrayBuffer(32)")?;
            let raw = rquickjs::ArrayBuffer::from_value(source.clone())
                .unwrap()
                .as_raw()
                .unwrap();
            let id = shared_array_buffer::id_for_data_ptr(raw.ptr.as_ptr()).unwrap();
            let wire = serialize(&ctx, source, Opt(None))?;
            assert_eq!(shared_array_buffer::block_len(id), Some(32));
            let received = deserialize(&ctx, &wire)?;
            drop(wire);
            assert_eq!(shared_array_buffer::block_len(id), Some(32));
            drop(received);
            assert_eq!(shared_array_buffer::block_len(id), None);
            Ok(())
        })
        .await;
    }

    #[tokio::test]
    async fn multiple_views_encode_their_backing_store_once() {
        test_sync_with(|ctx| {
            BasePrimordials::init(&ctx)?;
            let source: Value = ctx.eval(
                "(() => { const b = new ArrayBuffer(8192); return [new DataView(b, 1), new Int32Array(b), b] })()",
            )?;
            let wire = serialize(&ctx, source, Opt(None))?;
            assert!(wire.transfers.is_empty());
            assert!(wire.body.len() < 8192 + 256);
            let back = deserialize(&ctx, &wire)?;
            let check: Function = ctx.eval("a => a[0].byteOffset === 1 && a[0].buffer === a[2] && a[1].buffer === a[2]")?;
            assert!(check.call::<_, bool>((back,))?);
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
