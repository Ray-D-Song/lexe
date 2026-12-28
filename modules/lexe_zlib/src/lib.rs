// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_utils::module::{export_default, ModuleInfo};
use rquickjs::{
    function::Func,
    module::{Declarations, Exports, ModuleDef},
    object::Property,
    Ctx, Function, Object, Result, Value,
};

mod brotli;
mod constants;
mod stream;
mod zlib;
mod zstd;

use self::brotli::{br_comp, br_comp_sync, br_decomp, br_decomp_sync};
use self::stream::{create_decoder_js, create_encoder_js};
use self::zlib::{
    crc32, deflate, deflate_raw, deflate_raw_sync, deflate_sync, gunzip, gunzip_sync, gzip,
    gzip_sync, inflate, inflate_raw, inflate_raw_sync, inflate_sync, unzip, unzip_sync,
};
use self::zstd::{zstd_comp, zstd_comp_sync, zstd_decomp, zstd_decomp_sync};

// Encoders return the output and the number of input bytes consumed.
type Conversion = std::io::Result<(Vec<u8>, u64)>;

/// Options shared by the synchronous and callback convenience methods.
/// Streaming transforms do not materialize a single output Buffer.
struct OutputOptions {
    limit: usize,
    info: bool,
}

impl OutputOptions {
    fn parse<'js>(ctx: &Ctx<'js>, options: &rquickjs::function::Opt<Value<'js>>) -> Result<Self> {
        let mut output = Self {
            limit: usize::MAX,
            info: false,
        };
        if let Some(options) = options.0.as_ref().and_then(Value::as_object) {
            let info: Value = options.get("info")?;
            output.info = info.get::<rquickjs::Coerced<bool>>()?.0;
            let max: Value = options.get("maxOutputLength")?;
            if !max.is_undefined() {
                let limit = max.as_number().ok_or_else(|| {
                    zlib::throw_coded(
                        ctx,
                        "TypeError",
                        "ERR_INVALID_ARG_TYPE",
                        "The \"options.maxOutputLength\" property must be of type number.",
                    )
                })?;
                if !limit.is_nan() {
                    if !(1.0..=9_007_199_254_740_991.0).contains(&limit) {
                        return Err(zlib::throw_coded(
                            ctx,
                            "RangeError",
                            "ERR_OUT_OF_RANGE",
                            "The value of \"options.maxOutputLength\" is out of range.",
                        ));
                    }
                    output.limit = limit as usize;
                }
            }
        }
        Ok(output)
    }

    fn finish<'js>(&self, ctx: &Ctx<'js>, result: Conversion) -> Result<Value<'js>> {
        use rquickjs::IntoJs;
        let (bytes, consumed) = result.map_err(|err| match err.kind() {
            std::io::ErrorKind::FileTooLarge => zlib::throw_coded(
                ctx,
                "RangeError",
                "ERR_BUFFER_TOO_LARGE",
                &format!("Cannot create a Buffer larger than {} bytes", self.limit),
            ),
            std::io::ErrorKind::UnexpectedEof => {
                zlib::throw_coded(ctx, "Error", "Z_BUF_ERROR", &err.to_string())
            },
            _ => zlib::throw_coded(ctx, "Error", "Z_DATA_ERROR", &err.to_string()),
        })?;
        let buffer = lexe_buffer::Buffer(bytes).into_js(ctx)?;
        if !self.info {
            return Ok(buffer);
        }
        let result = Object::new(ctx.clone())?;
        result.set("buffer", buffer)?;
        result.set("bytesWritten", consumed)?;
        Ok(result.into_value())
    }
}

#[macro_export]
macro_rules! define_sync_function {
    ($fn_name:ident, $converter:expr, $command:expr) => {
        pub(crate) fn $fn_name<'js>(
            ctx: Ctx<'js>,
            value: ObjectBytes<'js>,
            options: Opt<Value<'js>>,
        ) -> Result<Value<'js>> {
            let output = $crate::OutputOptions::parse(&ctx, &options)?;
            let work = $converter(&ctx, options, $command)?;
            output.finish(&ctx, work(value.as_bytes(&ctx)?, output.limit))
        }
    };
}

