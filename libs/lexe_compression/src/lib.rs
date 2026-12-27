// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

#[cfg(any(feature = "brotli-c", feature = "brotli-rust"))]
mod brotli_decoder;
pub mod raw_zlib;
pub mod streaming;

#[cfg(any(feature = "zstd-c", feature = "zstd-rust"))]
pub mod zstd {
    use std::io::{BufReader, Read, Result};

    use zstd::stream::read::{Decoder as ZstdDecoder, Encoder as ZstdEncoder};
    pub use zstd::DEFAULT_COMPRESSION_LEVEL;

    pub fn encoder<R: Read>(r: R, level: i32) -> Result<ZstdEncoder<'static, BufReader<R>>> {
        ZstdEncoder::new(r, level)
    }

    pub fn decoder<R: Read>(r: R) -> Result<ZstdDecoder<'static, BufReader<R>>> {
        ZstdDecoder::new(r)
    }
}

#[cfg(any(feature = "flate2-c", feature = "flate2-rust"))]
pub mod deflate {
    use std::io::Read;

    use flate2::read::{DeflateDecoder, DeflateEncoder};
    pub use flate2::Compression;

    pub fn encoder<R: Read>(r: R, level: Compression) -> DeflateEncoder<R> {
        DeflateEncoder::new(r, level)
    }

    pub fn decoder<R: Read>(r: R) -> DeflateDecoder<R> {
        DeflateDecoder::new(r)
    }
}

#[cfg(any(feature = "flate2-c", feature = "flate2-rust"))]
pub mod gz {
    use std::io::Read;

    use flate2::read::{GzDecoder, GzEncoder};
    pub use flate2::Compression;

    pub fn encoder<R: Read>(r: R, level: Compression) -> GzEncoder<R> {
        GzEncoder::new(r, level)
    }

    pub fn decoder<R: Read>(r: R) -> GzDecoder<R> {
        GzDecoder::new(r)
    }
}

#[cfg(any(feature = "flate2-c", feature = "flate2-rust"))]
pub mod zlib {
    use std::io::Read;

    use flate2::read::{ZlibDecoder, ZlibEncoder};
    pub use flate2::Compression;

    pub fn encoder<R: Read>(r: R, level: Compression) -> ZlibEncoder<R> {
        ZlibEncoder::new(r, level)
    }

    pub fn decoder<R: Read>(r: R) -> ZlibDecoder<R> {
        ZlibDecoder::new(r)
    }
}

#[cfg(feature = "brotli-c")]
pub mod brotli {
    use std::io::BufRead;

    use brotlic::{CompressorReader as BrotliEncoder, DecompressorReader as BrotliDecoder};

    pub fn encoder<R: BufRead>(r: R) -> BrotliEncoder<R> {
        BrotliEncoder::new(r)
    }

    pub fn encoder_with_quality<R: BufRead>(r: R, level: u8) -> std::io::Result<BrotliEncoder<R>> {
        use brotlic::{BrotliEncoderOptions, Quality};
        let quality = Quality::new(level).map_err(|err| std::io::Error::other(err.to_string()))?;
        let encoder = BrotliEncoderOptions::new()
            .quality(quality)
            .build()
            .map_err(|err| std::io::Error::other(err.to_string()))?;
        Ok(BrotliEncoder::with_encoder(encoder, r))
    }

    pub fn decoder<R: BufRead>(r: R) -> BrotliDecoder<R> {
        BrotliDecoder::new(r)
    }
}

#[cfg(all(not(feature = "brotli-c"), feature = "brotli-rust"))]
pub mod brotli {
    use std::io::Read;

    use brotli::{CompressorReader as BrotliEncoder, Decompressor as BrotliDecoder};

    pub fn encoder<R: Read>(r: R) -> BrotliEncoder<R> {
        BrotliEncoder::new(r, 8_096, 11, 22)
    }

    pub fn encoder_with_quality<R: Read>(r: R, level: u8) -> std::io::Result<BrotliEncoder<R>> {
        Ok(BrotliEncoder::new(r, 8_096, u32::from(level), 22))
    }

    pub fn decoder<R: Read>(r: R) -> BrotliDecoder<R> {
        BrotliDecoder::new(r, 8_096)
    }
}
