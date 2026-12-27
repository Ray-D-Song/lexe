// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#![allow(clippy::uninlined_format_args)]

use std::{
    collections::HashSet,
    io::{stderr, stdout, IsTerminal, Write},
    mem,
    ops::Deref,
    process::exit,
    slice,
    string::String,
};

use lexe_json::stringify::json_stringify;
use lexe_numbers::float_to_string;
use lexe_utils::{
    class::{get_class_name, CUSTOM_INSPECT_SYMBOL_DESCRIPTION},
    error::ErrorExtensions,
    hash,
    primordials::{BasePrimordials, Primordial},
};
use rquickjs::{
    atom::PredefinedAtom,
    function::This,
    object::Filter,
    prelude::Rest,
    promise::PromiseState,
    qjs, CatchResultExt, CaughtError, Coerced, Ctx,
    Error::{self},
    Function, IntoJs, Null, Object, Result, Symbol, Type, Value,
};

pub const NEWLINE: char = '\n';
pub const CARRIAGE_RETURN: char = '\r';
const SPACING: char = ' ';
const CIRCULAR: &str = "[Circular]";
pub const TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%.3fZ";

const DEFAULT_MAX_DEPTH: i64 = 3;
const DEFAULT_MAX_ARRAY_LENGTH: usize = 100;

/// Node prints at most this many bytes of a Buffer before eliding the rest
/// (`<Buffer 00 01 ... 30 more bytes>`).
const BUFFER_INSPECT_MAX_BYTES: usize = 50;

/// Read a JS Buffer's bytes. A Buffer surfaces as an array-like object here, so
/// indexed reads are the reliable route.
fn bytes_of_buffer(obj: &Object<'_>) -> Result<Vec<u8>> {
    let len: usize = obj.get::<_, u32>("length").unwrap_or(0) as usize;
    let mut out = Vec::with_capacity(len);
    for index in 0..len {
        out.push(obj.get::<_, u8>(index as u32).unwrap_or(0));
    }
    Ok(out)
}

fn inspect_max_bytes(ctx: &Ctx<'_>) -> usize {
    ctx.globals()
        .get::<_, Option<f64>>("__lexeInspectMaxBytes")
        .ok()
        .flatten()
        .map(|n| {
            if n.is_infinite() {
                usize::MAX
            } else {
                n.max(0.0).floor() as usize
            }
        })
        .unwrap_or(BUFFER_INSPECT_MAX_BYTES)
}

/// Node's Buffer inspect form: `<Buffer 00 01 ff>`, or `<Buffer >` when empty
/// (note the trailing space — Node emits it, and it must not be "tidied" away).
///
/// Beyond `INSPECT_MAX_BYTES` (default 50) the tail is replaced with
/// `... N more byte(s)`, singular for exactly one remaining byte.
fn format_buffer_inspect(bytes: &[u8], max_bytes: usize) -> String {
    let mut out = String::from("<Buffer ");
    let shown = bytes.len().min(max_bytes);
    for (index, byte) in bytes[..shown].iter().enumerate() {
        if index > 0 {
            out.push(SPACING);
        }
        out.push_str(&format!("{byte:02x}"));
    }
    let remaining = bytes.len() - shown;
    if remaining > 0 {
        out.push_str(" ... ");
        out.push_str(&remaining.to_string());
        out.push_str(if remaining == 1 {
            " more byte"
        } else {
            " more bytes"
        });
    }
    out.push('>');
    out
}

macro_rules! ascii_colors {
    ( $( $name:ident => $value:expr ),* ) => {
        #[derive(Debug, Clone, Copy)]
        pub enum Color {
            $(
                $name,
            )*
        }

        impl AsRef<str> for Color {
            fn as_ref(&self) -> &str {
                match self {
                    $(
                        Color::$name => concat!("\x1b[", stringify!($value), "m"),
                    )*
                }
            }
        }
    }
}

impl Color {
    #[inline(always)]
    fn push(self, value: &mut String) {
        value.push_str(self.as_ref())
    }

    #[inline(always)]
    fn reset(value: &mut String) {
        value.push_str(Color::RESET.as_ref())
    }
}

// Define the colors
ascii_colors!(
    RESET => 0,
    BOLD => 1,
    BLACK => 30,
    RED => 31,
    GREEN => 32,
    YELLOW => 33,
    BLUE => 34,
    MAGENTA => 35,
    CYAN => 36,
    WHITE => 37
);

#[derive(Clone)]
pub enum LogLevel {
    Trace = 0,
    Debug = 1,
    Info = 2,
    Warn = 4,
    Error = 8,
    Fatal = 16,
}

trait PushByte {
    fn push_byte(&mut self, byte: u8);
}

impl PushByte for String {
    fn push_byte(&mut self, byte: u8) {
        unsafe { self.as_mut_vec() }.push(byte);
    }
}

impl LogLevel {
    #[allow(clippy::inherent_to_string)]
    #[allow(dead_code)]
    pub fn to_string(&self) -> String {
        match self {
            LogLevel::Trace => String::from("TRACE"),
            LogLevel::Debug => String::from("DEBUG"),
            LogLevel::Info => String::from("INFO"),
            LogLevel::Warn => String::from("WARN"),
            LogLevel::Error => String::from("ERROR"),
            LogLevel::Fatal => String::from("FATAL"),
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s {
            "TRACE" => LogLevel::Trace,
            "DEBUG" => LogLevel::Debug,
            "INFO" => LogLevel::Info,
            "WARN" => LogLevel::Warn,
            "ERROR" => LogLevel::Error,
            "FATAL" => LogLevel::Fatal,
            _ => LogLevel::Info,
        }
    }
}

#[derive(Clone)]
pub enum SortedMode<'js> {
    Default,
    Custom(Function<'js>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GettersMode {
    All,
    Get,
    Set,
}

const DEFAULT_BREAK_LENGTH: usize = 80;

pub struct FormatOptions<'js> {
    pub color: bool,
    pub newline: bool,
    pub max_depth: Option<i64>,
    pub show_hidden: bool,
    pub max_array_length: Option<usize>,
    pub max_string_length: Option<usize>,
    pub compact: Option<bool>,
    pub sorted: Option<SortedMode<'js>>,
    pub custom_inspect: bool,
    pub show_proxy: bool,
    pub getters: Option<GettersMode>,
    pub numeric_separator: bool,
    pub break_length: Option<usize>,
    pub quote_root_string: bool,
    get_own_property_desc_fn: Function<'js>,
    number_function: Function<'js>,
    parse_float: Function<'js>,
    parse_int: Function<'js>,
    object_filter: Filter,
    custom_inspect_symbol: Symbol<'js>,
}

