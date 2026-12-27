// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Token and comment scanning shared by TypeScript stripping and source maps.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokKind {
    Ident,
    Number,
    String,
    TemplateHead,   // `...${
    TemplateMiddle, // }...${
    TemplateTail,   // }...` or `...`
    Regex,
    Punct,
}

#[derive(Debug, Clone, Copy)]
pub struct Tok {
    pub kind: TokKind,
    pub start: usize,
    pub end: usize,
    pub line_break_before: bool,
}

fn is_id_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$' || b >= 0x80
}

fn is_id_continue(b: u8) -> bool {
    is_id_start(b) || b.is_ascii_digit()
}

pub fn prev_allows_regex(prev: Option<&Tok>, src: &str) -> bool {
    let Some(t) = prev else {
        return true;
    };
    let text = &src[t.start..t.end];
    match t.kind {
        TokKind::Ident => matches!(
            text,
            "return"
                | "throw"
                | "case"
                | "delete"
                | "void"
                | "typeof"
                | "yield"
                | "await"
                | "new"
                | "in"
                | "instanceof"
                | "of"
                | "else"
                | "do"
                | "export"
                | "default"
                | "extends"
                | "satisfies"
                | "as"
        ),
        TokKind::TemplateHead | TokKind::TemplateMiddle => true,
        TokKind::Punct => !matches!(text, ")" | "]" | "}" | "++" | "--"),
        TokKind::Number | TokKind::String | TokKind::TemplateTail | TokKind::Regex => false,
    }
}

pub fn tokenize(src: &str) -> Vec<Tok> {
    let mut tokens = Vec::new();
    scan(src, |token| tokens.push(token), |_| {});
    tokens
}

/// Source directives must be actual single-line comments. Track the last of
/// each kind without retaining a token vector for large JavaScript bundles.
pub fn parse_source_directives(source: &str) -> (String, String) {
    if !source.contains("sourceMappingURL=") && !source.contains("sourceURL=") {
        return Default::default();
    }
    let mut url = "";
    let mut map = "";
    scan(
        source,
        |_| {},
        |comment| {
            let Some(rest) = comment.strip_prefix(['#', '@']) else {
                return;
            };
            if !rest.starts_with([' ', '\t']) {
                return;
            }
            let Some((name, value)) = rest.trim_start().split_once('=') else {
                return;
            };
            let value = value.trim();
            let value = if value.contains(char::is_whitespace) {
                ""
            } else {
                value
            };
            match name {
                "sourceURL" => url = value,
                "sourceMappingURL" => map = value,
                _ => {},
            }
        },
    );
    (url.to_owned(), map.to_owned())
}