#[macro_export]
macro_rules! define_cb_function {
    ($fn_name:ident, $converter:expr, $command:expr) => {
        pub(crate) fn $fn_name<'js>(
            ctx: Ctx<'js>,
            value: ObjectBytes<'js>,
            args: Rest<Value<'js>>,
        ) -> Result<()> {
            let mut args_iter = args.0.into_iter().rev();
            let cb: Function = args_iter
                .next()
                .and_then(|v| v.into_function())
                .or_throw_msg(&ctx, "Callback parameter is not a function")?;
            let options = match args_iter.next() {
                Some(v) => Opt(Some(v)),
                None => Opt(None),
            };

            let output = $crate::OutputOptions::parse(&ctx, &options)?;
            let work = $converter(&ctx, options, $command)?;
            // Only owned input and primitive options can leave the JS thread.
            let bytes = value.as_bytes(&ctx)?.to_vec();
            let limit = output.limit;
            let task =
                lexe_utils::trace_events::spawn_blocking("zlib", move || work(&bytes, limit));
            ctx.clone().spawn_exit(async move {
                let result = task
                    .await
                    .unwrap_or_else(|err| Err(std::io::Error::other(err)));
                match output.finish(&ctx, result) {
                    Ok(obj) => {
                        () = cb.call((Null.into_js(&ctx), obj))?;
                        Ok::<_, Error>(())
                    },
                    Err(err) => {
                        let cause = if err.is_exception() {
                            ctx.catch()
                        } else {
                            Exception::from_message(ctx, &err.to_string())?.into_value()
                        };
                        () = cb.call((cause,))?;
                        Ok(())
                    },
                }
            })?;
            Ok(())
        }
    };
}
pub struct ZlibModule;

/// `zlib.create*()` factories Node exposes.
const STREAM_FACTORIES: &[&str] = &[
    "createGzip",
    "createGunzip",
    "createDeflate",
    "createInflate",
    "createDeflateRaw",
    "createInflateRaw",
    "createUnzip",
    "createBrotliCompress",
    "createBrotliDecompress",
    "createZstdCompress",
    "createZstdDecompress",
];

/// Transform subclasses Node also exports by name.
const STREAM_CLASSES: &[&str] = &[
    "Gzip",
    "Gunzip",
    "Deflate",
    "Inflate",
    "DeflateRaw",
    "InflateRaw",
    "Unzip",
    "BrotliCompress",
    "BrotliDecompress",
    "ZstdCompress",
    "ZstdDecompress",
];

/// Legacy top-level zlib constants mirrored from `zlib.constants`.
const LEGACY_CONSTANTS: &[&str] = &[
    "DEFLATE",
    "DEFLATERAW",
    "GUNZIP",
    "GZIP",
    "INFLATE",
    "INFLATERAW",
    "UNZIP",
    "ZLIB_VERNUM",
    "Z_NO_FLUSH",
    "Z_PARTIAL_FLUSH",
    "Z_SYNC_FLUSH",
    "Z_FULL_FLUSH",
    "Z_FINISH",
    "Z_BLOCK",
    "Z_OK",
    "Z_STREAM_END",
    "Z_NEED_DICT",
    "Z_ERRNO",
    "Z_STREAM_ERROR",
    "Z_DATA_ERROR",
    "Z_MEM_ERROR",
    "Z_BUF_ERROR",
    "Z_VERSION_ERROR",
    "Z_NO_COMPRESSION",
    "Z_BEST_SPEED",
    "Z_BEST_COMPRESSION",
    "Z_DEFAULT_COMPRESSION",
    "Z_DEFAULT_STRATEGY",
    "Z_FILTERED",
    "Z_HUFFMAN_ONLY",
    "Z_RLE",
    "Z_FIXED",
    "Z_MIN_WINDOWBITS",
    "Z_MAX_WINDOWBITS",
    "Z_DEFAULT_WINDOWBITS",
    "Z_MIN_CHUNK",
    "Z_MAX_CHUNK",
    "Z_DEFAULT_CHUNK",
    "Z_MIN_MEMLEVEL",
    "Z_MAX_MEMLEVEL",
    "Z_DEFAULT_MEMLEVEL",
    "Z_MIN_LEVEL",
    "Z_MAX_LEVEL",
    "Z_DEFAULT_LEVEL",
];

const STREAM_GLUE_JS: &str = include_str!("streams.js");