impl<'js> FormatOptions<'js> {
    pub fn new(ctx: &Ctx<'js>, color: bool, newline: bool) -> Result<Self> {
        let primordials = BasePrimordials::get(ctx)?;

        let get_own_property_desc_fn = primordials.function_get_own_property_descriptor.clone();

        let parse_float = primordials.function_parse_float.clone();
        let parse_int = primordials.function_parse_int.clone();

        let object_filter = Filter::new().private().string().symbol();

        let custom_inspect_symbol =
            Symbol::new_global(ctx.clone(), CUSTOM_INSPECT_SYMBOL_DESCRIPTION)?;
        let number_function = primordials.constructor_number.deref().clone();

        let options = FormatOptions {
            color,
            newline,
            max_depth: Some(DEFAULT_MAX_DEPTH),
            show_hidden: false,
            max_array_length: Some(DEFAULT_MAX_ARRAY_LENGTH),
            max_string_length: None,
            compact: None,
            sorted: None,
            custom_inspect: true,
            show_proxy: false,
            getters: None,
            numeric_separator: false,
            break_length: if newline {
                None
            } else {
                Some(DEFAULT_BREAK_LENGTH)
            },
            quote_root_string: false,
            object_filter,
            get_own_property_desc_fn,
            number_function,
            parse_float,
            parse_int,
            custom_inspect_symbol,
        };
        Ok(options)
    }

    pub fn from_js_options(
        ctx: &Ctx<'js>,
        default_color: bool,
        default_newline: bool,
        opts: Option<&Object<'js>>,
    ) -> Result<Self> {
        let mut out = Self::new(ctx, default_color, default_newline)?;
        let Some(obj) = opts else {
            return Ok(out);
        };

        if let Ok(Some(colors)) = obj.get::<_, Option<bool>>("colors") {
            out.color = colors;
        }

        if let Ok(depth_val) = obj.get::<_, Value<'js>>("depth") {
            if depth_val.is_null() {
                out.max_depth = None;
            } else if let Some(n) = depth_val.as_number() {
                if n.is_infinite() && n.is_sign_positive() {
                    out.max_depth = None;
                } else if n.is_finite() {
                    out.max_depth = Some(n.floor() as i64);
                }
            }
        }

        if let Ok(Some(show_hidden)) = obj.get::<_, Option<bool>>("showHidden") {
            out.show_hidden = show_hidden;
        }

        if let Ok(max_arr_val) = obj.get::<_, Value<'js>>("maxArrayLength") {
            if max_arr_val.is_null() {
                out.max_array_length = None;
            } else if let Some(n) = max_arr_val.as_number() {
                if n.is_infinite() && n.is_sign_positive() {
                    out.max_array_length = None;
                } else if n.is_finite() {
                    out.max_array_length = Some((n.max(0.0).floor()) as usize);
                }
            }
        }

        if let Ok(max_str_val) = obj.get::<_, Value<'js>>("maxStringLength") {
            if max_str_val.is_null() {
                out.max_string_length = None;
            } else if let Some(n) = max_str_val.as_number() {
                if n.is_infinite() && n.is_sign_positive() {
                    out.max_string_length = None;
                } else if n.is_finite() {
                    out.max_string_length = Some((n.max(0.0).floor()) as usize);
                }
            }
        }

        if let Ok(compact_val) = obj.get::<_, Value<'js>>("compact") {
            if let Some(b) = compact_val.as_bool() {
                out.compact = Some(b);
            } else if let Some(n) = compact_val.as_number() {
                if n == 0.0 {
                    out.compact = Some(false);
                }
            }
        }

        if let Ok(sorted_val) = obj.get::<_, Value<'js>>("sorted") {
            if let Some(f) = sorted_val.as_function() {
                out.sorted = Some(SortedMode::Custom(f.clone()));
            } else if sorted_val.as_bool() == Some(true) {
                out.sorted = Some(SortedMode::Default);
            }
        }

        if let Ok(Some(ci)) = obj.get::<_, Option<bool>>("customInspect") {
            out.custom_inspect = ci;
        }

        if let Ok(Some(sp)) = obj.get::<_, Option<bool>>("showProxy") {
            out.show_proxy = sp;
        }

        if let Ok(getters_val) = obj.get::<_, Value<'js>>("getters") {
            if getters_val.as_bool() == Some(true) {
                out.getters = Some(GettersMode::All);
            } else if let Some(s) = getters_val.as_string().and_then(|s| s.to_string().ok()) {
                out.getters = match s.as_str() {
                    "get" => Some(GettersMode::Get),
                    "set" => Some(GettersMode::Set),
                    _ => None,
                };
            }
        }

        if let Ok(Some(ns)) = obj.get::<_, Option<bool>>("numericSeparator") {
            out.numeric_separator = ns;
        }

        if let Ok(bl_val) = obj.get::<_, Value<'js>>("breakLength") {
            if let Some(n) = bl_val.as_number() {
                if n.is_infinite() && n.is_sign_positive() {
                    out.break_length = None;
                } else if n.is_finite() {
                    out.break_length = Some((n.max(0.0).floor()) as usize);
                }
            }
        }

        Ok(out)
    }
}

pub fn format_plain<'js>(ctx: Ctx<'js>, newline: bool, args: Rest<Value<'js>>) -> Result<String> {
    format_values(&ctx, args, false, newline)
}

pub fn format<'js>(ctx: &Ctx<'js>, newline: bool, args: Rest<Value<'js>>) -> Result<String> {
    format_values(ctx, args, stdout().is_terminal(), newline)
}

pub fn format_values<'js>(
    ctx: &Ctx<'js>,
    args: Rest<Value<'js>>,
    tty: bool,
    newline: bool,
) -> Result<String> {
    let mut result = String::with_capacity(64);
    let mut options = FormatOptions::new(ctx, tty, newline)?;
    build_formatted_string(&mut result, ctx, args, &mut options)?;
    Ok(result)
}

pub fn format_values_with_options<'js>(
    ctx: &Ctx<'js>,
    args: Rest<Value<'js>>,
    options: &mut FormatOptions<'js>,
) -> Result<String> {
    let mut result = String::with_capacity(64);
    build_formatted_string(&mut result, ctx, args, options)?;
    Ok(result)
}

pub fn format_inspect<'js>(
    _ctx: &Ctx<'js>,
    value: Value<'js>,
    options: &mut FormatOptions<'js>,
) -> Result<String> {
    let mut result = String::with_capacity(64);
    options.quote_root_string = true;
    format_raw(&mut result, value, options)?;
    Ok(result)
}

