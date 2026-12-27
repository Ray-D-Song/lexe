//! Lexe's default startup snapshot contains the precompiled global scripts.
//! Everything that references process state is created in the new realm.
use rquickjs::{qjs, Ctx, Error, FromJs, Result, Value};

pub const DEFAULT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/snapshot.blob"));

pub(crate) enum Script {
    Globals,
    Rejections,
}

pub(crate) fn run<'js, T: FromJs<'js>>(ctx: &Ctx<'js>, script: Script) -> Result<T> {
    #[cfg(feature = "process")]
    if crate::modules::process::has_exec_flag("--no-node-snapshot") {
        return ctx.eval(match script {
            Script::Globals => include_str!("global_properties.js"),
            Script::Rejections => include_str!("rejections.js"),
        });
    }
    // This table is generated at build time. Never pass user-supplied
    // bytecode to JS_ReadObject, even if it has a valid checksum.
    let (header, rest) = DEFAULT.split_at(12);
    let split = u32::from_le_bytes(header[8..].try_into().unwrap()) as usize;
    let bytes = match script {
        Script::Globals => &rest[..split],
        Script::Rejections => &rest[split..],
    };
    let raw = ctx.as_raw().as_ptr();
    let value = unsafe {
        let compiled = qjs::JS_ReadObject(
            raw,
            bytes.as_ptr(),
            bytes.len() as qjs::size_t,
            qjs::JS_READ_OBJ_BYTECODE as i32,
        );
        if qjs::JS_IsException(compiled) {
            return Err(Error::Exception);
        }
        let result = qjs::JS_EvalFunction(raw, compiled);
        if qjs::JS_IsException(result) {
            return Err(Error::Exception);
        }
        Value::from_raw(ctx.clone(), result)
    };
    T::from_js(ctx, value)
}
