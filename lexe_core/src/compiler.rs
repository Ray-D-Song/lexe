// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{fs, io, path::Path};

use rquickjs::{CatchResultExt, Context, Module, Runtime, WriteOptions};
use tracing::trace;
use zstd::bulk::Compressor;

use crate::bytecode::{add_bytecode_header, LARGE_BYTECODE};
use crate::compiler_common::{human_file_size, DummyLoader, DummyResolver};
use crate::libs::logging::print_error_and_exit;
use crate::modules::embedded::COMPRESSION_DICT;

fn compress_module(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let uncompressed_len = u32::try_from(bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Bytecode exceeds 4 GiB"))?;
    // Higher levels spend most of the build time on marginal gains for large bundles.
    let level = if bytes.len() >= LARGE_BYTECODE {
        17
    } else {
        22
    };
    let mut compressor = Compressor::with_dictionary(level, COMPRESSION_DICT)?;
    let compressed = compressor.compress(bytes)?;
    Ok(add_bytecode_header(compressed, Some(uncompressed_len)))
}

fn compile_bytecode(input_filename: &Path, source: String) -> rquickjs::Result<Vec<u8>> {
    let rt = Runtime::new()?;
    rt.set_loader((DummyResolver,), (DummyLoader,));
    let ctx = Context::full(&rt)?;
    let bytes = ctx.with(|ctx| {
        (|| {
            trace!("JS size: {}", human_file_size(source.len()));
            let module_name = input_filename
                .with_extension("")
                .to_string_lossy()
                .into_owned();
            trace!("Compiling module: {}", module_name);
            let module = Module::declare(ctx.clone(), module_name, source)?;
            module.write(WriteOptions::default())
        })()
        .catch(&ctx)
        .unwrap_or_else(|err| print_error_and_exit(&ctx, err))
    });
    Ok(bytes)
}

pub async fn compile_file_to_bytes(
    input_filename: &Path,
) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
    let source = fs::read_to_string(input_filename)
        .map_err(|e| format!("Unable to load: {}: {e}", input_filename.display()))?;
    compile_source_to_bytes(input_filename, source)
}

pub fn compile_source_to_bytes(
    input_filename: &Path,
    source: String,
) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
    // Drop QuickJS and its module graph before allocating the zstd workspace.
    let bytes = compile_bytecode(input_filename, source)?;
    trace!("Bytecode size: {}", human_file_size(bytes.len()));
    let compressed = compress_module(&bytes)?;
    trace!(
        "Compressed bytecode size: {}",
        human_file_size(compressed.len())
    );
    Ok(compressed)
}

pub async fn compile_file(
    input_filename: &Path,
    output_filename: &Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let compressed = compile_file_to_bytes(input_filename).await?;
    fs::write(output_filename, &compressed)?;
    Ok(())
}