pub fn build_formatted_string<'js>(
    result: &mut String,
    ctx: &Ctx<'js>,
    args: Rest<Value<'js>>,
    options: &mut FormatOptions<'js>,
) -> Result<()> {
    let size = args.len();
    let mut iter = args.0.into_iter().enumerate().peekable();

    let current_filter = options.object_filter;
    let default_filter = Filter::default();

    while let Some((index, arg)) = iter.next() {
        if index == 0 && size > 1 {
            if let Some(str) = arg.as_string() {
                let str = str.to_string()?;

                //fast check for format any strings
                if str.find('%').is_none() {
                    format_raw_string(result, str, options);
                    continue;
                }
                let bytes = str.as_bytes();
                let mut i = 0;
                let len = bytes.len();
                let mut next_byte;
                let mut byte;
                while i < len {
                    byte = bytes[i];
                    if byte == b'%' && i + 1 < len {
                        next_byte = bytes[i + 1];
                        i += 1;
                        if iter.peek().is_some() {
                            i += 1;

                            let mut next_value = || unsafe { iter.next().unwrap_unchecked() }.1;

                            let value = match next_byte {
                                b's' => {
                                    let str = next_value().get::<Coerced<String>>()?;
                                    result.push_str(str.as_str());
                                    continue;
                                },
                                b'd' => options.number_function.call((next_value(),))?,
                                b'i' => options.parse_int.call((next_value(),))?,
                                b'f' => options.parse_float.call((next_value(),))?,
                                b'j' => {
                                    result.push_str(
                                        &json_stringify(ctx, next_value())?
                                            .unwrap_or("undefined".into()),
                                    );
                                    continue;
                                },
                                b'O' => {
                                    options.object_filter = default_filter;
                                    next_value()
                                },
                                b'o' => next_value(),
                                b'c' => {
                                    // CSS is ignored
                                    continue;
                                },
                                b'%' => {
                                    result.push_byte(byte);
                                    continue;
                                },
                                _ => {
                                    result.push_byte(byte);
                                    result.push_byte(next_byte);
                                    continue;
                                },
                            };
                            options.color = false;

                            format_raw(result, value, options)?;
                            options.object_filter = current_filter;
                            continue;
                        }
                        result.push_byte(byte);
                        result.push_byte(next_byte);
                    } else {
                        result.push_byte(byte);
                    }

                    i += 1;
                }
                continue;
            }
        }
        if index != 0 {
            result.push(SPACING);
        }
        format_raw(result, arg, options)?;
    }

    Ok(())
}

#[inline(always)]
fn format_raw<'js>(
    result: &mut String,
    value: Value<'js>,
    options: &FormatOptions<'js>,
) -> Result<()> {
    format_raw_inner(result, value, options, &mut HashSet::default(), 0)?;
    Ok(())
}

// Keep the guard in a separate small frame. The formatter can recurse
// through Rust only, without a JS call where QuickJS checks the stack.
#[inline(never)]
fn format_raw_inner<'js>(
    result: &mut String,
    value: Value<'js>,
    options: &FormatOptions<'js>,
    visited: &mut HashSet<usize>,
    depth: usize,
) -> Result<()> {
    // A custom inspector can re-enter at depth zero.
    {
        let rt = unsafe { qjs::JS_GetRuntime(value.ctx().as_raw().as_ptr()) };
        // Hosts may disable the JS limit. Always bound traversal in that case.
        if depth >= 1024 || !unsafe { qjs::JS_HasStackSpace(rt, 64 * 1024) } {
            result.push_str(
                "[Object: Inspection interrupted because the maximum call stack size was exceeded]",
            );
            return Ok(());
        }
    }
    format_checked(result, value, options, visited, depth)
}

