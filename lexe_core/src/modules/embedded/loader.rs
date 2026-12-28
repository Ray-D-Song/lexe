// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{io, result::Result as StdResult};

use memmap2::MmapMut;
use once_cell::sync::Lazy;
use rquickjs::{
    loader::{ImportAttributes, Loader},
    Ctx, Error, Module, Object, Result,
};
use tracing::trace;
use zstd::{bulk::Decompressor, dict::DecoderDictionary};

use crate::bytecode::{
    BYTECODE_COMPRESSED, BYTECODE_FILE_EXT, BYTECODE_UNCOMPRESSED, BYTECODE_VERSION,
    LARGE_BYTECODE, SIGNATURE_LENGTH,
};

use super::{BYTECODE_CACHE, CJS_IMPORT_PREFIX, CJS_LOADER_PREFIX, COMPRESSION_DICT};

static DECOMPRESSOR_DICT: Lazy<Option<DecoderDictionary>> = Lazy::new(|| {
    if COMPRESSION_DICT.is_empty() {
        None
    } else {
        Some(DecoderDictionary::copy(COMPRESSION_DICT))
    }
});

#[derive(Debug, Default)]
pub struct EmbeddedLoader;

impl EmbeddedLoader {
    pub fn load_bytecode_module<'js>(ctx: Ctx<'js>, buf: &[u8]) -> Result<Module<'js>> {
        let (_, compressed, input) = Self::get_bytecode_signature(buf)?;
        let mut heap = Vec::new();
        let mut mapping;
        let bytes = if compressed {
            let (size, input) = Self::uncompressed_size(input)?;
            let mut decompressor = match DECOMPRESSOR_DICT.as_ref() {
                Some(dictionary) => Decompressor::with_prepared_dictionary(dictionary)?,
                None => Decompressor::new()?,
            };

            // Dropping a large Vec can leave its pages resident through app startup.
            // A dedicated mapping releases them as soon as QuickJS finishes reading.
            mapping = if size >= LARGE_BYTECODE {
                MmapMut::map_anon(size).ok()
            } else {
                None
            };
            let bytes = if let Some(dest) = mapping.as_deref_mut() {
                let written = decompressor.decompress_to_buffer(input, dest)?;
                &dest[..written]
            } else {
                heap.try_reserve_exact(size).map_err(io::Error::other)?;
                decompressor.decompress_to_buffer(input, &mut heap)?;
                heap.as_slice()
            };
            if bytes.len() != size {
                return Err(
                    io::Error::new(io::ErrorKind::InvalidData, "Bytecode size mismatch").into(),
                );
            }
            bytes
        } else {
            input
        };
        // This QuickJS build copies the serialized module during JS_ReadObject.
        unsafe { Module::load(ctx, bytes) }
    }

    #[inline]
    pub fn uncompressed_size(input: &[u8]) -> StdResult<(usize, &[u8]), io::Error> {
        let size = input.get(..4).ok_or(io::ErrorKind::InvalidInput)?;
        let size: &[u8; 4] = size.try_into().map_err(|_| io::ErrorKind::InvalidInput)?;
        let uncompressed_size = u32::from_le_bytes(*size) as usize;
        let rest = &input[4..];
        Ok((uncompressed_size, rest))
    }

    fn get_bytecode_signature(input: &[u8]) -> StdResult<(&[u8], bool, &[u8]), io::Error> {
        let raw_signature = input
            .get(..SIGNATURE_LENGTH)
            .ok_or(io::Error::new::<String>(
                io::ErrorKind::InvalidInput,
                "Invalid bytecode signature length".into(),
            ))?;

        let (last, signature) = raw_signature.split_last().unwrap();

        if signature != BYTECODE_VERSION.as_bytes() {
            return Err(io::Error::new::<String>(
                io::ErrorKind::InvalidInput,
                "Invalid bytecode version".into(),
            ));
        }

        let mut compressed = None;
        if *last == BYTECODE_COMPRESSED {
            compressed = Some(true)
        } else if *last == BYTECODE_UNCOMPRESSED {
            compressed = Some(false)
        }

        let rest = &input[SIGNATURE_LENGTH..];
        Ok((
            signature,
            compressed.ok_or(io::Error::new::<String>(
                io::ErrorKind::InvalidInput,
                "Invalid bytecode signature".into(),
            ))?,
            rest,
        ))
    }

    fn normalize_name(name: &str) -> (bool, bool, &str, &str) {
        if !name.starts_with("__") {
            // If name doesn’t start with "__", return defaults
            return (false, false, name, name);
        }

        if let Some(cjs_path) = name.strip_prefix(CJS_IMPORT_PREFIX) {
            // If it starts with CJS_IMPORT_PREFIX, mark as from_cjs_import
            return (true, false, name, cjs_path);
        }

        if let Some(cjs_path) = name.strip_prefix(CJS_LOADER_PREFIX) {
            // If it starts with CJS_LOADER_PREFIX, mark as is_cjs
            return (false, true, cjs_path, cjs_path);
        }

        // Default return if no prefixes match
        (false, false, name, name)
    }

    fn load_module<'js>(name: &str, ctx: &Ctx<'js>) -> Result<(Module<'js>, Option<String>)> {
        let ctx = ctx.clone();

        let (_, _, normalized_name, path) = Self::normalize_name(name);
        let cache_name = path.strip_prefix("node:").unwrap_or(path);

        if let Some(bytes) = BYTECODE_CACHE.get(cache_name) {
            trace!("Loading embedded module: {}\n", cache_name);

            // RegExp statics are observable per realm. The regular
            // expressions in the bundled runtime must not affect them.
            // Mark only this in-memory module, never user bytecode.
            let raw = ctx.as_raw().as_ptr();
            let previous = unsafe { rquickjs::qjs::JS_SetLoadingBuiltin(raw, true) };
            let loaded = Self::load_bytecode_module(ctx.clone(), bytes);
            unsafe { rquickjs::qjs::JS_SetLoadingBuiltin(raw, previous) };
            return Ok((loaded?, Some(cache_name.into())));
        }

        if path.starts_with("file:")
            || path.starts_with("node:")
            || lexe_utils::string::is_data_url(path)
        {
            return Err(Error::new_loading_message(path, "unable to load"));
        }

        let bytes = std::fs::read(path)?;
        let bytes: &[u8] = &bytes;

        if normalized_name.ends_with(BYTECODE_FILE_EXT) {
            trace!("Loading binary module: {}\n", path);
            return Ok((Self::load_bytecode_module(ctx, bytes)?, Some(path.into())));
        }

        Err(Error::new_loading_message(path, "unable to load"))
    }
}

