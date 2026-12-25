// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Pull a single output buffer at a time. A tiny input can fill many buffers
//! even after the decoder has consumed its last input byte.
use std::io;

#[cfg(not(feature = "brotli-c"))]
use brotli::{BrotliDecompressStream, BrotliResult, BrotliState, HeapAlloc, HuffmanCode};

pub struct BrotliDecoder {
    #[cfg(feature = "brotli-c")]
    decoder: brotlic::BrotliDecoder,
    #[cfg(not(feature = "brotli-c"))]
    decoder: BrotliState<HeapAlloc<u8>, HeapAlloc<u32>, HeapAlloc<HuffmanCode>>,
    #[cfg(not(feature = "brotli-c"))]
    total_out: usize,
    input: Vec<u8>,
    offset: usize,
    pub(crate) more_output: bool,
    pub(crate) finished: bool,
}

impl BrotliDecoder {
    pub(crate) fn new() -> Self {
        Self {
            #[cfg(feature = "brotli-c")]
            decoder: brotlic::BrotliDecoder::new(),
            #[cfg(not(feature = "brotli-c"))]
            decoder: BrotliState::new(
                HeapAlloc::default(),
                HeapAlloc::default(),
                HeapAlloc::default(),
            ),
            #[cfg(not(feature = "brotli-c"))]
            total_out: 0,
            input: Vec::new(),
            offset: 0,
            more_output: false,
            finished: false,
        }
    }

    pub(crate) fn step(
        &mut self,
        input: Option<Vec<u8>>,
        size: usize,
        bytes_in: &mut u64,
    ) -> io::Result<Vec<u8>> {
        if self.finished {
            return Ok(Vec::new());
        }
        if let Some(chunk) = input {
            if self.more_output {
                return Err(io::Error::other("Brotli decoder still has pending output"));
            }
            self.input = chunk;
            self.offset = 0;
        }
        let mut output = vec![0; size];
        let start = self.offset;
        #[cfg(feature = "brotli-c")]
        {
            use brotlic::decode::DecoderInfo;
            let result = self.decoder.decompress(&self.input[start..], &mut output)?;
            self.offset += result.bytes_read;
            self.more_output = result.info == DecoderInfo::NeedsMoreOutput;
            self.finished = result.info == DecoderInfo::Finished;
            output.truncate(result.bytes_written);
        }
        #[cfg(not(feature = "brotli-c"))]
        {
            let mut available_in = self.input.len() - start;
            let mut available_out = output.len();
            let mut written = 0;
            let result = BrotliDecompressStream(
                &mut available_in,
                &mut self.offset,
                &self.input,
                &mut available_out,
                &mut written,
                &mut output,
                &mut self.total_out,
                &mut self.decoder,
            );
            match result {
                BrotliResult::ResultFailure => return Err(io::ErrorKind::InvalidData.into()),
                BrotliResult::ResultSuccess => self.finished = true,
                BrotliResult::NeedsMoreInput | BrotliResult::NeedsMoreOutput => {},
            }
            self.more_output = matches!(result, BrotliResult::NeedsMoreOutput);
            output.truncate(written);
        }
        *bytes_in += (self.offset - start) as u64;
        if !self.more_output || self.offset == self.input.len() {
            self.input = Vec::new();
            self.offset = 0;
        }
        Ok(output)
    }
}