#[inline(never)]
fn format_checked<'js>(
    result: &mut String,
    value: Value<'js>,
    options: &FormatOptions<'js>,
    visited: &mut HashSet<usize>,
    depth: usize,
) -> Result<()> {
    let color_enabled = options.color;
    let is_root = depth == 0;
    // Inspecting a proxy must not invoke get, ownKeys, or descriptor traps.
    // The receiver of a trap is often the proxy itself, so a trap that
    // logs its arguments would otherwise recursively re-enter inspect().
    let mut value = value;
    while unsafe { qjs::JS_IsProxy(value.as_raw()) } {
        let ctx = value.ctx();
        let raw = unsafe { qjs::JS_GetProxyTarget(ctx.as_raw().as_ptr(), value.as_raw()) };
        if unsafe { qjs::JS_IsException(raw) } {
            ctx.catch();
            result.push_str("<Revoked Proxy>");
            return Ok(());
        }
        let target = unsafe { Value::from_raw(ctx.clone(), raw) };
        if options.show_proxy {
            return format_proxy(
                result,
                value,
                target,
                options,
                visited,
                depth,
                color_enabled,
            );
        }
        value = target;
    }
    let value_type = value.type_of();

    match value_type {
        Type::Uninitialized | Type::Null => {
            if color_enabled {
                Color::BOLD.push(result);
            }
            result.push_str("null")
        },
        Type::Undefined => {
            if color_enabled {
                Color::BLACK.push(result);
            }
            result.push_str("undefined")
        },
        Type::Bool => {
            if color_enabled {
                Color::YELLOW.push(result);
            }
            let bool_str = if unsafe { value.as_bool().unwrap_unchecked() } {
                "true"
            } else {
                "false"
            };
            result.push_str(bool_str);
        },
        Type::BigInt => {
            if color_enabled {
                Color::YELLOW.push(result);
            }
            let big_int = unsafe { value.as_big_int().unwrap_unchecked() };
            let raw_str = if let Ok(v) = big_int.clone().to_i64() {
                let mut buffer = itoa::Buffer::new();
                buffer.format(v).to_string()
            } else {
                value
                    .ctx()
                    .globals()
                    .get::<_, Function>("String")
                    .and_then(|f| f.call::<_, String>((value.clone(),)))
                    .unwrap_or_else(|_| "0".to_string())
            };
            if options.numeric_separator {
                result.push_str(&format_number_with_sep(&raw_str));
            } else {
                result.push_str(&raw_str);
            }
            result.push('n');
        },
        Type::Int => {
            if color_enabled {
                Color::YELLOW.push(result);
            }
            let mut buffer = itoa::Buffer::new();
            let s = buffer.format(unsafe { value.as_int().unwrap_unchecked() });
            if options.numeric_separator {
                result.push_str(&format_number_with_sep(s));
            } else {
                result.push_str(s);
            }
        },
        Type::Float => {
            if color_enabled {
                Color::YELLOW.push(result);
            }
            let s = float_to_string(unsafe { value.as_float().unwrap_unchecked() });
            if options.numeric_separator {
                result.push_str(&format_number_with_sep(&s));
            } else {
                result.push_str(&s);
            }
        },
        Type::String => {
            //FIXME can be removed if https://github.com/DelSkayn/rquickjs/pull/447 is merged
            let lossy_string = get_lossy_string(value)?;
            let quoted = !is_root || options.quote_root_string;
            let truncated = format_raw_string_inner(
                result,
                lossy_string,
                quoted,
                color_enabled,
                if quoted {
                    options.max_string_length
                } else {
                    None
                },
            );
            if truncated {
                return Ok(());
            }
        },
        Type::Symbol => {
            if color_enabled {
                Color::YELLOW.push(result);
            }
            let description = unsafe { value.as_symbol().unwrap_unchecked() }.description()?;
            result.push_str("Symbol(");
            if let Some(desc) = description.as_string() {
                result.push_str(&desc.to_string()?);
            }
            result.push(')');
        },
        Type::Function | Type::Constructor => {
            if color_enabled {
                Color::CYAN.push(result);
            }
            let obj = unsafe { value.as_object().unwrap_unchecked() };

            const ANONYMOUS: &str = "(anonymous)";
            let mut name: String = obj
                .get(PredefinedAtom::Name)
                .unwrap_or(String::with_capacity(ANONYMOUS.len()));
            if name.is_empty() {
                name.push_str(ANONYMOUS);
            }

            let mut is_class = false;
            if obj.contains_key(PredefinedAtom::Prototype)? {
                let desc: Object = options
                    .get_own_property_desc_fn
                    .call((obj.clone(), "prototype"))?;
                let writable: bool = desc.get(PredefinedAtom::Writable)?;
                is_class = !writable;
            }

            result.push_str(if is_class {
                "[class "
            } else {
                match lexe_utils::class::internal_tag_for_value(&value) {
                    "AsyncFunction" => "[AsyncFunction: ",
                    "AsyncGeneratorFunction" => "[AsyncGeneratorFunction: ",
                    "GeneratorFunction" => "[GeneratorFunction: ",
                    _ => "[Function: ",
                }
            });
            result.push_str(&name);
            result.push(']');
        },
        Type::Promise => {
            let promise = unsafe { value.as_promise().unwrap_unchecked() };
            let state = promise.state();
            result.push_str("Promise {");
            let is_pending = matches!(state, PromiseState::Pending);
            let apply_indentation = options.newline && depth < 2 && !is_pending;
            write_sep(result, false, apply_indentation, options.newline);
            if apply_indentation {
                push_indentation(result, depth + 1);
            }

            match state {
                PromiseState::Pending => {
                    if color_enabled {
                        Color::CYAN.push(result);
                    }
                    result.push_str("<pending>");
                    if color_enabled {
                        Color::reset(result);
                    }
                },
                PromiseState::Resolved => {
                    let value: Value = unsafe { promise.result().unwrap_unchecked() }?;
                    format_raw_inner(result, value, options, visited, depth + 1)?;
                },
                PromiseState::Rejected => {
                    let value: Error =
                        unsafe { promise.result::<Value>().unwrap_unchecked() }.unwrap_err();
                    let value = value.into_value(promise.ctx())?;
                    if color_enabled {
                        Color::RED.push(result);
                    }
                    result.push_str("<rejected> ");
                    if color_enabled {
                        Color::reset(result);
                    }
                    format_raw_inner(result, value, options, visited, depth + 1)?;
                },
            }
            write_sep(result, false, apply_indentation, options.newline);
            if apply_indentation {
                push_indentation(result, depth);
            }

            result.push('}');
            return Ok(());
        },
        Type::Array | Type::Object | Type::Exception | Type::Proxy => {
            let hash = hash::default_hash(&value);
            if visited.contains(&hash) {
                if color_enabled {
                    Color::CYAN.push(result);
                }
                result.push_str(CIRCULAR);
                if color_enabled {
                    Color::reset(result);
                }
                return Ok(());
            }
            visited.insert(hash);

            let obj = unsafe { value.as_object().unwrap_unchecked() };

            let within_depth = options.max_depth.is_none_or(|max| (depth as i64) <= max);
            // Node passes the remaining depth (including negative values) to custom inspectors.
            // `util.inspect.custom` in function form (Node's protocol) must run
            // before the class prefix is written: Node's implementations return
            // the complete rendering, prefix included.
            if options.custom_inspect {
                if let Ok(inspector) = &obj.get::<_, Value>(options.custom_inspect_symbol.as_atom())
                {
                    if let Some(f) = inspector.as_function() {
                        let ctx = obj.ctx();
                        let custom_options = Object::new(ctx.clone())?;
                        let remaining_depth = options.max_depth.map(|max| max - depth as i64);
                        if let Some(rem) = remaining_depth {
                            custom_options.set("depth", rem)?;
                        } else {
                            custom_options.set("depth", Null)?;
                        }
                        custom_options.set("colors", options.color)?;
                        custom_options.set("showHidden", options.show_hidden)?;
                        if let Some(m) = options.max_array_length {
                            custom_options.set("maxArrayLength", m)?;
                        } else {
                            custom_options.set("maxArrayLength", Null)?;
                        }
                        if let Some(m) = options.max_string_length {
                            custom_options.set("maxStringLength", m)?;
                        } else {
                            custom_options.set("maxStringLength", Null)?;
                        }
                        if let Some(c) = options.compact {
                            custom_options.set("compact", c)?;
                        }
                        custom_options.set("customInspect", options.custom_inspect)?;
                        custom_options.set("showProxy", options.show_proxy)?;
                        match options.getters {
                            Some(GettersMode::All) => custom_options.set("getters", true)?,
                            Some(GettersMode::Get) => custom_options.set("getters", "get")?,
                            Some(GettersMode::Set) => custom_options.set("getters", "set")?,
                            None => custom_options.set("getters", false)?,
                        }
                        custom_options.set("numericSeparator", options.numeric_separator)?;
                        if let Some(bl) = options.break_length {
                            custom_options.set("breakLength", bl)?;
                        } else {
                            custom_options.set("breakLength", f64::INFINITY)?;
                        }

                        let inspect_fn: Function = ctx
                            .globals()
                            .get::<_, Object>("__lexeInspectForCustom")
                            .ok()
                            .and_then(|o| o.get::<_, Function>("fn").ok())
                            .unwrap_or_else(|| f.clone());
                        // Node calls the custom inspect with `this` bound to the
                        // value being inspected and `(depth, options, inspect)` as
                        // arguments — the receiver is not an argument.
                        let mut call = rquickjs::function::Args::new(ctx.clone(), 3);
                        call.this(obj.clone().into_value())?;
                        if let Some(rem) = remaining_depth {
                            call.push_arg(rem)?;
                        } else {
                            call.push_arg(Null)?;
                        }
                        call.push_arg(custom_options)?;
                        call.push_arg(inspect_fn)?;
                        if let Ok(inspected) = f.call_arg::<Value>(call) {
                            if let Some(text) = inspected.as_string() {
                                result.push_str(&text.to_string()?);
                                return Ok(());
                            }
                        }
                    }
                }
            }

            if value.is_error() {
                let name: String = obj.get(PredefinedAtom::Name)?;
                let message: String = obj.get(PredefinedAtom::Message)?;
                let stack: Result<String> = obj.get(PredefinedAtom::Stack);
                result.push_str(&name);
                if let Ok(code) = obj.get::<_, String>("code") {
                    if !code.is_empty() && !name.contains(&format!("[{code}]")) {
                        result.push_str(" [");
                        result.push_str(&code);
                        result.push(']');
                    }
                }
                if !message.is_empty() {
                    result.push_str(": ");
                    result.push_str(&message);
                }
                if color_enabled {
                    Color::BLACK.push(result);
                }

                if let Ok(stack) = stack {
                    for line in stack.trim().split('\n') {
                        // A stack is always laid out one frame per line, whatever
                        // the surrounding separator mode is.
                        result.push(NEWLINE);
                        push_indentation(result, depth + 1);
                        result.push_str(line);
                    }
                }
                if color_enabled {
                    Color::reset(result);
                }
                return Ok(());
            }

            let mut class_name: Option<String> = None;
            let mut is_object = false;
            if value_type == Type::Object {
                is_object = true;
                class_name = get_class_name(&value)?;
                match class_name.as_deref() {
                    Some("Date") if unsafe { qjs::JS_IsDate(value.as_raw()) } => {
                        if color_enabled {
                            Color::MAGENTA.push(result);
                        }
                        let date: Object = value.ctx().globals().get("Date")?;
                        let proto: Object = date.get("prototype")?;
                        let get_time: Function = proto.get("getTime")?;
                        let time: f64 = get_time.call((This(value.clone()),))?;
                        if time.is_nan() {
                            result.push_str("Invalid Date");
                        } else {
                            let iso_fn: Function = proto.get("toISOString")?;
                            let iso: String = iso_fn.call((This(value),))?;
                            result.push_str(&iso);
                        }
                        if color_enabled {
                            Color::reset(result);
                        }
                        return Ok(());
                    },
                    Some("RegExp") if unsafe { qjs::JS_IsRegExp(value.as_raw()) } => {
                        if color_enabled {
                            Color::RED.push(result);
                        }
                        let source: String = obj.get("source")?;
                        let flags: String = obj.get("flags")?;
                        result.push('/');
                        result.push_str(&source);
                        result.push('/');
                        result.push_str(&flags);
                        if color_enabled {
                            Color::reset(result);
                        }
                        return Ok(());
                    },
                    Some("Promise")
                        if obj.get_prototype().is_some_and(|p| {
                            get_class_name(p.as_value()).ok().flatten().as_deref() == Some("Object")
                        }) =>
                    {
                        class_name = Some("Object [Promise]".to_string());
                    },
                    None | Some("") | Some("Object") => {
                        class_name = None;
                    },
                    _ => {},
                }
            }

            // `Buffer` has its own inspect form in Node: `<Buffer 00 01 ff>`
            // with hex bytes, hard-truncated at 50 bytes. It is not the
            // generic typed-array form, and it does not consult
            // `maxArrayLength` or `depth` — Node's Buffer inspect is a
            // custom implementation with those values baked in.
            if let Some(class_name) = class_name.as_deref() {
                if class_name == "Buffer" {
                    let bytes = bytes_of_buffer(obj)?;
                    result.push_str(&format_buffer_inspect(&bytes, inspect_max_bytes(obj.ctx())));
                    return Ok(());
                }
            }

            if within_depth {
                if lexe_utils::class::internal_tag_for_value(&value) == "Module" {
                    result.push_str("[Module: null prototype] ");
                } else if is_object
                    && !unsafe { qjs::JS_IsProxy(value.as_raw()) }
                    && obj.get_prototype().is_none()
                {
                    result.push_str("[Object: null prototype] ");
                }
                let mut is_typed_array = false;
                if let Some(class_name) = class_name {
                    result.push_str(&class_name);
                    result.push(SPACING);

                    //TODO fix when quickjs-ng exposes these types
                    is_typed_array = matches!(
                        class_name.as_str(),
                        "Int8Array"
                            | "Uint8Array"
                            | "Uint8ClampedArray"
                            | "Int16Array"
                            | "Uint16Array"
                            | "Int32Array"
                            | "Uint32Array"
                            | "Int64Array"
                            | "Uint64Array"
                            | "Float32Array"
                            | "Float64Array"
                            | "Buffer"
                    );
                }

                let is_array = is_typed_array || obj.is_array();

                // A getter form of `util.inspect.custom` (what `Headers` uses)
                // returns a descriptor object; inspect its fields under the class
                // prefix written above. Function-form was handled earlier.
                if options.custom_inspect {
                    if let Ok(inspector) =
                        &obj.get::<_, Value>(options.custom_inspect_symbol.as_atom())
                    {
                        if inspector.as_function().is_none()
                            && !inspector.is_undefined()
                            && !inspector.is_null()
                        {
                            if let Some(custom_obj) = inspector.as_object() {
                                return write_object(
                                    result,
                                    custom_obj,
                                    options,
                                    visited,
                                    depth,
                                    color_enabled,
                                    custom_obj.is_array(),
                                );
                            }
                        }
                    }
                }

                write_object(
                    result,
                    obj,
                    options,
                    visited,
                    depth,
                    color_enabled,
                    is_array,
                )?;
            } else {
                if color_enabled {
                    Color::CYAN.push(result);
                }
                result.push_str(if is_object { "[Object]" } else { "[Array]" });
            }
        },
        _ => {},
    }

    if color_enabled {
        Color::reset(result);
    }

    Ok(())
}