impl ModuleDef for ZlibModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("deflate")?;
        declare.declare("deflateSync")?;

        declare.declare("deflateRaw")?;
        declare.declare("deflateRawSync")?;

        declare.declare("gzip")?;
        declare.declare("gzipSync")?;

        declare.declare("inflate")?;
        declare.declare("inflateSync")?;

        declare.declare("inflateRaw")?;
        declare.declare("inflateRawSync")?;

        declare.declare("gunzip")?;
        declare.declare("gunzipSync")?;

        declare.declare("unzip")?;
        declare.declare("unzipSync")?;

        declare.declare("crc32")?;

        declare.declare("brotliCompress")?;
        declare.declare("brotliCompressSync")?;

        declare.declare("brotliDecompress")?;
        declare.declare("brotliDecompressSync")?;

        declare.declare("zstdCompress")?;
        declare.declare("zstdCompressSync")?;

        declare.declare("zstdDecompress")?;
        declare.declare("zstdDecompressSync")?;

        // Streaming factories (Node returns a Transform per call).
        for &name in STREAM_FACTORIES {
            declare.declare(name)?;
        }
        for &name in STREAM_CLASSES {
            declare.declare(name)?;
        }
        declare.declare("codes")?;
        declare.declare("constants")?;

        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        export_default(ctx, exports, |default| {
            default.set("deflate", Func::from(deflate))?;
            default.set("deflateSync", Func::from(deflate_sync))?;

            default.set("deflateRaw", Func::from(deflate_raw))?;
            default.set("deflateRawSync", Func::from(deflate_raw_sync))?;

            default.set("gzip", Func::from(gzip))?;
            default.set("gzipSync", Func::from(gzip_sync))?;

            default.set("inflate", Func::from(inflate))?;
            default.set("inflateSync", Func::from(inflate_sync))?;

            default.set("inflateRaw", Func::from(inflate_raw))?;
            default.set("inflateRawSync", Func::from(inflate_raw_sync))?;

            default.set("gunzip", Func::from(gunzip))?;
            default.set("gunzipSync", Func::from(gunzip_sync))?;

            default.set("unzip", Func::from(unzip))?;
            default.set("unzipSync", Func::from(unzip_sync))?;

            default.set("crc32", Func::from(crc32))?;

            default.set("brotliCompress", Func::from(br_comp))?;
            default.set("brotliCompressSync", Func::from(br_comp_sync))?;

            default.set("brotliDecompress", Func::from(br_decomp))?;
            default.set("brotliDecompressSync", Func::from(br_decomp_sync))?;

            default.set("zstdCompress", Func::from(zstd_comp))?;
            default.set("zstdCompressSync", Func::from(zstd_comp_sync))?;

            default.set("zstdDecompress", Func::from(zstd_decomp))?;
            default.set("zstdDecompressSync", Func::from(zstd_decomp_sync))?;

            // `createGzip()` & friends return a Transform that emits one framed
            // stream across chunks; the JS glue owns the stream and calls the
            // Rust encoder for each chunk.
            let create_class = Function::new(ctx.clone(), create_encoder_js)?;
            let create_decoder = Function::new(ctx.clone(), create_decoder_js)?;
            let glue: Object = ctx.eval(STREAM_GLUE_JS)?;
            let build = glue.get::<_, Function>("build")?;
            let api: Object = build.call((
                create_class,
                create_decoder,
                default.clone(),
                lexe_utils::error::validators(ctx)?,
            ))?;
            for &name in STREAM_FACTORIES {
                let factory: Function = api.get(name)?;
                default.prop(name, Property::from(factory).enumerable().configurable())?;
            }
            for &name in STREAM_CLASSES {
                let class: Value = api.get(name)?;
                default.set(name, class)?;
            }

            let constants_fn = glue.get::<_, Function>("constants")?;
            let constants_obj: Object = constants_fn.call(())?;
            for &name in LEGACY_CONSTANTS {
                let val: Value = constants_obj.get(name)?;
                default.prop(name, Property::from(val))?;
            }
            let codes: Value = ctx.eval(
                r#"Object.freeze({
  0: "Z_OK", 1: "Z_STREAM_END", 2: "Z_NEED_DICT",
  Z_OK: 0, Z_STREAM_END: 1, Z_NEED_DICT: 2,
  Z_ERRNO: -1, Z_STREAM_ERROR: -2, Z_DATA_ERROR: -3,
  Z_MEM_ERROR: -4, Z_BUF_ERROR: -5, Z_VERSION_ERROR: -6,
  "-1": "Z_ERRNO", "-2": "Z_STREAM_ERROR", "-3": "Z_DATA_ERROR",
  "-4": "Z_MEM_ERROR", "-5": "Z_BUF_ERROR", "-6": "Z_VERSION_ERROR"
})"#,
            )?;
            default.prop(
                "codes",
                rquickjs::object::Property::from(codes).enumerable(),
            )?;
            constants::apply_constants(&constants_obj, default)?;
            // Node locks each built-in constant, while the namespace
            // remains extensible. The legacy aliases are CJS-only.
            let lock: Function = glue.get("lockConstants")?;
            lock.call::<_, ()>((constants_obj.clone(),))?;
            default.prop(
                "constants",
                rquickjs::object::Property::from(constants_obj).enumerable(),
            )?;

            Ok(())
        })
    }
}

impl From<ZlibModule> for ModuleInfo<ZlibModule> {
    fn from(val: ZlibModule) -> Self {
        ModuleInfo {
            name: "zlib",
            module: val,
        }
    }
}
