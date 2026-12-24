// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_compression::raw_zlib::read_limited;
use lexe_context::CtxExtension;
use lexe_utils::{bytes::ObjectBytes, object::ObjectExt, result::ResultExt};
use rquickjs::{
    prelude::{Opt, Rest},
    Ctx, Error, Exception, Function, IntoJs, Null, Result, Value,
};

use super::{define_cb_function, define_sync_function};

enum ZstdCommand {
    Compress,
    Decompress,
}

fn zstd_converter<'js>(
    ctx: Ctx<'js>,
    bytes: ObjectBytes<'js>,
    options: Opt<Value<'js>>,
    command: ZstdCommand,
) -> Result<Value<'js>> {
    let output = super::OutputOptions::parse(&ctx, &options)?;

    let mut level = lexe_compression::zstd::DEFAULT_COMPRESSION_LEVEL;
    if let Some(options) = options.0 {
        if let Some(opt) = options.get_optional("level")? {
            level = opt;
        }
    }

    let src = bytes.as_bytes(&ctx)?;
    let result = match command {
        ZstdCommand::Compress => {
            read_limited(lexe_compression::zstd::encoder(src, level)?, output.limit)
        },
        ZstdCommand::Decompress => {
            read_limited(lexe_compression::zstd::decoder(src)?, output.limit)
        },
    };
    output.finish(&ctx, result.map(|bytes| (bytes, src.len() as u64)))
}

define_cb_function!(zstd_comp, zstd_converter, ZstdCommand::Compress);
define_sync_function!(zstd_comp_sync, zstd_converter, ZstdCommand::Compress);

define_cb_function!(zstd_decomp, zstd_converter, ZstdCommand::Decompress);
define_sync_function!(zstd_decomp_sync, zstd_converter, ZstdCommand::Decompress);