pub fn get_lossy_string(string_value: Value) -> Result<String> {
    if !string_value.is_string() {
        return Err(Error::FromJs {
            from: "Value",
            to: "JSString",
            message: Some("Value is not a string".into()),
        });
    }

    let mut len = mem::MaybeUninit::uninit();

    let ctx_ptr = string_value.ctx().as_raw().as_ptr();

    let ptr = unsafe { qjs::JS_ToCStringLen(ctx_ptr, len.as_mut_ptr(), string_value.as_raw()) };
    if ptr.is_null() {
        // Might not ever happen but I am not 100% sure
        // so just incase check it.
        return Err(Error::Unknown);
    }
    let len = unsafe { len.assume_init() };
    let bytes: &[u8] = unsafe { slice::from_raw_parts(ptr as _, len as _) };
    let string = replace_invalid_utf8_and_utf16(bytes);
    unsafe { qjs::JS_FreeCString(ctx_ptr, ptr) };

    Ok(string)
}

fn format_raw_string(result: &mut String, value: String, options: &FormatOptions<'_>) {
    format_raw_string_inner(result, value, false, options.color, None);
}

fn format_raw_string_inner(
    result: &mut String,
    value: String,
    quoted: bool,
    color_enabled: bool,
    max_string_length: Option<usize>,
) -> bool {
    if quoted {
        let mut truncated = None;
        if let Some(limit) = max_string_length {
            let total_chars = value.chars().count();
            if total_chars > limit {
                let prefix: String = value.chars().take(limit).collect();
                truncated = Some((prefix, total_chars - limit));
            }
        }
        if color_enabled {
            Color::GREEN.push(result);
        }
        let text = truncated
            .as_ref()
            .map_or(value.as_str(), |(prefix, _)| prefix.as_str());
        let quote = if text.contains('\'') && !text.contains('"') {
            '"'
        } else {
            '\''
        };
        result.push(quote);
        for c in text.chars() {
            match c {
                '\n' => result.push_str("\\n"),
                '\r' => result.push_str("\\r"),
                '\t' => result.push_str("\\t"),
                '\x08' => result.push_str("\\b"),
                '\x0c' => result.push_str("\\f"),
                c if c == quote || c == '\\' => {
                    result.push('\\');
                    result.push(c);
                },
                c if c.is_control() => {
                    use std::fmt::Write;
                    let _ = write!(result, "\\x{:02X}", c as u32);
                },
                c => result.push(c),
            }
        }
        result.push(quote);
        if let Some((_, rem)) = truncated {
            if color_enabled {
                Color::reset(result);
            }
            result.push_str("... ");
            result.push_str(itoa::Buffer::new().format(rem));
            result.push_str(if rem == 1 {
                " more character"
            } else {
                " more characters"
            });
            return true;
        }
        false
    } else {
        result.push_str(&value);
        false
    }
}