impl Loader for EmbeddedLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attr: Option<ImportAttributes<'js>>,
    ) -> Result<Module<'js>> {
        let (module, url) = Self::load_module(name, ctx)?;
        if let Some(url) = url {
            let meta: Object = module.meta()?;
            lexe_modules::module::resolver::populate_import_meta(ctx, &meta, url.as_str())?;
        }

        Ok(module)
    }
}

#[cfg(test)]
mod tests {
    use rquickjs::{Context, Function, Runtime, WriteOptions};
    use zstd::bulk::Compressor;

    use super::*;
    use crate::bytecode::add_bytecode_header;

    #[test]
    fn large_module_outlives_its_decompression_buffer() -> Result<()> {
        let runtime = Runtime::new()?;
        let bytes = Context::full(&runtime)?.with(|ctx| {
            let source = format!(
                "const text = '{}'; export function size() {{ return text.length }}",
                "a".repeat(LARGE_BYTECODE)
            );
            Module::declare(ctx, "large", source)?.write(WriteOptions::default())
        })?;
        assert!(bytes.len() >= LARGE_BYTECODE);
        let mut compressor = Compressor::with_dictionary(1, COMPRESSION_DICT)?;
        let input = add_bytecode_header(compressor.compress(&bytes)?, Some(bytes.len() as u32));
        drop(bytes);
        Context::full(&runtime)?.with(|ctx| {
            let module = EmbeddedLoader::load_bytecode_module(ctx, &input)?;
            drop(input);
            let (module, promise) = module.eval()?;
            promise.finish::<()>()?;
            let size: Function = module.get("size")?;
            assert_eq!(size.call::<_, usize>(())?, LARGE_BYTECODE);
            Ok(())
        })
    }

    #[test]
    fn rejects_short_output_before_loading_bytecode() -> Result<()> {
        let runtime = Runtime::new()?;
        Context::full(&runtime)?.with(|ctx| {
            let mut compressor = Compressor::with_dictionary(1, COMPRESSION_DICT)?;
            for size in [64, LARGE_BYTECODE] {
                let input = add_bytecode_header(compressor.compress(b"short")?, Some(size as u32));
                assert!(matches!(
                    EmbeddedLoader::load_bytecode_module(ctx.clone(), &input),
                    Err(Error::Io(ref err)) if err.kind() == io::ErrorKind::InvalidData
                ));
            }
            Ok(())
        })
    }
}
