// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#![cfg_attr(rust_nightly, feature(iter_array_chunks))]
mod incremental;
mod node;

pub use incremental::IncrementalDecoder;
pub use node::{DecodedText, NodeEncoding};

use std::borrow::Cow;

use hex_simd::AsciiCase;

#[derive(Clone, PartialEq)]
pub enum Encoder {
    Hex,
    Base64,
    Windows1252,
    Utf8,
    Utf16le,
    Utf16be,
    Whatwg(&'static encoding_rs::Encoding),
}

const ENCODING_MAP: phf::Map<&'static str, Encoder> = phf::phf_map! {
    "hex" => Encoder::Hex,
    "base64" => Encoder::Base64,
    "unicode-1-1-utf-8" => Encoder::Utf8,
    "unicode11utf8" => Encoder::Utf8,
    "unicode20utf8" => Encoder::Utf8,
    "utf-8" => Encoder::Utf8,
    "utf8" => Encoder::Utf8,
    "x-unicode20utf8" => Encoder::Utf8,
    "csunicode" => Encoder::Utf16le,
    "iso-10646-ucs-2" => Encoder::Utf16le,
    "ucs-2" => Encoder::Utf16le,
    "ucs2" => Encoder::Utf16le,
    "unicode" => Encoder::Utf16le,
    "unicodefeff" => Encoder::Utf16le,
    "utf-16" => Encoder::Utf16le,
    "utf-16le" => Encoder::Utf16le,
    "utf16le" => Encoder::Utf16le,
    "unicodefffe" => Encoder::Utf16be,
    "utf-16be" => Encoder::Utf16be,
    "ansi_x3.4-1968" => Encoder::Windows1252,
    "ascii" => Encoder::Windows1252,
    "cp1252" => Encoder::Windows1252,
    "cp819" => Encoder::Windows1252,
    "csisolatin1" => Encoder::Windows1252,
    "ibm819" => Encoder::Windows1252,
    "iso-8859-1" => Encoder::Windows1252,
    "iso-ir-100" => Encoder::Windows1252,
    "iso8859-1" => Encoder::Windows1252,
    "iso88591" => Encoder::Windows1252,
    "iso_8859-1" => Encoder::Windows1252,
    "iso_8859-1:1987" => Encoder::Windows1252,
    "l1" => Encoder::Windows1252,
    "latin1" => Encoder::Windows1252,
    "us-ascii" => Encoder::Windows1252,
    "windows-1252" => Encoder::Windows1252,
    "x-cp1252" => Encoder::Windows1252,
};