fn format_symbol_label(sym: &Symbol<'_>) -> String {
    let desc = sym
        .description()
        .ok()
        .and_then(|v| v.as_string().and_then(|s| s.to_string().ok()));
    match desc {
        Some(text) => format!("Symbol({text})"),
        None => "Symbol()".to_string(),
    }
}

enum EntryKind<'js> {
    Data(Value<'js>),
    Accessor {
        tag: &'static str,
        evaluated: Option<std::result::Result<Value<'js>, String>>,
    },
}

fn inspect_property_entry<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    key_val: Value<'js>,
    key_str: Option<&str>,
    sym_atom: Option<rquickjs::Atom<'js>>,
    options: &FormatOptions<'js>,
) -> EntryKind<'js> {
    if let Some(mode) = options.getters {
        if let Ok(desc) = options
            .get_own_property_desc_fn
            .call::<_, Object>((obj.clone(), key_val))
        {
            let get_val = desc.get::<_, Value>("get").ok();
            let set_val = desc.get::<_, Value>("set").ok();
            let get_fn = get_val.as_ref().and_then(|v| v.as_function());
            let set_fn = set_val.as_ref().and_then(|v| v.as_function());
            let has_get = get_fn.is_some();
            let has_set = set_fn.is_some();
            if has_get || has_set {
                let tag = match (has_get, has_set) {
                    (true, true) => "Getter/Setter",
                    (true, false) => "Getter",
                    (false, true) => "Setter",
                    (false, false) => unreachable!(),
                };
                let evaluated = if let Some(getter) = get_fn {
                    let should_eval = match mode {
                        GettersMode::All => true,
                        GettersMode::Get => !has_set,
                        GettersMode::Set => has_set,
                    };
                    if should_eval {
                        match getter.call::<_, Value>((This(obj.clone()),)).catch(ctx) {
                            Ok(v) => Some(Ok(v)),
                            Err(err) => Some(Err(format!("{err:?}"))),
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                return EntryKind::Accessor { tag, evaluated };
            }
        }
    }
    let val = if let Some(k) = key_str {
        obj.get::<&str, Value>(k)
            .unwrap_or_else(|_| Value::new_undefined(ctx.clone()))
    } else if let Some(atom) = sym_atom {
        obj.get::<_, Value>(atom)
            .unwrap_or_else(|_| Value::new_undefined(ctx.clone()))
    } else {
        Value::new_undefined(ctx.clone())
    };
    EntryKind::Data(val)
}

fn collect_object_entries<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    options: &FormatOptions<'js>,
) -> Result<Vec<(String, String, EntryKind<'js>)>> {
    // Each tuple is (sort_key, rendered_label, entry).
    let mut entries: Vec<(String, String, EntryKind<'js>)> = Vec::new();
    let get_desc = &options.get_own_property_desc_fn;
    // rquickjs converts Atom -> Value through JS_AtomToString, losing
    // symbol identity. Reflect.ownKeys preserves the keys for descriptors.
    let keys: Vec<Value> = BasePrimordials::get(ctx)?
        .function_own_keys
        .call((obj.clone(),))?;

    if options.show_hidden {
        let object_ctor: Object = ctx.globals().get("Object")?;
        if let Ok(names_fn) = object_ctor.get::<_, Function>("getOwnPropertyNames") {
            if let Ok(names) = names_fn.call::<_, Vec<String>>((obj.clone(),)) {
                for key in names {
                    let key_js: Value = key.as_str().into_js(ctx)?;
                    let enumerable = get_desc
                        .call::<_, Object>((obj.clone(), key_js.clone()))
                        .ok()
                        .and_then(|d| d.get::<_, bool>(PredefinedAtom::Enumerable).ok())
                        .unwrap_or(true);
                    let entry =
                        inspect_property_entry(ctx, obj, key_js, Some(key.as_str()), None, options);
                    let label = if enumerable {
                        key.clone()
                    } else {
                        format!("[{key}]")
                    };
                    entries.push((key, label, entry));
                }
            }
        }
        for sym in keys {
            if let Some(sym_ref) = sym.as_symbol() {
                let sym_label = format_symbol_label(sym_ref);
                let enumerable = get_desc
                    .call::<_, Object>((obj.clone(), sym.clone()))
                    .ok()
                    .and_then(|d| d.get::<_, bool>(PredefinedAtom::Enumerable).ok())
                    .unwrap_or(true);
                let label = if enumerable {
                    sym_label.clone()
                } else {
                    format!("[{sym_label}]")
                };
                let entry = inspect_property_entry(
                    ctx,
                    obj,
                    sym.clone(),
                    None,
                    Some(sym_ref.as_atom()),
                    options,
                );
                entries.push((sym_label, label, entry));
            }
        }
    } else {
        for key in obj.keys::<String>().flatten() {
            let key_js: Value = key.as_str().into_js(ctx)?;
            let entry = inspect_property_entry(ctx, obj, key_js, Some(key.as_str()), None, options);
            entries.push((key.clone(), key, entry));
        }
        for sym in keys {
            if let Some(sym_ref) = sym.as_symbol() {
                let enumerable = get_desc
                    .call::<_, Object>((obj.clone(), sym.clone()))
                    .ok()
                    .and_then(|d| d.get::<_, bool>(PredefinedAtom::Enumerable).ok())
                    .unwrap_or(false);
                if enumerable {
                    let sym_label = format_symbol_label(sym_ref);
                    let entry = inspect_property_entry(
                        ctx,
                        obj,
                        sym.clone(),
                        None,
                        Some(sym_ref.as_atom()),
                        options,
                    );
                    entries.push((sym_label.clone(), sym_label, entry));
                }
            }
        }
    }

    if let Some(mode) = &options.sorted {
        match mode {
            SortedMode::Default => {
                entries.sort_by(|a, b| a.0.cmp(&b.0));
            },
            SortedMode::Custom(cmp_fn) => {
                entries.sort_by(|a, b| {
                    let n = cmp_fn
                        .call::<_, f64>((a.0.as_str(), b.0.as_str()))
                        .unwrap_or(0.0);
                    if n < 0.0 {
                        std::cmp::Ordering::Less
                    } else if n > 0.0 {
                        std::cmp::Ordering::Greater
                    } else {
                        std::cmp::Ordering::Equal
                    }
                });
            },
        }
    }

    Ok(entries)
}

fn format_number_with_sep(raw: &str) -> String {
    if raw == "NaN" || raw == "Infinity" || raw == "-Infinity" {
        return raw.to_string();
    }
    if raw.contains('e') || raw.contains('E') {
        return raw.to_string();
    }
    let (neg, unsigned) = if let Some(rest) = raw.strip_prefix('-') {
        ("-", rest)
    } else {
        ("", raw)
    };
    let (int_part, frac_part) = match unsigned.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (unsigned, None),
    };
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    out.push_str(neg);
    let len = int_part.len();
    for (idx, ch) in int_part.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push('_');
        }
        out.push(ch);
    }
    if let Some(frac) = frac_part {
        out.push('.');
        for (idx, ch) in frac.chars().enumerate() {
            if idx > 0 && idx.is_multiple_of(3) {
                out.push('_');
            }
            out.push(ch);
        }
    }
    out
}

