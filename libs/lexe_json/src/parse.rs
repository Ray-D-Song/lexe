// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use lexe_utils::bytes::ObjectBytes;
use rquickjs::{
    object::Property, Array, Ctx, Error, Exception, IntoJs, Null, Object, Result, Value,
};
use simd_json::{Node, StaticNode};

// A multi-MiB document can require tens of MiB of tape alongside the JS objects.
pub(super) const LARGE_JSON: usize = 8 * 1024 * 1024;

fn needs_engine(input: &[u8]) -> bool {
    // An overflowing integer has at least 309 decimal digits, hence at
    // least one full aligned 128-byte block of digits. Checking blocks
    // lets ordinary documents skip most bytes after the first separator.
    if input.len() >= 309
        && input
            .chunks_exact(128)
            .any(|c| c.iter().all(u8::is_ascii_digit))
    {
        return true;
    }
    // Very large positive exponents are valid JSON. The engine converts
    // them to infinity, while simd-json may reject them as out of range.
    if memchr::memchr2_iter(b'e', b'E', input).any(|i| {
        i > 0
            && input[i - 1].is_ascii_digit()
            && matches!(input.get(i + 1), Some(b'+' | b'0'..=b'9'))
    }) {
        return true;
    }
    memchr::memchr3_iter(0, b'-', b'\\', input).any(|i| match input[i] {
        0 => true,
        b'-' => {
            input.get(i + 1) == Some(&b'0') && !input.get(i + 2).is_some_and(u8::is_ascii_digit)
        },
        _ => matches!(input.get(i + 1..i + 3), Some(b"ud" | b"uD")),
    })
}

pub fn json_parse_string<'js>(ctx: Ctx<'js>, bytes: ObjectBytes<'js>) -> Result<Value<'js>> {
    json_parse(&ctx, bytes.into_bytes(&ctx)?)
}

pub fn json_parse<'js, T: Into<Vec<u8>>>(ctx: &Ctx<'js>, json: T) -> Result<Value<'js>> {
    let mut json: Vec<u8> = json.into();
    // simd-json folds integer -0 into 0 and its strings must be valid UTF-8.
    // Use the engine for signed zero and escaped UTF-16 surrogates. The source
    // must still be intact here: to_tape unescapes strings in place.
    if json.len() >= LARGE_JSON || needs_engine(&json) {
        // QuickJS builds the result directly, without an intermediate simd-json tape.
        return ctx.json_parse(json).map_err(|err| match err {
            // rquickjs checks for interior NULs before calling the parser.
            Error::InvalidString(_) => Exception::throw_syntax(ctx, "Unexpected NUL in JSON"),
            other => other,
        });
    }
    let tape = match simd_json::to_tape(&mut json) {
        Ok(tape) => tape,
        Err(err) => {
            // A malformed object key or a leading zero can be diagnosed
            // unambiguously from the untouched ASCII prefix. Avoid printing
            // document contents for these common failures.
            let ws = |c: &u8| matches!(*c, b' ' | b'\r' | b'\n' | b'\t');
            let start = json.iter().position(|c| !ws(c)).unwrap_or(json.len());
            let first = &json[start..];
            let position = if first.first() == Some(&b'{') {
                let key = first[1..]
                    .iter()
                    .position(|c| !ws(c))
                    .map_or(json.len(), |i| start + 1 + i);
                (!matches!(json.get(key), Some(b'"' | b'}')))
                    .then_some((key, "Expected property name or '}'"))
            } else {
                let digits = first.strip_prefix(b"-").unwrap_or(first);
                (digits.first() == Some(&b'0') && digits.get(1).is_some_and(u8::is_ascii_digit))
                    .then_some((json.len() - digits.len() + 1, "Unexpected number"))
            };
            if let Some((at, reason)) = position {
                let mut row = 1;
                let mut col = 1;
                for (idx, b) in json[..at].iter().enumerate() {
                    match *b {
                        b'\r' => {
                            row += 1;
                            col = 1;
                        },
                        b'\n' => {
                            if idx == 0 || json[idx - 1] != b'\r' {
                                row += 1;
                            }
                            col = 1;
                        },
                        _ => col += 1,
                    }
                }
                return Err(Exception::throw_syntax(
                    ctx,
                    &format!("{reason} in JSON at position {at} (line {row} column {col})"),
                ));
            }
            let mut itoa = itoa::Buffer::new();
            let mut error_msg = String::with_capacity(256);
            let json_length = json.len();
            if json_length < 128 {
                error_msg.reserve(json_length);
                error_msg.push('\"');
                error_msg.push_str(&std::string::String::from_utf8_lossy(&json));
                error_msg.push_str("\" ");
            }

            error_msg.push_str("not valid JSON at index ");
            error_msg.push_str(itoa.format(err.index()));
            if let Some(char) = err.character() {
                error_msg.push_str(" ('");
                error_msg.push(char);
                error_msg.push_str("')");
            }
            return Err(Exception::throw_syntax(ctx, &error_msg));
        },
    };
    build_value(ctx, &tape.0)
}

#[inline(always)]
fn static_node_to_value<'js>(ctx: &Ctx<'js>, node: StaticNode) -> Result<Value<'js>> {
    match node {
        StaticNode::I64(value) => value.into_js(ctx),
        StaticNode::U64(value) => value.into_js(ctx),
        StaticNode::F64(value) => value.into_js(ctx),
        StaticNode::Bool(value) => value.into_js(ctx),
        StaticNode::Null => Null.into_js(ctx),
    }
}

// Read the tape iteratively. Valid nested JSON must not overflow the Rust
// stack. Only unfinished containers require additional storage.
fn build_value<'js>(ctx: &Ctx<'js>, tape: &[Node]) -> Result<Value<'js>> {
    enum Parent<'js> {
        Object(Object<'js>, usize),
        Array(Array<'js>, usize, usize),
    }
    let invalid = || Exception::throw_syntax(ctx, "Invalid JSON");
    let mut nodes = tape.iter();
    let mut parents = Vec::new();
    let mut root = None;
    loop {
        let key = if matches!(parents.last(), Some(Parent::Object(..))) {
            let Some(Node::String(k)) = nodes.next() else {
                return Err(invalid());
            };
            Some(*k)
        } else {
            None
        };
        let mut child = None;
        let value = match *nodes.next().ok_or_else(invalid)? {
            Node::String(s) => s.into_js(ctx)?,
            Node::Static(node) => static_node_to_value(ctx, node)?,
            Node::Object { len, .. } => {
                let obj = Object::new(ctx.clone())?;
                if len > 0 {
                    child = Some(Parent::Object(obj.clone(), len));
                }
                obj.into_value()
            },
            Node::Array { len, .. } => {
                let array = Array::new(ctx.clone())?;
                if len > 0 {
                    child = Some(Parent::Array(array.clone(), 0, len));
                }
                array.into_value()
            },
        };
        let parent_complete = match parents.last_mut() {
            Some(Parent::Object(object, remaining)) => {
                object.prop(
                    key.ok_or_else(invalid)?,
                    Property::from(value).enumerable().writable().configurable(),
                )?;
                *remaining -= 1;
                *remaining == 0
            },
            Some(Parent::Array(array, index, len)) => {
                array.set(*index, value)?;
                *index += 1;
                *index == *len
            },
            None => {
                root = Some(value);
                false
            },
        };
        if parent_complete {
            parents.pop();
        }
        if let Some(container) = child {
            parents.push(container);
        }
        if parents.is_empty() {
            return root.ok_or_else(invalid);
        }
    }
}