fn scan<'a>(src: &'a str, mut emit: impl FnMut(Tok), mut comment: impl FnMut(&'a str)) {
    let b = src.as_bytes();
    let len = b.len();
    let mut i = 0;
    let mut previous = None;
    let mut push = |prev: &mut Option<Tok>, tok| {
        *prev = Some(tok);
        emit(tok);
    };
    let mut line_break = false;
    // Stack tracking nested `${ ... }` template interpolation brace depth.
    let mut template_brace_stack: Vec<usize> = Vec::new();
    let mut current_brace_depth = 0usize;

    if src.starts_with("#!") {
        while i < len && b[i] != b'\n' {
            i += 1;
        }
    }

    while i < len {
        let ch = b[i];

        if ch == b'\n' || ch == b'\r' {
            line_break = true;
            i += 1;
            continue;
        }
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // Comments
        if ch == b'/' && i + 1 < len {
            if b[i + 1] == b'/' {
                i += 2;
                let start = i;
                while i < len
                    && !matches!(b[i], b'\n' | b'\r')
                    && !matches!(b.get(i..i + 3), Some([0xe2, 0x80, 0xa8 | 0xa9]))
                {
                    i += 1;
                }
                comment(&src[start..i]);
                continue;
            }
            if b[i + 1] == b'*' {
                i += 2;
                while i + 1 < len && !(b[i] == b'*' && b[i + 1] == b'/') {
                    if b[i] == b'\n' {
                        line_break = true;
                    }
                    i += 1;
                }
                i = (i + 2).min(len);
                continue;
            }
        }

        // Strings
        if ch == b'\'' || ch == b'"' {
            let start = i;
            let quote = ch;
            i += 1;
            while i < len {
                if b[i] == b'\\' {
                    i = (i + 2).min(len);
                } else if b[i] == quote {
                    i += 1;
                    break;
                } else {
                    if b[i] == b'\n' {
                        line_break = true;
                    }
                    i += 1;
                }
            }
            push(
                &mut previous,
                Tok {
                    kind: TokKind::String,
                    start,
                    end: i,
                    line_break_before: line_break,
                },
            );
            line_break = false;
            continue;
        }

        // Template literal start
        if ch == b'`' {
            let start = i;
            i += 1;
            let mut is_head = false;
            while i < len {
                if b[i] == b'\\' {
                    i = (i + 2).min(len);
                } else if b[i] == b'$' && i + 1 < len && b[i + 1] == b'{' {
                    i += 2;
                    is_head = true;
                    template_brace_stack.push(current_brace_depth);
                    break;
                } else if b[i] == b'`' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            push(
                &mut previous,
                Tok {
                    kind: if is_head {
                        TokKind::TemplateHead
                    } else {
                        TokKind::TemplateTail
                    },
                    start,
                    end: i,
                    line_break_before: line_break,
                },
            );
            line_break = false;
            continue;
        }

        // Closing brace that may resume a template literal
        if ch == b'}' {
            if let Some(&saved_depth) = template_brace_stack.last() {
                if current_brace_depth == saved_depth {
                    template_brace_stack.pop();
                    let start = i;
                    i += 1;
                    let mut is_middle = false;
                    while i < len {
                        if b[i] == b'\\' {
                            i = (i + 2).min(len);
                        } else if b[i] == b'$' && i + 1 < len && b[i + 1] == b'{' {
                            i += 2;
                            is_middle = true;
                            template_brace_stack.push(current_brace_depth);
                            break;
                        } else if b[i] == b'`' {
                            i += 1;
                            break;
                        } else {
                            i += 1;
                        }
                    }
                    push(
                        &mut previous,
                        Tok {
                            kind: if is_middle {
                                TokKind::TemplateMiddle
                            } else {
                                TokKind::TemplateTail
                            },
                            start,
                            end: i,
                            line_break_before: line_break,
                        },
                    );
                    line_break = false;
                    continue;
                }
            }
            current_brace_depth = current_brace_depth.saturating_sub(1);
            let start = i;
            i += 1;
            push(
                &mut previous,
                Tok {
                    kind: TokKind::Punct,
                    start,
                    end: i,
                    line_break_before: line_break,
                },
            );
            line_break = false;
            continue;
        }

        if ch == b'{' {
            current_brace_depth += 1;
        }

        // RegExp literal
        if ch == b'/' && prev_allows_regex(previous.as_ref(), src) {
            let start = i;
            i += 1;
            let mut in_class = false;
            while i < len {
                if b[i] == b'\\' {
                    i = (i + 2).min(len);
                } else if b[i] == b'[' {
                    in_class = true;
                    i += 1;
                } else if b[i] == b']' {
                    in_class = false;
                    i += 1;
                } else if b[i] == b'/' && !in_class {
                    i += 1;
                    while i < len && b[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    break;
                } else if b[i] == b'\n' {
                    break;
                } else {
                    i += 1;
                }
            }
            push(
                &mut previous,
                Tok {
                    kind: TokKind::Regex,
                    start,
                    end: i,
                    line_break_before: line_break,
                },
            );
            line_break = false;
            continue;
        }

        // Identifier / keyword (including `#private`)
        if is_id_start(ch) || (ch == b'#' && i + 1 < len && is_id_start(b[i + 1])) {
            let start = i;
            i += 1;
            while i < len && is_id_continue(b[i]) {
                i += 1;
            }
            push(
                &mut previous,
                Tok {
                    kind: TokKind::Ident,
                    start,
                    end: i,
                    line_break_before: line_break,
                },
            );
            line_break = false;
            continue;
        }

        // Numbers
        if ch.is_ascii_digit() || (ch == b'.' && i + 1 < len && b[i + 1].is_ascii_digit()) {
            let start = i;
            i += 1;
            while i < len
                && (b[i].is_ascii_alphanumeric()
                    || b[i] == b'_'
                    || b[i] == b'.'
                    || ((b[i] == b'+' || b[i] == b'-') && (b[i - 1] == b'e' || b[i - 1] == b'E')))
            {
                i += 1;
            }
            push(
                &mut previous,
                Tok {
                    kind: TokKind::Number,
                    start,
                    end: i,
                    line_break_before: line_break,
                },
            );
            line_break = false;
            continue;
        }

        // Multi-char punctuators
        let start = i;
        let rest = &b[i..];
        let step = if rest.starts_with(b"...")
            || rest.starts_with(b"===")
            || rest.starts_with(b"!==")
            || rest.starts_with(b">>>")
            || rest.starts_with(b"**=")
            || rest.starts_with(b"<<=")
            || rest.starts_with(b">>=")
            || rest.starts_with(b"&&=")
            || rest.starts_with(b"||=")
            || rest.starts_with(b"??=")
        {
            3
        } else if rest.len() >= 2
            && matches!(
                &rest[..2],
                b"=>"
                    | b"=="
                    | b"!="
                    | b"<="
                    | b">="
                    | b"++"
                    | b"--"
                    | b"&&"
                    | b"||"
                    | b"??"
                    | b"?."
                    | b"**"
                    | b"<<"
                    | b">>"
                    | b"+="
                    | b"-="
                    | b"*="
                    | b"/="
                    | b"%="
                    | b"&="
                    | b"|="
                    | b"^="
            )
        {
            2
        } else {
            1
        };
        i += step;
        push(
            &mut previous,
            Tok {
                kind: TokKind::Punct,
                start,
                end: i,
                line_break_before: line_break,
            },
        );
        line_break = false;
    }
}