fn visible_width(s: &str) -> usize {
    let mut count = 0usize;
    let mut bytes = s.as_bytes().iter().copied().peekable();
    while let Some(b) = bytes.next() {
        if b == 0x1b && bytes.peek() == Some(&b'[') {
            bytes.next();
            for c in bytes.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else if (b & 0xc0) != 0x80 {
            count += 1;
        }
    }
    count
}

fn format_entry_kind<'js>(
    out: &mut String,
    entry: EntryKind<'js>,
    options: &FormatOptions<'js>,
    visited: &mut HashSet<usize>,
    depth: usize,
) -> Result<()> {
    match entry {
        EntryKind::Data(val) => format_raw_inner(out, val, options, visited, depth),
        EntryKind::Accessor { tag, evaluated } => match evaluated {
            None => {
                if options.color {
                    Color::CYAN.push(out);
                }
                out.push('[');
                out.push_str(tag);
                out.push(']');
                if options.color {
                    Color::reset(out);
                }
                Ok(())
            },
            Some(Ok(val)) => {
                if options.color {
                    Color::CYAN.push(out);
                }
                out.push('[');
                out.push_str(tag);
                out.push_str(": ");
                if options.color {
                    Color::reset(out);
                }
                format_raw_inner(out, val, options, visited, depth)?;
                if options.color {
                    Color::CYAN.push(out);
                }
                out.push(']');
                if options.color {
                    Color::reset(out);
                }
                Ok(())
            },
            Some(Err(err_msg)) => {
                if options.color {
                    Color::CYAN.push(out);
                }
                out.push('[');
                out.push_str(tag);
                out.push_str(": <Inspection threw (");
                out.push_str(&err_msg);
                out.push_str(")>]");
                if options.color {
                    Color::reset(out);
                }
                Ok(())
            },
        },
    }
}

fn emit_container_items(
    result: &mut String,
    open: &str,
    close: &str,
    items: &[String],
    options: &FormatOptions<'_>,
    depth: usize,
    is_array: bool,
) {
    result.push_str(open);
    if items.is_empty() {
        result.push_str(close);
        return;
    }

    let items_width: usize = items
        .iter()
        .map(|s| s.split('\n').next().map_or(0, visible_width))
        .sum();
    // Numeric compact mode reserves space for the delimiters and a prefix,
    // as in util.inspect's isBelowBreakLength calculation.
    let single_line_width = if options.compact.is_none() {
        open.len() + items_width + items.len() * 2 + 10
    } else {
        open.len() + 1 + items_width + items.len().saturating_sub(1) * 2 + 1 + close.len()
    };
    let has_multi_item_newline = items.len() > 1 && items.iter().any(|s| s.contains('\n'));
    let exceeds_break = options
        .break_length
        .is_some_and(|bl| single_line_width + depth * 2 > bl);

    let multiline = match options.compact {
        Some(true) => false,
        Some(false) => !is_array || has_multi_item_newline || exceeds_break,
        None => {
            (!is_array && depth < 2 && options.newline) || has_multi_item_newline || exceeds_break
        },
    };

    if multiline {
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                result.push(',');
            }
            result.push(NEWLINE);
            push_indentation(result, depth + 1);
            result.push_str(item);
        }
        result.push(NEWLINE);
        push_indentation(result, depth);
    } else {
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                result.push(',');
            }
            result.push(SPACING);
            result.push_str(item);
        }
        result.push(SPACING);
    }
    result.push_str(close);
}

fn format_proxy<'js>(
    result: &mut String,
    value: Value<'js>,
    target: Value<'js>,
    options: &FormatOptions<'js>,
    visited: &mut HashSet<usize>,
    depth: usize,
    color_enabled: bool,
) -> Result<()> {
    let hash = hash::default_hash(&value);
    if visited.contains(&hash) {
        if color_enabled {
            Color::CYAN.push(result);
        }
        result.push_str(CIRCULAR);
        if color_enabled {
            Color::reset(result);
        }
        return Ok(());
    }
    if options.max_depth.is_some_and(|max| (depth as i64) > max) {
        if color_enabled {
            Color::CYAN.push(result);
        }
        result.push_str("[Proxy]");
        if color_enabled {
            Color::reset(result);
        }
        return Ok(());
    }
    visited.insert(hash);
    let ctx = value.ctx().clone();
    let raw = value.as_raw();
    let handler = unsafe {
        let h = qjs::JS_GetProxyHandler(ctx.as_raw().as_ptr(), raw);
        Value::from_raw(ctx.clone(), h)
    };
    let mut t_str = String::new();
    format_raw_inner(&mut t_str, target, options, visited, depth + 1)?;
    let mut h_str = String::new();
    format_raw_inner(&mut h_str, handler, options, visited, depth + 1)?;
    emit_container_items(
        result,
        "Proxy [",
        "]",
        &[t_str, h_str],
        options,
        depth,
        false,
    );
    visited.remove(&hash);
    Ok(())
}

fn push_more_items(result: &mut String, remaining: usize) {
    result.push_str("... ");
    let mut buffer = itoa::Buffer::new();
    result.push_str(buffer.format(remaining));
    result.push_str(if remaining == 1 {
        " more item"
    } else {
        " more items"
    });
}

