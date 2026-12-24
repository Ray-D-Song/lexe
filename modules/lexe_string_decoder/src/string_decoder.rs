// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_buffer::{decode_to_js, ArrayBufferView};
use lexe_encoding::NodeEncoding;
use lexe_utils::{error::with_code, result::ResultExt};
use rquickjs::{function::Opt, CString, Ctx, Exception, FromJs, Result, Value};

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