impl Encoder {
    pub fn from_optional_str(encoding: Option<&str>) -> Result<Self, String> {
        match encoding {
            Some(label) if !label.is_empty() => Self::from_str(label),
            _ => Ok(Self::Utf8),
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(encoding: &str) -> Result<Self, String> {
        let lower = encoding.trim_ascii().to_ascii_lowercase();
        if let Some(found) = ENCODING_MAP.get(lower.as_str()) {
            return Ok(found.clone());
        }
        Self::from_label(encoding)
            .ok_or_else(|| ["The \"", encoding, "\" encoding is not supported"].concat())
    }

    /// Look up a WHATWG label without accepting Node Buffer aliases such as
    /// "ucs2" or "utf16le". Web decoders must reject replacement labels.
    pub fn from_label(label: &str) -> Option<Self> {
        let encoding = encoding_rs::Encoding::for_label(label.as_bytes())?;
        Some(match encoding {
            e if e == encoding_rs::UTF_8 => Self::Utf8,
            e if e == encoding_rs::UTF_16LE => Self::Utf16le,
            e if e == encoding_rs::UTF_16BE => Self::Utf16be,
            e if e == encoding_rs::WINDOWS_1252 => Self::Windows1252,
            other => Self::Whatwg(other),
        })
    }

    pub fn encode_to_string(&self, bytes: &[u8], lossy: bool) -> Result<String, String> {
        match self {
            Self::Hex => Ok(bytes_to_hex_string(bytes)),
            Self::Base64 => Ok(bytes_to_b64_string(bytes)),
            Self::Utf8 => bytes_to_utf8_string(bytes, lossy),
            Self::Windows1252 => Ok(bytes_to_windows1252_string(bytes)),
            Self::Utf16le => bytes_to_utf16_string(bytes, Endian::Little, lossy),
            Self::Utf16be => bytes_to_utf16_string(bytes, Endian::Big, lossy),
            Self::Whatwg(enc) => {
                let mut dec = enc.new_decoder_without_bom_handling();
                incremental::decode_whatwg_with_decoder(&mut dec, bytes, lossy, true)
            },
        }
    }

    #[allow(dead_code)]
    pub fn encode(&self, bytes: &[u8]) -> Result<Vec<u8>, String> {
        match self {
            Self::Hex => Ok(bytes_to_hex(bytes)),
            Self::Base64 => Ok(bytes_to_b64(bytes)),
            Self::Utf8 | Self::Windows1252 | Self::Utf16le | Self::Utf16be | Self::Whatwg(_) => {
                Ok(bytes.to_vec())
            },
        }
    }

    pub fn decode<'a, T: Into<Cow<'a, [u8]>>>(&self, bytes: T) -> Result<Vec<u8>, String> {
        match self {
            Self::Hex => bytes_from_hex(bytes),
            Self::Base64 => bytes_from_b64(bytes),
            Self::Utf8 | Self::Windows1252 | Self::Utf16le | Self::Utf16be | Self::Whatwg(_) => {
                Ok(bytes.into().into())
            },
        }
    }

    pub fn decode_from_string(&self, string: String) -> Result<Vec<u8>, String> {
        match self {
            Self::Hex => bytes_from_hex(string.into_bytes()),
            Self::Base64 => bytes_from_b64(string.into_bytes()),
            Self::Utf8 | Self::Windows1252 => Ok(string.into_bytes()),
            Self::Utf16le => Ok(string
                .encode_utf16()
                .flat_map(|utf16| utf16.to_le_bytes())
                .collect::<Vec<u8>>()),
            Self::Utf16be => Ok(string
                .encode_utf16()
                .flat_map(|utf16| utf16.to_be_bytes())
                .collect::<Vec<u8>>()),
            Self::Whatwg(enc) => Ok(enc.encode(&string).0.into_owned()),
        }
    }

    pub fn as_label(&self) -> &str {
        match self {
            Self::Hex => "hex",
            Self::Base64 => "base64",
            Self::Windows1252 => "windows-1252",
            Self::Utf8 => "utf-8",
            Self::Utf16le => "utf-16le",
            Self::Utf16be => "utf-16be",
            Self::Whatwg(enc) => whatwg_canonical_label(enc),
        }
    }
}

pub(crate) fn whatwg_canonical_label(enc: &'static encoding_rs::Encoding) -> &'static str {
    match enc {
        e if e == encoding_rs::BIG5 => "big5",
        e if e == encoding_rs::EUC_JP => "euc-jp",
        e if e == encoding_rs::EUC_KR => "euc-kr",
        e if e == encoding_rs::GB18030 => "gb18030",
        e if e == encoding_rs::GBK => "gbk",
        e if e == encoding_rs::IBM866 => "ibm866",
        e if e == encoding_rs::ISO_2022_JP => "iso-2022-jp",
        e if e == encoding_rs::ISO_8859_2 => "iso-8859-2",
        e if e == encoding_rs::ISO_8859_3 => "iso-8859-3",
        e if e == encoding_rs::ISO_8859_4 => "iso-8859-4",
        e if e == encoding_rs::ISO_8859_5 => "iso-8859-5",
        e if e == encoding_rs::ISO_8859_6 => "iso-8859-6",
        e if e == encoding_rs::ISO_8859_7 => "iso-8859-7",
        e if e == encoding_rs::ISO_8859_8 => "iso-8859-8",
        e if e == encoding_rs::ISO_8859_8_I => "iso-8859-8-i",
        e if e == encoding_rs::ISO_8859_10 => "iso-8859-10",
        e if e == encoding_rs::ISO_8859_13 => "iso-8859-13",
        e if e == encoding_rs::ISO_8859_14 => "iso-8859-14",
        e if e == encoding_rs::ISO_8859_15 => "iso-8859-15",
        e if e == encoding_rs::ISO_8859_16 => "iso-8859-16",
        e if e == encoding_rs::KOI8_R => "koi8-r",
        e if e == encoding_rs::KOI8_U => "koi8-u",
        e if e == encoding_rs::MACINTOSH => "macintosh",
        e if e == encoding_rs::REPLACEMENT => "replacement",
        e if e == encoding_rs::SHIFT_JIS => "shift_jis",
        e if e == encoding_rs::WINDOWS_874 => "windows-874",
        e if e == encoding_rs::WINDOWS_1250 => "windows-1250",
        e if e == encoding_rs::WINDOWS_1251 => "windows-1251",
        e if e == encoding_rs::WINDOWS_1252 => "windows-1252",
        e if e == encoding_rs::WINDOWS_1253 => "windows-1253",
        e if e == encoding_rs::WINDOWS_1254 => "windows-1254",
        e if e == encoding_rs::WINDOWS_1255 => "windows-1255",
        e if e == encoding_rs::WINDOWS_1256 => "windows-1256",
        e if e == encoding_rs::WINDOWS_1257 => "windows-1257",
        e if e == encoding_rs::WINDOWS_1258 => "windows-1258",
        e if e == encoding_rs::X_MAC_CYRILLIC => "x-mac-cyrillic",
        e if e == encoding_rs::X_USER_DEFINED => "x-user-defined",
        e if e == encoding_rs::UTF_8 => "utf-8",
        e if e == encoding_rs::UTF_16LE => "utf-16le",
        e if e == encoding_rs::UTF_16BE => "utf-16be",
        other => other.name(),
    }
}

pub fn bytes_to_hex(bytes: &[u8]) -> Vec<u8> {
    hex_simd::encode_type(bytes, AsciiCase::Lower)
}

pub fn bytes_from_hex<'a, T: Into<Cow<'a, [u8]>>>(hex_bytes: T) -> Result<Vec<u8>, String> {
    hex_simd::decode_to_vec(hex_bytes.into()).map_err(|err| err.to_string())
}

pub fn bytes_from_b64<'a, T: Into<Cow<'a, [u8]>>>(base64_bytes: T) -> Result<Vec<u8>, String> {
    let bytes: Cow<'a, [u8]> = base64_bytes.into();

    //need to collect since memchr2_iter is borrowing bytes. This is fine since we're unlikely to contain url safe base64
    let url_safe_byte_positions: Vec<usize> = memchr::memchr2_iter(b'-', b'_', &bytes).collect();

    if url_safe_byte_positions.is_empty() {
        return base64_simd::forgiving_decode_to_vec(&bytes).map_err(|e| e.to_string());
    }

    //doesn't allocate for already owned data
    let mut bytes = bytes.into_owned();
    for pos in url_safe_byte_positions {
        bytes[pos] = match bytes[pos] {
            b'-' => b'+',
            b'_' => b'/',
            _ => unreachable!(),
        };
    }
    base64_simd::forgiving_decode_to_vec(&bytes).map_err(|e| e.to_string())
}

pub fn bytes_to_b64_string(bytes: &[u8]) -> String {
    base64_simd::STANDARD.encode_to_string(bytes)
}

pub fn bytes_to_b64_url_safe_string(bytes: &[u8]) -> String {
    base64_simd::URL_SAFE_NO_PAD.encode_to_string(bytes)
}

pub fn bytes_from_b64_url_safe(bytes: &[u8]) -> Result<Vec<u8>, String> {
    base64_simd::URL_SAFE_NO_PAD
        .decode_to_vec(bytes)
        .map_err(|e| e.to_string())
}

pub fn bytes_to_b64(bytes: &[u8]) -> Vec<u8> {
    base64_simd::STANDARD.encode_type(bytes)
}

pub fn bytes_to_hex_string(bytes: &[u8]) -> String {
    hex_simd::encode_to_string(bytes, AsciiCase::Lower)
}

const WINDOWS_1252_80_9F: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

pub fn bytes_to_windows1252_string(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            0x00..=0x7F => out.push(b as char),
            0x80..=0x9F => out.push(WINDOWS_1252_80_9F[(b - 0x80) as usize]),
            0xA0..=0xFF => out.push(char::from(b)),
        }
    }
    out
}

pub fn bytes_to_utf8_string(bytes: &[u8], lossy: bool) -> Result<String, String> {
    if lossy {
        Ok(String::from_utf8_lossy(bytes).to_string())
    } else {
        String::from_utf8(bytes.to_vec()).map_err(|e| e.to_string())
    }
}

#[derive(Clone, Copy)]
pub enum Endian {
    Little,
    Big,
}

pub fn bytes_to_utf16_string(bytes: &[u8], endian: Endian, lossy: bool) -> Result<String, String> {
    if !lossy && !bytes.len().is_multiple_of(2) {
        return Err("Input byte slice length must be even".to_string());
    }

    #[cfg(rust_nightly)]
    let data16: Vec<u16> = match endian {
        Endian::Little => bytes
            .iter()
            .copied()
            .array_chunks::<2>()
            .map(|chunk| u16::from_le_bytes(chunk))
            .collect(),
        Endian::Big => bytes
            .iter()
            .copied()
            .array_chunks::<2>()
            .map(|chunk| u16::from_be_bytes(chunk))
            .collect(),
    };

    #[cfg(not(rust_nightly))]
    let data16: Vec<u16> = match endian {
        Endian::Little => bytes
            .chunks_exact(2)
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .collect(),
        Endian::Big => bytes
            .chunks_exact(2)
            .map(|chunk| u16::from_be_bytes([chunk[0], chunk[1]]))
            .collect(),
    };

    if lossy {
        Ok(String::from_utf16_lossy(&data16))
    } else {
        String::from_utf16(&data16).map_err(|e| e.to_string())
    }
}