fn write_object<'js>(
    result: &mut String,
    obj: &Object<'js>,
    options: &FormatOptions<'js>,
    visited: &mut HashSet<usize>,
    depth: usize,
    color_enabled: bool,
    is_array: bool,
) -> Result<()> {
    let open = if is_array { "[" } else { "{" };
    let close = if is_array { "]" } else { "}" };

    if !is_array
        && (options.show_hidden
            || options.sorted.is_some()
            || options.getters.is_some()
            || obj
                .own_keys::<rquickjs::Atom>(Filter::new().symbol().enum_only())
                .len()
                > 0)
    {
        let entries = collect_object_entries(obj.ctx(), obj, options)?;
        let mut rendered = Vec::with_capacity(entries.len());
        for (_sort_key, label, entry) in entries {
            let numeric_key = label.parse::<f64>().is_ok();
            let mut item = String::new();
            let _ = format_raw_string_inner(
                &mut item,
                label,
                numeric_key,
                numeric_key & color_enabled,
                None,
            );
            if numeric_key && color_enabled {
                Color::reset(&mut item);
            }
            item.push(':');
            item.push(SPACING);
            format_entry_kind(&mut item, entry, options, visited, depth + 1)?;
            rendered.push(item);
        }
        emit_container_items(result, open, close, &rendered, options, depth, false);
        return Ok(());
    }

    // Normal inspection only includes own enumerable keys. An empty
    // instance must not trigger getters on a foreign realm's prototype.
    let keys = obj.keys();
    let mut rendered: Vec<String> = Vec::new();
    let length = keys.len();
    if is_array && options.max_array_length == Some(0) && length > 0 {
        let mut more = String::new();
        push_more_items(&mut more, length);
        rendered.push(more);
    } else {
        for (i, key) in keys.flatten().enumerate() {
            let value: Value = obj.get::<&String, _>(&key)?;
            let numeric_key = key.parse::<f64>().is_ok();
            let mut item = String::new();
            if !is_array {
                let _ = format_raw_string_inner(
                    &mut item,
                    key,
                    numeric_key,
                    numeric_key & color_enabled,
                    None,
                );
                if numeric_key && color_enabled {
                    Color::reset(&mut item);
                }
                item.push(':');
                item.push(SPACING);
            }

            format_raw_inner(&mut item, value, options, visited, depth + 1)?;
            rendered.push(item);
            if is_array {
                if let Some(limit) = options.max_array_length {
                    if i + 1 >= limit && i + 1 < length {
                        let mut more = String::new();
                        push_more_items(&mut more, length - (i + 1));
                        rendered.push(more);
                        break;
                    }
                }
            }
        }
    }
    if is_array && options.show_hidden {
        let mut len_item = String::from("[length]: ");
        if color_enabled {
            Color::YELLOW.push(&mut len_item);
        }
        let mut buffer = itoa::Buffer::new();
        len_item.push_str(buffer.format(length));
        if color_enabled {
            Color::reset(&mut len_item);
        }
        rendered.push(len_item);
    }

    emit_container_items(result, open, close, &rendered, options, depth, is_array);

    Ok(())
}

#[inline(always)]
fn write_sep(result: &mut String, add_comma: bool, has_indentation: bool, newline: bool) {
    if add_comma {
        result.push(',');
    }

    if has_indentation && newline {
        result.push('\n');
    } else {
        // Compact form (`util.inspect` of a short object) is a single line,
        // entries separated by a space. `\r` used to be emitted here, which put
        // a carriage return in every inspected string.
        result.push(' ');
    }
}

#[inline(always)]
fn push_indentation(result: &mut String, depth: usize) {
    for _ in 0..depth {
        result.push_str("  ");
    }
}

pub fn replace_newline_with_carriage_return(result: &mut str) {
    //OK since we just modify newlines
    let str_bytes = unsafe { result.as_bytes_mut() };

    //modify \n inside of strings, stacks etc
    let mut pos = 0;
    while let Some(index) = str_bytes[pos..].iter().position(|b| *b == b'\n') {
        str_bytes[pos + index] = b'\r';
        pos += index + 1; // Move the position after the found '\n'
    }
}

fn replace_invalid_utf8_and_utf16(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        let current = bytes[i];
        match current {
            // ASCII (1-byte)
            0x00..=0x7F => {
                result.push(current as char);
                i += 1;
            },
            // 2-byte UTF-8 sequence
            0xC0..=0xDF if i + 1 < bytes.len() => {
                let next = bytes[i + 1];
                if (next & 0xC0) == 0x80 {
                    let code_point = ((current as u32 & 0x1F) << 6) | (next as u32 & 0x3F);
                    if let Some(c) = char::from_u32(code_point) {
                        result.push(c);
                    } else {
                        result.push('�');
                    }
                    i += 2;
                } else {
                    result.push('�');
                    i += 1;
                }
            },
            // 3-byte UTF-8 sequence
            0xE0..=0xEF if i + 2 < bytes.len() => {
                let next1 = bytes[i + 1];
                let next2 = bytes[i + 2];
                if (next1 & 0xC0) == 0x80 && (next2 & 0xC0) == 0x80 {
                    let code_point = ((current as u32 & 0x0F) << 12)
                        | ((next1 as u32 & 0x3F) << 6)
                        | (next2 as u32 & 0x3F);
                    if let Some(c) = char::from_u32(code_point) {
                        result.push(c);
                    } else {
                        result.push('�');
                    }
                    i += 3;
                } else {
                    result.push('�');
                    i += 1;
                }
            },
            // 4-byte UTF-8 sequence
            0xF0..=0xF7 if i + 3 < bytes.len() => {
                let next1 = bytes[i + 1];
                let next2 = bytes[i + 2];
                let next3 = bytes[i + 3];
                if (next1 & 0xC0) == 0x80 && (next2 & 0xC0) == 0x80 && (next3 & 0xC0) == 0x80 {
                    let code_point = ((current as u32 & 0x07) << 18)
                        | ((next1 as u32 & 0x3F) << 12)
                        | ((next2 as u32 & 0x3F) << 6)
                        | (next3 as u32 & 0x3F);
                    if let Some(c) = char::from_u32(code_point) {
                        result.push(c);
                    } else {
                        result.push('�');
                    }
                    i += 4;
                } else {
                    result.push('�');
                    i += 1;
                }
            },
            // Invalid starting byte
            _ => {
                result.push('�');
                i += 1;
            },
        }
    }

    result
}

pub fn print_error_and_exit<'js>(ctx: &Ctx<'js>, err: CaughtError<'js>) -> ! {
    use std::fmt::Write;

    let mut error_str = String::new();
    write!(error_str, "Error: {:?}", err).unwrap();

    if let Ok(error) = err.into_value(ctx) {
        if print_error(ctx, Rest(vec![error.clone()])).is_err() {
            eprintln!("{}", error_str);
        };
        if cfg!(test) {
            panic!("{:?}", error);
        } else {
            exit(1)
        }
    } else if cfg!(test) {
        panic!("{}", error_str);
    } else {
        eprintln!("{}", error_str);
        exit(1)
    };
}

fn print_error<'js>(ctx: &Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
    let is_tty = stderr().is_terminal();
    let mut result = String::new();

    let mut options = FormatOptions::new(ctx, is_tty, true)?;
    build_formatted_string(&mut result, ctx, args, &mut options)?;

    result.push(NEWLINE);

    //we don't care if output is interrupted
    let _ = stderr().write_all(result.as_bytes());

    Ok(())
}
