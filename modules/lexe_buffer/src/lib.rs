// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_utils::{
    module::{export_default, ModuleInfo},
    primordials::{BasePrimordials, Primordial},
};
use rquickjs::{
    function::Constructor,
    module::{Declarations, Exports, ModuleDef},
    prelude::Func,
    Class, Ctx, Function, IntoJs, Object, Result, Value,
};

pub use self::array_buffer_view::*;
pub use self::blob::*;
pub use self::buffer::*;
pub use self::codec::{decode_to_js, encode_string, string_units, units_to_js};
pub use self::file::*;
pub use self::file_list::*;
pub use self::file_reader::*;

mod array_buffer_view;
mod blob;
mod buffer;
mod codec;
mod extras;
mod file;
mod file_list;
mod file_reader;
mod natives;

const EXTRA_EXPORTS: [&str; 10] = [
    "SlowBuffer",
    "transcode",
    "isUtf8",
    "isAscii",
    "kMaxLength",
    "kStringMaxLength",
    "Blob",
    "File",
    "resolveObjectURL",
    "INSPECT_MAX_BYTES",
];

/// Largest `ArrayBuffer` QuickJS allows (`INT32_MAX`), which bounds every Buffer.
const MAX_LENGTH: u32 = i32::MAX as u32;
// Node's Buffer and StringDecoder limit is measured in UTF-16 code units.
const MAX_STRING_LENGTH: u32 = if cfg!(target_pointer_width = "32") {
    (1 << 28) - 16
} else {
    (1 << 29) - 24
};

pub struct BufferModule;

impl ModuleDef for BufferModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare(stringify!(Buffer))?;
        declare.declare("atob")?;
        declare.declare("btoa")?;
        declare.declare("constants")?;
        for name in EXTRA_EXPORTS {
            declare.declare(name)?;
        }
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let globals = ctx.globals();
        let buf: Constructor = globals.get(stringify!(Buffer))?;

        let constants = Object::new(ctx.clone())?;
        constants.set("MAX_LENGTH", MAX_LENGTH)?; // For QuickJS
        constants.set("MAX_STRING_LENGTH", MAX_STRING_LENGTH)?;

        let atob: Function = ctx.globals().get("atob")?;
        let btoa: Function = ctx.globals().get("btoa")?;

        export_default(ctx, exports, |default| {
            default.set(stringify!(Buffer), buf)?;
            default.set("atob", atob.into_js(ctx)?)?;
            default.set("btoa", btoa.into_js(ctx)?)?;
            default.set("constants", constants)?;
            install_extras(ctx, default)?;
            Ok(())
        })?;

        Ok(())
    }
}

fn install_extras<'js>(ctx: &Ctx<'js>, target: &Object<'js>) -> Result<()> {
    let natives = Object::new(ctx.clone())?;
    natives.set("transcodeNative", Func::from(extras::transcode_native))?;
    natives.set("isUtf8Native", Func::from(extras::is_utf8_native))?;
    natives.set("isAsciiNative", Func::from(extras::is_ascii_native))?;
    let install: Function = ctx.eval(include_str!("extras.js"))?;
    install.call::<_, ()>((natives, target.clone(), MAX_LENGTH, MAX_STRING_LENGTH))
}

impl From<BufferModule> for ModuleInfo<BufferModule> {
    fn from(val: BufferModule) -> Self {
        ModuleInfo {
            name: "buffer",
            module: val,
        }
    }
}

fn extract_blob_handle(
    _ctx: &Ctx<'_>,
    value: &Value<'_>,
    _for_wire: bool,
) -> Result<Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>> {
    if let Ok(cls) = Class::<File>::from_value(value) {
        return Ok(Some(std::sync::Arc::new(cls.borrow().clone())));
    }
    if let Ok(cls) = Class::<Blob>::from_value(value) {
        return Ok(Some(std::sync::Arc::new(cls.borrow().clone())));
    }
    Ok(None)
}

fn rebuild_blob_value<'js>(
    ctx: &Ctx<'js>,
    handle: &std::sync::Arc<dyn std::any::Any + Send + Sync>,
) -> Result<Option<Value<'js>>> {
    if let Some(file) = handle.downcast_ref::<File>() {
        return Ok(Some(file.clone().into_js(ctx)?));
    }
    if let Some(blob) = handle.downcast_ref::<Blob>() {
        return Ok(Some(blob.clone().into_js(ctx)?));
    }
    Ok(None)
}

pub fn init<'js>(ctx: &Ctx<'js>) -> Result<()> {
    lexe_utils::clone_wire::register_native_codec(lexe_utils::clone_wire::NativeCloneCodec {
        name: "BlobOrFile",
        transfer_only: false,
        try_extract: extract_blob_handle,
        try_rebuild: rebuild_blob_value,
    });

    let globals = ctx.globals();
    BasePrimordials::init(ctx)?;

    // `class Buffer extends Uint8Array {}` introduces a *global lexical*
    // binding, so evaluating it a second time throws
    // "redeclaration of 'Buffer'". init() can run more than once (e.g. the
    // http module also calls it from its module evaluation, in addition to the
    // startup global attachment), so make the setup idempotent.
    if ctx.eval::<bool, &str>(concat!("typeof ", stringify!(Buffer), " !== \"undefined\""))? {
        return Ok(());
    }

    // Buffer
    let buffer = ctx.eval::<Object<'js>, &str>(concat!(
        "class ",
        stringify!(Buffer),
        " extends Uint8Array {}\n",
        stringify!(Buffer),
    ))?;
    set_prototype(ctx, buffer)?;

    BufferPrimordials::init(ctx)?;

    lexe_events::init(ctx)?;
    lexe_exceptions::init(ctx)?;

    // Blob
    Class::<Blob>::define(&globals)?;

    // File (inherits from Blob)
    Class::<File>::define(&globals)?;
    if let (Some(blob_proto), Some(blob_ctor)) = (
        Class::<Blob>::prototype(ctx)?,
        globals.get::<_, Option<Object>>("Blob")?,
    ) {
        if let Some(file_proto) = Class::<File>::prototype(ctx)? {
            let _ = file_proto.set_prototype(Some(&blob_proto));
        }
        if let Some(file_ctor) = globals.get::<_, Option<Object>>("File")? {
            let _ = file_ctor.set_prototype(Some(&blob_ctor));
        }
    }

    // FileList, FileReader, FileReaderSync
    Class::<FileList>::define(&globals)?;
    FileList::install_prototype(ctx)?;

    Class::<FileReader>::define(&globals)?;
    FileReader::install_prototype(ctx, &globals)?;

    Class::<FileReaderSync>::define(&globals)?;

    //init primordials
    let _ = BufferPrimordials::get(ctx)?;

    Ok(())
}
