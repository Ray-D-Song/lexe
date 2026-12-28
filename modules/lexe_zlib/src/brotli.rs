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

enum BrotliCommand {
    Compress,
    Decompress,
}

fn brotli_converter<'js>(
    _ctx: &Ctx<'js>,
    options: Opt<Value<'js>>,
    command: BrotliCommand,
) -> Result<impl FnOnce(&[u8], usize) -> super::Conversion + Send + 'static> {
    let quality = match command {
        BrotliCommand::Compress => options
            .0
            .as_ref()
            .map(|opts| opts.get_optional::<_, u8>("level"))
            .transpose()?
            .flatten()
            .unwrap_or(11),
        BrotliCommand::Decompress => 0,
    };
    Ok(move |src: &[u8], limit: usize| {
        let result = match command {
            BrotliCommand::Compress => lexe_compression::brotli::encoder_with_quality(src, quality)
                .and_then(|reader| read_limited(reader, limit)),
            BrotliCommand::Decompress => {
                read_limited(lexe_compression::brotli::decoder(src), limit)
            },
        };
        result.map(|bytes| (bytes, src.len() as u64))
    })
}

define_cb_function!(br_comp, brotli_converter, BrotliCommand::Compress);
define_sync_function!(br_comp_sync, brotli_converter, BrotliCommand::Compress);

define_cb_function!(br_decomp, brotli_converter, BrotliCommand::Decompress);
define_sync_function!(br_decomp_sync, brotli_converter, BrotliCommand::Decompress);
