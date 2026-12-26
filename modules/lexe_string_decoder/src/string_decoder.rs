// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::collections::VecDeque;

use lexe_buffer::{decode_to_js, string_units, units_to_js, ArrayBufferView, Buffer};
use lexe_encoding::NodeEncoding;
use lexe_utils::{error::with_code, result::ResultExt};
use rquickjs::{
    function::Opt, CString, Coerced, Ctx, Exception, FromJs, IntoJs, Null, Result, Value,
};

/// Native readable streams own one decoder, shared by pull and flowing reads.
/// Allocate it only after setEncoding(). A partial unit is held until the next
/// chunk or EOF, so listeners never observe an empty or duplicate data event.
#[derive(Default)]
pub struct StreamDecoder(Option<Box<DecodedStream>>);

struct DecodedStream {
    decoder: StringDecoder,
    // read(n) counts JS string units, not input bytes. Only sized reads need
    // this queue. In particular, a single Base64 group can span four reads.
    units: VecDeque<u16>,
}

impl StreamDecoder {
    pub fn set<'js>(&mut self, ctx: Ctx<'js>, label: Opt<Option<CString<'js>>>) -> Result<()> {
        let decoder = StringDecoder::new(ctx, Opt(label.0.flatten()))?;
        if let Some(stream) = &mut self.0 {
            stream.decoder = decoder;
        } else {
            self.0 = Some(Box::new(DecodedStream {
                decoder,
                units: VecDeque::new(),
            }));
        }
        Ok(())
    }

    pub fn encoding(&self) -> Option<&'static str> {
        self.0.as_ref().map(|s| s.decoder.encoding())
    }

    pub fn has_pending(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|s| !s.units.is_empty() || !s.decoder.pending.is_empty())
    }

    pub fn buffered_units(&self) -> usize {
        self.0.as_ref().map_or(0, |s| s.units.len())
    }

    /// Node bounds readable high water marks at 1 GiB, including encoded reads.
    pub fn check_size(ctx: &Ctx<'_>, size: Option<usize>) -> Result<()> {
        if size.is_some_and(|n| n > 0x4000_0000) {
            return Err(with_code(
                ctx,
                Exception::throw_range(ctx, "The value of size must be <= 1 GiB"),
                "ERR_OUT_OF_RANGE",
            ));
        }
        Ok(())
    }

    pub fn read<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        bytes: Vec<u8>,
        eof: bool,
        size: Option<usize>,
    ) -> Result<Value<'js>> {
        let Some(stream) = &mut self.0 else {
            if bytes.is_empty() {
                return Ok(Null.into_value(ctx.clone()));
            }
            return Buffer(bytes).into_js(ctx);
        };

        let units = &mut stream.units;
        if !bytes.is_empty() || (eof && !stream.decoder.pending.is_empty()) {
            let text = stream.decoder.decode(ctx.clone(), &bytes, eof)?;
            if Coerced::<bool>::from_js(ctx, text.clone())?.0 {
                if size.is_none() && units.is_empty() {
                    return Ok(text);
                }
                units.extend(string_units(&rquickjs::String::from_value(text)?)?);
            }
        }
        let requested = size.unwrap_or(units.len());
        let available = requested.min(units.len());
        if available == 0 || (available < requested && !eof) {
            return Ok(Null.into_value(ctx.clone()));
        }
        let result = units_to_js(ctx, &units.make_contiguous()[..available])?;
        units.drain(..available);
        Ok(result)
    }
}

#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
#[rquickjs::class]
pub struct StringDecoder {
    #[qjs(skip_trace)]
    encoding: NodeEncoding,
    pending: Vec<u8>,
    #[qjs(skip_trace)]
    last_char: [u8; 4],
}

