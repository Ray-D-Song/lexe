//! Extensions specific to the HTTP/2 protocol.

use crate::hpack::BytesStr;

use bytes::Bytes;
use std::fmt;

/// Represents the `:protocol` pseudo-header used by
/// the [Extended CONNECT Protocol].
///
/// [Extended CONNECT Protocol]: https://datatracker.ietf.org/doc/html/rfc8441#section-4
#[derive(Clone, Eq, PartialEq)]
pub struct Protocol {
    value: BytesStr,
}

impl Protocol {
    /// Converts a static string to a protocol name.
    pub const fn from_static(value: &'static str) -> Self {
        Self {
            value: BytesStr::from_static(value),
        }
    }

    /// Returns a str representation of the header.
    pub fn as_str(&self) -> &str {
        self.value.as_str()
    }

    pub(crate) fn try_from(bytes: Bytes) -> Result<Self, std::str::Utf8Error> {
        Ok(Self {
            value: BytesStr::try_from(bytes)?,
        })
    }
}

impl<'a> From<&'a str> for Protocol {
    fn from(value: &'a str) -> Self {
        Self {
            value: BytesStr::from(value),
        }
    }
}

impl AsRef<[u8]> for Protocol {
    fn as_ref(&self) -> &[u8] {
        self.value.as_ref()
    }
}

impl fmt::Debug for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.value.fmt(f)
    }
}

/// Request pseudo-header order, retained for APIs that expose raw fields.
/// Each name fits in three bits and may occur at most once.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PseudoOrder(u16);

impl PseudoOrder {
    /// Record a request pseudo-header. Other names are ignored.
    pub fn push(&mut self, field: &str) {
        let tag = match field {
            ":method" => 1,
            ":scheme" => 2,
            ":authority" => 3,
            ":path" => 4,
            ":protocol" => 5,
            _ => return,
        };
        for shift in (0..15).step_by(3) {
            match (self.0 >> shift) & 7 {
                0 => { self.0 |= tag << shift; break; }
                prev if prev == tag => break,
                _ => {}
            }
        }
    }

    /// Iterate over the fields in transmission order.
    pub fn names(mut self) -> impl Iterator<Item = &'static str> {
        std::iter::from_fn(move || self.pop())
    }

    pub(crate) fn pop(&mut self) -> Option<&'static str> {
        let tag = self.0 & 7;
        self.0 >>= 3;
        Some(match tag {
            1 => ":method",
            2 => ":scheme",
            3 => ":authority",
            4 => ":path",
            5 => ":protocol",
            _ => return None,
        })
    }
}

/// Order for repeated HTTP/2 fields that would otherwise be grouped by
/// HeaderMap. No extra storage is allocated for ordinary requests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FieldOrder(Vec<http::HeaderName>);

impl FieldOrder {
    /// Record an ordered set of names, one for every value.
    pub fn new(names: Vec<http::HeaderName>) -> Self {
        Self(names)
    }

    pub(crate) fn track(&mut self, fields: &http::HeaderMap, key: &http::HeaderName) {
        if self.0.is_empty() {
            if !fields.contains_key(key) { return; }
            self.0.extend(fields.keys().cloned());
        }
        self.0.push(key.clone());
    }

    pub(crate) fn is_empty(&self) -> bool { self.0.is_empty() }

    /// Return the actual fields in wire order. Inconsistent metadata cannot
    /// add, remove or duplicate a value; it falls back to the map order.
    pub fn ordered<'a>(&'a self, map: &'a http::HeaderMap)
        -> Option<Vec<(&'a http::HeaderName, &'a http::HeaderValue)>>
    {
        if self.0.is_empty() || self.0.len() != map.len() { return None; }
        let mut values = std::collections::HashMap::new();
        let mut out = Vec::with_capacity(self.0.len());
        for key in &self.0 {
            let items = values.entry(key).or_insert_with(|| map.get_all(key).into_iter());
            out.push((key, items.next()?));
        }
        Some(out)
    }
}


/// Reserve a client stream ID, skipping unused lower IDs. A value that
/// would move the sequence backwards or change its parity is ignored.
#[derive(Clone, Copy, Debug)]
pub struct NextStreamId(pub u32);

/// Optional padding for outbound DATA and HEADERS frames.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Padding {
    /// Do not add padding.
    #[default]
    None,
    /// Align each frame to eight bytes including its header.
    Aligned,
    /// Use the maximum padding allowed by the frame and flow limits.
    Max,
}

impl Padding {
    /// Includes the one-octet pad length field.
    pub(crate) fn extra(self, payload: usize, available: usize) -> usize {
        std::cmp::min(available, match self {
            Self::None => 0,
            Self::Aligned => (8 - ((payload + 9) & 7)) & 7,
            Self::Max => 256,
        })
    }
}