impl StringDecoder {
    // Only an incomplete trailing sequence is carried across writes. Decode
    // malformed bytes with the same replacement rules as Buffer.toString.
    fn pending_len(&self, bytes: &[u8]) -> usize {
        match self.encoding {
            NodeEncoding::Base64 | NodeEncoding::Base64Url => bytes.len() % 3,
            NodeEncoding::Utf16le => {
                // Finish the unit (or pair) started in the previous write
                // before considering a new trailing high surrogate.
                let completing = match self.pending.len() {
                    0 => 0,
                    1 => 2,
                    _ => 4,
                };
                if bytes.len() <= completing {
                    return if bytes.len() == completing {
                        0
                    } else {
                        bytes.len()
                    };
                }
                if bytes.len() % 2 != 0 {
                    return 1;
                }
                if matches!(bytes.last(), Some(0xd8..=0xdb)) {
                    2
                } else {
                    0
                }
            },
            NodeEncoding::Utf8 => {
                for (suffix, byte) in bytes.iter().rev().take(3).enumerate() {
                    let width = match byte {
                        0x80..=0xbf => continue,
                        0xc0..=0xdf => 2,
                        0xe0..=0xef => 3,
                        0xf0..=0xf7 => 4,
                        _ => return 0,
                    };
                    return if width > suffix + 1 { suffix + 1 } else { 0 };
                }
                0
            },
            _ => 0,
        }
    }

    fn decode<'js>(&mut self, ctx: Ctx<'js>, bytes: &[u8], finish: bool) -> Result<Value<'js>> {
        let joined;
        let input = if self.pending.is_empty() {
            bytes
        } else {
            joined = [self.pending.as_slice(), bytes].concat();
            &joined
        };
        let tail = if finish { 0 } else { self.pending_len(input) };
        let (prefix, pending) = input.split_at(input.len() - tail);
        if !self.pending.is_empty() {
            let filled = input.len().min(self.last_total());
            self.last_char[..filled].copy_from_slice(&input[..filled]);
        }
        self.last_char[..pending.len()].copy_from_slice(pending);
        self.pending.clear();
        self.pending.extend_from_slice(pending);
        // Return UTF-16 code units directly, including unmatched surrogates.
        decode_to_js(&ctx, self.encoding, prefix)
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl StringDecoder {
    #[qjs(constructor)]
    pub fn new(ctx: Ctx<'_>, encoding: Opt<CString<'_>>) -> Result<Self> {
        let label = encoding.0.as_ref().map(|e| e.as_str()).unwrap_or("utf8");
        let encoding = NodeEncoding::parse(if label.is_empty() { "utf8" } else { label })
            .ok_or_else(|| {
                with_code(
                    &ctx,
                    Exception::throw_type(&ctx, &format!("Unknown encoding: {label}")),
                    "ERR_UNKNOWN_ENCODING",
                )
            })?;
        Ok(Self {
            encoding,
            pending: Vec::new(),
            last_char: [0; 4],
        })
    }

    #[qjs(get)]
    pub fn encoding(&self) -> &'static str {
        match self.encoding {
            NodeEncoding::Utf8 => "utf8",
            NodeEncoding::Utf16le => "utf16le",
            NodeEncoding::Latin1 => "latin1",
            NodeEncoding::Ascii => "ascii",
            NodeEncoding::Base64 => "base64",
            NodeEncoding::Base64Url => "base64url",
            NodeEncoding::Hex => "hex",
        }
    }

    #[qjs(get)]
    pub fn last_total(&self) -> usize {
        let Some(first) = self.pending.first() else {
            return 0;
        };
        match self.encoding {
            NodeEncoding::Utf8 => first.leading_ones() as usize,
            NodeEncoding::Utf16le => {
                if self.pending.len() == 1 {
                    2
                } else {
                    4
                }
            },
            NodeEncoding::Base64 | NodeEncoding::Base64Url => 3,
            _ => 0,
        }
    }

    #[qjs(get)]
    pub fn last_need(&self) -> usize {
        self.last_total().saturating_sub(self.pending.len())
    }

    #[qjs(get)]
    pub fn last_char(&self) -> Vec<u8> {
        self.last_char.to_vec()
    }

    pub fn reset(&mut self) {
        self.pending.clear();
    }

    pub fn end<'js>(
        &mut self,
        ctx: Ctx<'js>,
        buffer: Opt<ArrayBufferView<'js>>,
    ) -> Result<Value<'js>> {
        let data = buffer
            .0
            .as_ref()
            .and_then(|b| b.as_bytes())
            .unwrap_or_default();
        self.decode(ctx, data, true)
    }

    pub fn write<'js>(&mut self, ctx: Ctx<'js>, buffer: Value<'js>) -> Result<Value<'js>> {
        if buffer.is_string() {
            return Ok(buffer);
        }
        let view = ArrayBufferView::from_js(&ctx, buffer)?;
        let data = view
            .as_bytes()
            .or_throw_msg(&ctx, "Buffer has already been used")?;
        self.decode(ctx, data, false)
    }
}
